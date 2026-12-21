//! Coverage-guided, resumable collection of review candidates. The queue is
//! never an export and never increments accepted coverage by itself.
use crate::*;
use anyhow::Context;
use serde_json::{Value, json};
use std::collections::{BTreeMap as Map, BTreeSet as Set};

#[derive(clap::Args)]
pub struct Collect {
    /// Verified unpooled dataset. Only train counts drive selection.
    pub dataset: PathBuf,
    /// New directory for this round's queues and collection.json.
    pub out: PathBuf,
    /// Carry forward the earlier collection.json to skip prior match / hero pairs.
    #[arg(long)]
    pub after: Option<PathBuf>,
    /// Additional exports with reserved matches, even from another class scope.
    #[arg(long = "reserve")]
    pub reserve: Vec<PathBuf>,
    #[arg(long)]
    pub image_goal: u64,
    /// Count only images and groups backed by real reviewed captures.
    #[arg(long)]
    pub reviewed_only: bool,
    #[arg(long)]
    pub group_goal: u64,
    /// Maximum scenes proposed per round, across all heroes.
    #[arg(long, default_value_t = 24)]
    pub limit: usize,
    /// Views per identity, from different recordings.
    #[arg(long, default_value_t = 2)]
    pub per_hero: usize,
    /// Download at most this many new replays to fill remaining slots. Zero stays offline.
    #[arg(long, default_value_t = 0)]
    pub download: u32,
    #[arg(long, default_value_t = 12)]
    pub max_lookups: u32,
    #[arg(long, default_value_t = 12)]
    pub budget_gib: u32,
}
#[derive(Deserialize)]
struct Earlier {
    client: u32,
    class_map_sha256: String,
    proposed: Set<(u32, u32)>,
    proposed_ticks: Map<u32, Vec<u32>>,
    #[serde(default)]
    excluded_matches: Set<u32>,
}
#[derive(Deserialize)]
struct Receipt {
    match_id: u32,
    client: u32,
    bytes: u64,
    sha256: String,
    index_sha256: Option<String>,
    state: String,
}
struct Library {
    path: PathBuf,
    index: replay::Index,
    available: Set<u32>,
}
fn load(path: &Path, source: &install::Source) -> Result<Option<Library>> {
    let meta: Receipt = read(&path.join("verified.json"))?;
    if meta.client != source.client {
        return Ok(None);
    }
    let rec = path.join(format!("{}.dem", meta.match_id));
    let idx = path.join("index/index.json");
    ensure!(
        meta.state == "indexed_only"
            && path.file_name().and_then(|f| f.to_str()) == Some(&meta.match_id.to_string())
            && fs::metadata(&rec)?.len() == meta.bytes
            && install::sha(&rec)? == meta.sha256,
        "Changed library recording"
    );
    if let Some(h) = meta.index_sha256 {
        ensure!(install::sha(&idx)? == h, "Changed replay index")
    }
    let index: replay::Index = read(&idx)?;
    ensure!(
        index.client == source.client
            && meta.match_id == index.match_id
            && meta.sha256 == index.demo,
        "Mismatched index"
    );
    let available = index
        .frames
        .iter()
        .filter(|f| f.tick >= 1920)
        .flat_map(|f| &f.actors)
        .filter(|a| a.hp.is_some_and(|v| v > 0))
        .filter_map(|a| a.hero)
        .filter(|&v| v > 0)
        .collect();
    Ok(Some(Library {
        path: path.to_owned(),
        index,
        available,
    }))
}
fn can_use(used: &Set<(u32, u32)>, included: &Set<u32>, hero: u32, mid: u32) -> bool {
    !included.contains(&mid) && !used.contains(&(mid, hero))
}
fn separated(previous: &[u32], candidate: u32) -> bool {
    previous.iter().all(|t| t.abs_diff(candidate) >= 640)
}
/// Prefer movement for subtraction, without rejecting legitimate stationary examples.
/// A neighboring snapshot only informs the sampling order. It never labels a frame.
fn sampling_risk(idx: &replay::Index, f: &replay::Frame, hero: u32) -> (bool, bool) {
    let Some(a) = f
        .actors
        .iter()
        .find(|a| a.hero == Some(hero) && a.hp.is_some_and(|p| p > 0))
    else {
        return (true, true);
    };
    let p = glam::Vec3::from(a.pos);
    let structure = f.actors.iter().any(|b| {
        b.kind.starts_with("CNPC_Boss")
            && b.hp.is_some_and(|hp| hp > 0)
            && p.distance_squared(b.pos.into()) < (5.0_f32 / 0.0254).powi(2)
    });
    let j = idx.frames.partition_point(|g| g.tick < f.tick);
    let quiet = [j.checked_sub(1), j.checked_add(1)]
        .into_iter()
        .flatten()
        .filter_map(|n| idx.frames.get(n))
        .any(|g| {
            g.tick.abs_diff(f.tick) <= 1280
                && g.actors.iter().any(|v| {
                    v.entity == a.entity
                        && v.serial == a.serial
                        && v.hero == a.hero
                        && p.distance_squared(v.pos.into()) < 16.0
                })
        });
    (structure, quiet)
}
pub fn run(home: &Path, a: Collect) -> Result<()> {
    ensure!(
        a.limit > 0 && a.limit <= 1000 && a.per_hero > 0 && a.per_hero <= 100,
        "Invalid collection limits"
    );
    ensure!(!a.out.exists(), "Use a fresh round directory");
    let report = quality::read_report(&a.dataset)?;
    let source = install::identity()?.1;
    let roster = roster::Roster::current(home)?;
    let mut ids = fetch::priority(
        &report,
        &roster,
        a.image_goal,
        a.group_goal,
        a.reviewed_only,
    )?;
    let hash = report["class_map_sha256"]
        .as_str()
        .context("Missing class fingerprint")?;
    let mut included = report["match_splits"]
        .as_object()
        .context("Missing split ledger")?
        .keys()
        .map(|n| n.parse::<u32>())
        .collect::<std::result::Result<Set<_>, _>>()?;
    for path in &a.reserve {
        let r = quality::read_report(path)?;
        for mid in r["match_splits"]
            .as_object()
            .context("Missing reserve split ledger")?
            .keys()
        {
            included.insert(mid.parse::<u32>()?);
        }
    }
    let (mut used, mut times) = if let Some(prev) = a.after {
        let history: Earlier = read(&prev)?;
        ensure!(
            history.client == source.client && history.class_map_sha256 == hash,
            "Previous plan belongs to a different roster or client"
        );
        ensure!(
            history
                .proposed
                .iter()
                .all(|(m, _)| history.proposed_ticks.contains_key(m))
                && history.proposed_ticks.values().map(Vec::len).sum::<usize>()
                    == history.proposed.len(),
            "Incomplete proposed timestamps"
        );
        included.extend(history.excluded_matches);
        (history.proposed, history.proposed_ticks)
    } else {
        (Set::new(), Map::<u32, Vec<u32>>::new())
    };
    // Prefer a new identity among unresolved deficits. A proposal is never added to coverage.
    let mut rounds = Map::<u32, usize>::new();
    for &(_, hero) in &used {
        *rounds.entry(hero).or_default() += 1;
    }
    ids.sort_by_key(|h| rounds.get(h).copied().unwrap_or_default());
    let root = home.join("library");
    let mut recordings = vec![];
    let update = |recordings: &mut Vec<Library>| -> Result<()> {
        if !ids.is_empty() && root.exists() {
            for e in fs::read_dir(&root)? {
                let e = e?;
                if !e.file_type()?.is_dir() {
                    continue;
                }
                let Some(mid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
                    continue;
                };
                if included.contains(&mid) || recordings.iter().any(|r| r.index.match_id == mid) {
                    continue;
                }
                if let Some(l) = load(&e.path(), &source)? {
                    recordings.push(l)
                }
            }
            recordings.sort_by_key(|r| r.index.match_id);
        }
        Ok(())
    };
    update(&mut recordings)?;
    let recording_counts = |all: &[Library]| -> Map<u32, usize> {
        ids.iter()
            .map(|&id| {
                (
                    id,
                    all.iter()
                        .filter(|r| {
                            r.available.contains(&id)
                                && can_use(&used, &included, id, r.index.match_id)
                        })
                        .count(),
                )
            })
            .collect()
    };
    let before = recording_counts(&recordings);
    let gaps = before
        .iter()
        .map(|(&id, &n)| (id, a.per_hero.saturating_sub(n)))
        .collect();
    let have = before.values().map(|&n| n.min(a.per_hero)).sum();
    let slots = a.limit.min(a.per_hero * ids.len()).saturating_sub(have);
    if a.download > 0 && !ids.is_empty() {
        fetch::acquire(
            home,
            fetch::Fetch {
                count: a.download,
                budget_gib: a.budget_gib,
                max_lookups: a.max_lookups,
                ids: vec![],
                hero: None,
                fill_from: None,
                reviewed_only: false,
                group_goal: a.group_goal,
                image_goal: a.image_goal,
                stride: 640,
            },
            Some(fetch::Demand {
                gaps,
                excluded: included.clone(),
                slots,
            }),
        )?;
        update(&mut recordings)?;
    }
    let after = recording_counts(&recordings);
    let map = if recordings.is_empty() {
        None
    } else {
        Some(geo::Map::open(&install::active(home, &source)?)?)
    };
    let mut by_match = Map::<u32, Vec<Value>>::new();

    let mut by_class = Map::<u32, usize>::new();
    let mut total = 0;
    for round in 0..a.per_hero {
        for &hero in &ids {
            if total >= a.limit {
                break;
            }
            let mut candidates = recordings
                .iter()
                .filter(|r| {
                    r.available.contains(&hero) && can_use(&used, &included, hero, r.index.match_id)
                })
                .collect::<Vec<_>>();
            candidates.sort_by_key(|r| by_match.get(&r.index.match_id).map_or(0, Vec::len));
            for rec in candidates {
                let idx = &rec.index;
                let mid = idx.match_id;
                let mut frames = idx
                    .frames
                    .iter()
                    .filter(|f| {
                        f.tick >= 1920
                            && f.actors
                                .iter()
                                .any(|a| a.hero == Some(hero) && a.hp.is_some_and(|hp| hp > 0))
                    })
                    .collect::<Vec<_>>();
                // Prefer sparse situations, vary the sample deterministically across
                // recordings and rounds, and avoid adjacent frames in one queue.
                frames.sort_by_cached_key(|f| {
                    let key =
                        f.tick.wrapping_mul(2654435761) ^ mid.wrapping_add(hero) ^ round as u32;
                    (
                        sampling_risk(idx, f, hero),
                        f.actors
                            .iter()
                            .filter(|v| v.hero.is_some() && v.hp.is_some_and(|n| n > 0))
                            .count()
                            / 5,
                        key,
                    )
                });
                let occupied = times.entry(mid).or_default();
                if let Some((tick, row)) = frames
                    .into_iter()
                    .filter(|f| separated(occupied, f.tick))
                    .find_map(|f| {
                        plan::isolated(map.as_ref()?, idx, f, hero, 4).map(|mut v| {
                            let (near_structure, stationary) = sampling_risk(idx, f, hero);
                            v["sampling"] =
                                json!({"near_structure":near_structure,"stationary":stationary});
                            (f.tick, v)
                        })
                    })
                {
                    occupied.push(tick);
                    used.insert((mid, hero));
                    by_match.entry(mid).or_default().push(row);
                    *by_class.entry(hero).or_default() += 1;
                    total += 1;
                    break;
                }
            }
        }
        if total >= a.limit {
            break;
        }
    }
    let parent = a
        .out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp = tempfile::tempdir_in(parent)?;
    let mut queues = Vec::new();
    for (mid, rows) in &mut by_match {
        rows.sort_by_key(|r| r["tick"].as_u64());
        let rec = recordings
            .iter()
            .find(|r| r.index.match_id == *mid)
            .unwrap();
        let name = format!("{mid}.json");
        let p = tmp.path().join(&name);
        write(
            &p,
            &json!({"source":source,"match_id":mid,"demo":rec.index.demo,"status":"pending","rows":rows}),
        )?;
        let file = rec.path.join(format!("{mid}.dem"));
        queues.push(json!({"queue":name,"queue_sha256":install::sha(&p)?,"rows":rows.len(),"match_id":mid,"replay":file,"index":rec.path.join("index")}));
    }
    ensure!(
        install::identity()?.1 == source,
        "Client changed during planning"
    );
    let status = if ids.is_empty() {
        "count_goals_met"
    } else if total == 0 {
        "no_new_candidates"
    } else {
        "pending_pixel_review"
    };
    let uncovered = ids
        .iter()
        .filter(|id| !by_class.contains_key(*id))
        .collect::<Vec<_>>();
    write(
        &tmp.path().join("collection.json"),
        &json!({"status":status,"client":source.client,"class_map_sha256":hash,
        "proposed":used,"proposed_ticks":times,"reviewed_only":a.reviewed_only,"open_training_ids":ids,"unfilled_this_round":uncovered,
        "available_before":before,"available_after":after,"frames":total,"queues":queues,"pending_by_hero_id":by_class,
        "image_goal":a.image_goal,"group_goal":a.group_goal,"excluded_matches":included,
        "note":"Counts are a sampling target. Never train directly from this queue."}),
    )?;
    fs::rename(tmp.path(), &a.out)?;
    println!(
        "{status}. {total} review candidates in {} recordings for {} / {} underrepresented heroes. No labels added.",
        queues.len(),
        by_class.len(),
        ids.len()
    );
    Ok(())
}
#[test]
fn no_repeats_or_reuse_of_existing_matches() {
    let earlier = Set::from([(1, 80)]);
    let used = Set::from([9]);
    assert!(!can_use(&earlier, &used, 80, 1));
    assert!(can_use(&earlier, &used, 86, 1));
    assert!(!can_use(&earlier, &used, 86, 9));
}

#[test]
fn never_repeat_moments_across_rounds() {
    assert!(!separated(&[8320, 39040], 39040));
    assert!(!separated(&[39040], 38401));
    assert!(separated(&[39040], 38400));
}

#[test]
fn structures_and_static_subjects_are_lower_priority() -> Result<()> {
    let idx: replay::Index = serde_json::from_value(json!({
    "demo":"example","match_id":1,"client":3,"pauses":{},
    "frames":[
        {"tick":1920,"net":8000,"actors":[
            {"entity":7,"serial":1,"kind":"CCitadelPlayerPawn","hero":35,"hp":100,"pos":[0,0,0]},
            {"entity":9,"serial":2,"kind":"CNPC_Boss_Tier3","hp":12000,"pos":[59,-125,-16]}]},
        {"tick":2560,"net":8640,"actors":[{"entity":7,"serial":1,"kind":"CCitadelPlayerPawn","hero":35,"hp":100,"pos":[0,0,0]}]},
        {"tick":3200,"net":9280,"actors":[{"entity":7,"serial":1,"kind":"CCitadelPlayerPawn","hero":35,"hp":100,"pos":[450,800,400]}]}
    ]}))?;
    assert_eq!(sampling_risk(&idx, &idx.frames[0], 35), (true, true));
    assert_eq!(sampling_risk(&idx, &idx.frames[1], 35), (false, true));
    assert_eq!(sampling_risk(&idx, &idx.frames[2], 35), (false, false));
    Ok(())
}
