//! Coverage-guided, resumable collection of review candidates. The queue is
//! never an export and never increments accepted coverage by itself.
use crate::*;
use anyhow::Context;
use rayon::prelude::*;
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
    /// Recordings to hold out even before any frame from them has been exported.
    #[arg(long = "reserve-match", value_delimiter=',', value_parser=clap::value_parser!(u32).range(1..))]
    pub reserve_match: Vec<u32>,
    #[arg(long)]
    pub image_goal: u64,
    /// Count only images and groups backed by real reviewed captures.
    #[arg(long)]
    pub reviewed_only: bool,
    /// Reject mixed coverage input. Reserved sets are used only to exclude matches.
    #[arg(long)]
    pub require_clock_proof: bool,
    #[arg(long)]
    pub group_goal: u64,
    /// Maximum scenes proposed per round, across all heroes.
    #[arg(long, default_value_t = 24)]
    pub limit: usize,
    /// Vary the actual camera angle so subjects appear away from screen center.
    #[arg(long)]
    pub varied: bool,
    /// Views per identity, from different recordings.
    #[arg(long, default_value_t = 2)]
    pub per_hero: usize,
    /// Use up to this many slots from --limit for isolated NPCs on joint exports.
    #[arg(long, default_value_t = 0)]
    pub unit_views: usize,
    /// Compare installed neutral spawns with training evidence before seeking new recordings.
    #[arg(long, requires = "unit_views")]
    pub map_spawns: bool,
    /// Optional additional NPC index for a local library match indexed before --npcs.
    #[arg(long = "unit-index", requires = "unit_views")]
    pub unit_indexes: Vec<PathBuf>,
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
    proposed_units: Set<(u32, String)>,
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
    npc_sha256: Option<String>,
    state: String,
}
struct Library {
    path: PathBuf,
    index: replay::Index,
    available: Set<u32>,
    units: Set<String>,
    index_dir: PathBuf,
    index_sha256: String,
    enriched: bool,
}
impl Library {
    // Older indexes can lack active match boundaries or appearance history.
    // Bind later checks to the exact data used by the planner. Never replace
    // the downloaded index or its receipt.
    fn review_index(
        &self,
        stage: &Path,
        dest: &Path,
        registry: &npc::Catalog,
    ) -> Result<(PathBuf, String)> {
        ensure!(
            install::sha(&self.index_dir.join("index.json"))? == self.index_sha256,
            "Index changed during collection"
        );
        ensure!(
            !self.index.needs_hero_models(),
            "Incomplete hero model history"
        );
        self.index.active()?;
        if !self.enriched {
            registry.verify(&self.index, &self.index_dir.join("npcs.json"))?;
            return Ok((
                std::path::absolute(&self.index_dir)?,
                self.index_sha256.clone(),
            ));
        }
        let name = format!("review-index-{}", self.index.match_id);
        let dir = stage.join(&name);
        fs::create_dir(&dir)?;
        let p = dir.join("index.json");
        write(&p, &self.index)?;
        let npcs = dir.join("npcs.json");
        fs::copy(self.index_dir.join("npcs.json"), &npcs)?;
        registry.verify(&self.index, &npcs)?;
        Ok((std::path::absolute(dest)?.join(name), install::sha(&p)?))
    }
}
fn load(
    path: &Path,
    source: &install::Source,
    registry: Option<&npc::Catalog>,
    alternate: Option<&PathBuf>,
) -> Result<Option<Library>> {
    let meta: Receipt = read(&path.join("verified.json"))?;
    if meta.client != source.client {
        return Ok(None);
    }
    // An older hero-only index cannot identify secondary NPCs. Never call
    // such a camera proposal isolated on a joint review.
    if registry.is_some() && alternate.is_none() && meta.npc_sha256.is_none() {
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
    if let Some(ref h) = meta.npc_sha256 {
        ensure!(
            install::sha(&path.join("index/npcs.json"))? == *h,
            "Changed NPC index"
        );
    }
    let mut index_dir = path.join("index");
    if let Some(other) = alternate {
        index_dir = other.clone();
    }
    let index_sha256 = install::sha(&index_dir.join("index.json"))?;
    let mut index: replay::Index = read(&index_dir.join("index.json"))?;
    let enriched = index.play.is_none() || index.needs_hero_models();
    if enriched {
        let (play, models) = replay::play::with_models(&rec, meta.match_id, source.client)?;
        index.play = Some(play);
        models.fill(&mut index.frames);
        ensure!(
            install::sha(&rec)? == meta.sha256,
            "Recording changed during state scan"
        );
    }
    let mut units = Set::new();
    if let Some(cat) = registry
        && (alternate.is_some() || meta.npc_sha256.is_some())
    {
        cat.verify(&index, &index_dir.join("npcs.json"))?;
        for actor in index
            .frames
            .iter()
            .filter(|f| f.tick >= 1920 && index.seconds(f).is_some())
            .flat_map(|f| &f.actors)
        {
            if actor.review_candidate()
                && actor.known_form()
                && let Some(u) = actor.unit.as_ref()
                && u.in_stream
                && let Some(k) = u.class.as_deref()
            {
                units.insert(npc::visual(k).to_string());
            }
        }
    }
    ensure!(
        index.client == source.client
            && meta.match_id == index.match_id
            && meta.sha256 == index.demo,
        "Mismatched index"
    );
    let available = index
        .frames
        .iter()
        .filter(|f| f.tick >= 1920 && index.seconds(f).is_some())
        .flat_map(|f| &f.actors)
        .filter(|a| a.review_candidate() && a.known_form())
        .filter_map(|a| a.hero)
        .filter(|&v| v > 0)
        .collect();
    Ok(Some(Library {
        path: path.to_owned(),
        units,
        index_dir,
        index_sha256,
        enriched,
        index,
        available,
    }))
}
#[derive(Serialize, Default, PartialEq, Debug)]
struct Opportunities {
    indexed_matches: usize,
    unused_matches: usize,
}
fn unit_supply<'a>(
    deficits: &[String],
    used: &Set<(u32, String)>,
    groups: impl IntoIterator<Item = (u32, &'a Set<String>)>,
) -> Map<String, Opportunities> {
    let mut counts: Map<_, _> = deficits
        .iter()
        .cloned()
        .map(|k| (k, Opportunities::default()))
        .collect();
    for (mid, classes) in groups {
        for k in classes {
            if let Some(row) = counts.get_mut(k) {
                row.indexed_matches += 1;
                row.unused_matches += usize::from(!used.contains(&(mid, k.clone())));
            }
        }
    }
    counts
}
#[test]
fn availability_distinguishes_unseen_roles_and_previously_queued_matches() {
    let needs = vec!["walker".to_string(), "neutral_plant".into(), "rat".into()];
    let first = Set::from(["rat".into(), "walker".into()]);
    let second = Set::from(["walker".into(), "base_sentry".into()]);
    let prev = Set::from([(1, "rat".to_owned()), (1, "walker".into())]);
    let counts = unit_supply(&needs, &prev, [(1, &first), (2, &second)]);
    assert_eq!(counts.len(), 3);
    assert_eq!(counts["neutral_plant"], Opportunities::default());
    assert_eq!(
        counts["walker"],
        Opportunities {
            indexed_matches: 2,
            unused_matches: 1
        }
    );
    assert_eq!(
        counts["rat"],
        Opportunities {
            indexed_matches: 1,
            unused_matches: 0
        }
    );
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
        .find(|a| a.hero == Some(hero) && a.review_candidate())
    else {
        return (true, true);
    };
    let p = glam::Vec3::from(a.pos);
    let structure = f.actors.iter().any(|b| {
        b.kind.starts_with("CNPC_Boss")
            && b.review_candidate()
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
                        && v.review_candidate()
                        && p.distance_squared(v.pos.into()) < 16.0
                })
        });
    (structure, quiet)
}
/// NPC counts always require actual reviewed training images. The original
/// replay role remains in the queue, while the workload uses visual classes.
fn unit_deficits(report: &Value, images: u64, groups: u64) -> Result<Vec<String>> {
    let mut keys = vec![];
    for c in report["classes"].as_array().context("Missing classes")? {
        let name = c["class"].as_str().context("Missing class")?;
        if name.starts_with("hero_") {
            continue;
        }
        let t = &c["split"]["train"];
        let n = t["reviewed_images"]
            .as_u64()
            .context("Missing reviewed image count")?;
        let g = t["reviewed_groups"]
            .as_u64()
            .context("Missing reviewed recording count")?;
        if n < images || g < groups {
            keys.push((g.min(groups), n.min(images), name.to_owned()));
        }
    }
    keys.sort();
    Ok(keys.into_iter().map(|(_, _, key)| key).collect())
}
// Lack of a static site is weak evidence. Any eligible local recording or
// actual reviewed training observation outweighs it. Never inspect validation
// or test-only instances to prioritize acquisition.
fn without_source(
    missing: &Set<String>,
    counts: &Map<String, Opportunities>,
    report: &Value,
) -> Result<Set<String>> {
    let mut skipped = Set::new();
    for row in report["classes"].as_array().context("Missing classes")? {
        let key = row["class"].as_str().context("Missing name")?;
        if missing.contains(key)
            && counts.get(key).is_some_and(|r| r.indexed_matches == 0)
            && row["split"]["train"]["reviewed_images"]
                .as_u64()
                .context("Missing training count")?
                == 0
        {
            skipped.insert(key.into());
        }
    }
    Ok(skipped)
}

#[test]
fn no_static_site_does_not_override_real_examples_or_hide_gaps() -> Result<()> {
    let missing = Set::from(["neutral_a".into(), "neutral_b".into(), "neutral_c".into()]);
    let rows: Vec<_>=["neutral_a","neutral_b","neutral_c","neutral_d"].into_iter().map(|k|
        json!({"class":k,"split":{"train":{"reviewed_images":u32::from(k=="neutral_b"),"reviewed_groups":0},"val":{"reviewed_images":20}}})).collect();
    let report = json!({"classes":rows});
    let units = unit_deficits(&report, 10, 3)?;
    let available = Set::from(["neutral_c".into()]);
    let counts = unit_supply(&units, &Set::new(), [(70, &available)]);
    let cleared = without_source(&missing, &counts, &report)?;
    ensure!(cleared == Set::from(["neutral_a".into()]) && units.len() == 4);
    ensure!(coverage_status(0, cleared.len(), 0) == "npc_coverage_pending");
    Ok(())
}

fn coverage_status(heroes: usize, units: usize, queued: usize) -> &'static str {
    if heroes == 0 && units == 0 {
        "count_goals_met"
    } else if queued == 0 && heroes == 0 {
        "npc_coverage_pending"
    } else if queued == 0 {
        "no_new_candidates"
    } else {
        "pending_pixel_review"
    }
}
#[test]
fn hero_coverage_cannot_mask_npc_gaps() -> Result<()> {
    let report = json!({"classes":[
        {"class":"hero_5"},
        {"class":"walker","split":{"train":{"reviewed_images":9,"reviewed_groups":1},"val":{"reviewed_groups":5}}},
        {"class":"neutral_plant","split":{"train":{"reviewed_images":0,"reviewed_groups":0,"images":200}}},
        {"class":"rat","split":{"train":{"reviewed_images":11,"reviewed_groups":2}}}
    ]});
    let units = unit_deficits(&report, 5, 2)?;
    assert_eq!(units, vec!["neutral_plant", "walker"]);
    assert_eq!(coverage_status(0, units.len(), 0), "npc_coverage_pending");
    assert_eq!(coverage_status(0, units.len(), 1), "pending_pixel_review");
    assert_eq!(coverage_status(0, 0, 0), "count_goals_met");
    assert_eq!(coverage_status(1, 0, 0), "no_new_candidates");
    Ok(())
}

pub fn run(home: &Path, a: Collect) -> Result<()> {
    ensure!(
        a.limit > 0 && a.limit <= 1000 && a.per_hero > 0 && a.per_hero <= 100,
        "Invalid collection limits"
    );
    ensure!(!a.out.exists(), "Use a fresh round directory");
    let report = quality::coverage_report(&a.dataset, a.require_clock_proof)?;
    ensure!(
        a.unit_views <= a.limit && (a.unit_views > 0 || a.unit_indexes.is_empty()),
        "Reserve at most --limit NPC slots and supply --unit-views before supplemental indexes"
    );
    ensure!(
        a.unit_views == 0 || report["scope"] == "hero identities and NPCs",
        "Use --unit-views with a joint dataset"
    );
    let source = install::identity()?.1;
    let mut units = unit_deficits(&report, a.image_goal, a.group_goal)?;
    units.retain(|key| npc::target(key));
    let registry = (report["scope"] == "hero identities and NPCs")
        .then(|| npc::Catalog::training(home))
        .transpose()?;
    ensure!(
        !a.map_spawns || a.unit_views > 0,
        "Enable NPC coverage to inspect the map"
    );
    let spawn_sites = a
        .map_spawns
        .then(|| spawns::scan(home, registry.as_ref().context("No unit catalog")?))
        .transpose()?;
    let mut supplements = Map::<u32, PathBuf>::new();
    for dir in &a.unit_indexes {
        let v: Value = read(&dir.join("npcs.json"))?;
        let mid: u32 = serde_json::from_value(v["match_id"].clone())?;
        ensure!(
            supplements.insert(mid, dir.clone()).is_none(),
            "Duplicate supplemental index"
        );
    }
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
    included.extend(a.reserve_match.iter().copied());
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
    let (mut used, mut times, mut unit_history) = if let Some(prev) = a.after {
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
                    == history.proposed.len() + history.proposed_units.len()
                && history
                    .proposed_units
                    .iter()
                    .all(|(m, _)| history.proposed_ticks.contains_key(m))
                && history.proposed_ticks.iter().all(|(mid, ticks)| {
                    let n = history.proposed.iter().filter(|(m, _)| m == mid).count()
                        + history
                            .proposed_units
                            .iter()
                            .filter(|(m, _)| m == mid)
                            .count();
                    ticks.len() == n
                        && ticks
                            .iter()
                            .enumerate()
                            .all(|(i, &t)| t >= 1920 && separated(&ticks[..i], t))
                }),
            "Incomplete proposed timestamps"
        );
        included.extend(history.excluded_matches);
        (
            history.proposed,
            history.proposed_ticks,
            history.proposed_units,
        )
    } else {
        (Set::new(), Map::<u32, Vec<u32>>::new(), Set::new())
    };
    // Prefer a new identity among unresolved deficits. A proposal is never added to coverage.
    let mut rounds = Map::<u32, usize>::new();
    for &(_, hero) in &used {
        *rounds.entry(hero).or_default() += 1;
    }
    ids.sort_by_key(|h| rounds.get(h).copied().unwrap_or_default());
    let mut prior = Map::<String, usize>::new();
    for (_, key) in &unit_history {
        *prior.entry(key.clone()).or_default() += 1;
    }
    units.sort_by_key(|k| prior.get(k).copied().unwrap_or_default());
    let want_units = a.unit_views > 0 && !units.is_empty();
    let root = home.join("library");
    for mid in supplements.keys() {
        ensure!(
            root.join(mid.to_string()).join("verified.json").is_file() && !included.contains(mid),
            "Use an unreserved library recording for the supplemental index"
        );
    }
    let mut recordings = vec![];
    let update = |recordings: &mut Vec<Library>| -> Result<()> {
        if (!ids.is_empty() || want_units) && root.exists() {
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
                if let Some(l) = load(&e.path(), &source, registry.as_ref(), supplements.get(&mid))?
                {
                    recordings.push(l)
                }
            }
            recordings.sort_by_key(|r| r.index.match_id);
            ensure!(
                supplements
                    .keys()
                    .all(|mid| recordings.iter().any(|r| r.index.match_id == *mid)),
                "Unusable or incompatible supplementary recording"
            );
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
    let npc_counts = |recs: &[Library]| {
        unit_supply(
            &units,
            &unit_history,
            recs.iter().map(|r| (r.index.match_id, &r.units)),
        )
    };
    let available_units_before = npc_counts(&recordings);
    let mut gaps: Map<u32, usize> = before
        .iter()
        .map(|(&id, &n)| (id, a.per_hero.saturating_sub(n)))
        .collect();
    let have = before.values().map(|&n| n.min(a.per_hero)).sum();
    let no_source = match spawn_sites.as_ref() {
        Some(m) => without_source(&m.no_static_spawn, &available_units_before, &report)?,
        None => Set::new(),
    };
    let npc_slots = a
        .unit_views
        .min(units.len().saturating_sub(no_source.len()));
    let mut slots = (a.limit - npc_slots)
        .min(a.per_hero * ids.len())
        .saturating_sub(have);
    // A public roster cannot establish which NPCs rendered. If no eligible
    // indexed units remain locally, try just one additional joint recording.
    // Never consume an unbounded download budget chasing an inactive role.
    let hero_demand = slots;
    if slots == 0
        && npc_slots > 0
        && !recordings.iter().any(|rec| {
            units.iter().any(|k| {
                rec.units.contains(k) && !unit_history.contains(&(rec.index.match_id, k.clone()))
            })
        })
    {
        for name in roster.names.keys() {
            if let Some(s) = name.strip_prefix("hero_") {
                gaps.insert(s.parse()?, 1);
            }
        }
        slots = 1;
    }
    if a.download > 0 && slots > 0 {
        fetch::acquire(
            home,
            fetch::Fetch {
                count: a.download,
                npcs: report["scope"] == "hero identities and NPCs",
                budget_gib: a.budget_gib,
                max_lookups: a.max_lookups,
                ids: vec![],
                hero: None,
                fill_from: None,
                reviewed_only: false,
                require_clock_proof: false,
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
    let available_units_after = npc_counts(&recordings);
    let map = if recordings.is_empty() {
        None
    } else {
        Some(geo::Map::open(&install::active(home, &source)?)?)
    };
    let mut by_match = Map::<u32, Vec<Value>>::new();

    let mut by_class = Map::<u32, usize>::new();
    let mut placement = plan::scout::Placement::from_report(&report)?;
    let mut total = 0;
    let mut pending_units = Map::<String, u32>::new();
    if let Some(view_map) = &map
        && want_units
    {
        for key in &units {
            if total >= npc_slots {
                break;
            }
            let mut candidates = recordings
                .iter()
                .filter(|r| {
                    r.units.contains(key)
                        && !unit_history.contains(&(r.index.match_id, key.clone()))
                })
                .collect::<Vec<_>>();
            candidates.sort_by_key(|r| {
                (
                    by_match.get(&r.index.match_id).map_or(0, Vec::len),
                    r.index.match_id,
                )
            });
            for rec in candidates {
                let mid = rec.index.match_id;
                let occupied = times.entry(mid).or_default();
                if let Some((tick, row)) = plan::scout::isolated_unit(
                    view_map,
                    &rec.index,
                    key,
                    occupied,
                    placement.prefer(key, a.varied),
                )? {
                    occupied.push(tick);
                    placement.plan(key, serde_json::from_value(row["center"].clone())?);
                    unit_history.insert((mid, key.clone()));
                    pending_units.insert(key.clone(), mid);
                    by_match.entry(mid).or_default().push(row);
                    total += 1;
                    break;
                }
            }
        }
    }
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
                            && idx.seconds(f).is_some()
                            && f.actors
                                .iter()
                                .any(|a| a.hero == Some(hero) && a.review_candidate())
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
                            .filter(|v| v.hero.is_some() && v.review_candidate())
                            .count()
                            / 5,
                        key,
                    )
                });
                let occupied = times.entry(mid).or_default();
                let class = format!("hero_{hero}");
                let preference = placement.prefer(&class, a.varied);
                if let Some((tick, row)) = frames
                    .into_par_iter()
                    .filter(|f| separated(occupied, f.tick))
                    .find_map_first(|f| {
                        plan::isolated(map.as_ref()?, idx, f, hero, 4, preference).map(|mut v| {
                            let (near_structure, stationary) = sampling_risk(idx, f, hero);
                            v["sampling"] =
                                json!({"near_structure":near_structure,"stationary":stationary});
                            (f.tick, v)
                        })
                    })
                {
                    occupied.push(tick);
                    placement.plan(&class, serde_json::from_value(row["center"].clone())?);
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
        let mut queue = json!({"source":source,"match_id":mid,"demo":rec.index.demo,"status":"pending","varied":a.varied,"rows":rows});
        let mut index = rec.index_dir.clone();
        if let Some(cat) = &registry {
            let (path, sha) = rec.review_index(tmp.path(), &a.out, cat)?;
            index = path;
            queue["index_sha256"] = json!(sha);
            queue["isolated"] = json!(true);
            queue["pair"] = json!(false);
        }
        write(&p, &queue)?;
        let file = rec.path.join(format!("{mid}.dem"));
        queues.push(json!({"queue":name,"queue_sha256":install::sha(&p)?,"rows":rows.len(),"match_id":mid,"replay":file,"index":index}));
    }
    ensure!(
        install::identity()?.1 == source,
        "Client changed during planning"
    );
    let status = coverage_status(ids.len(), units.len(), total);
    let uncovered = ids
        .iter()
        .filter(|id| !by_class.contains_key(*id))
        .collect::<Vec<_>>();
    let missed: Vec<_> = units
        .iter()
        .filter(|key| !pending_units.contains_key(*key))
        .collect();
    let absent: Vec<_> = available_units_after
        .iter()
        .filter_map(|(k, n)| (n.indexed_matches == 0).then_some(k))
        .collect();
    write(
        &tmp.path().join("collection.json"),
        &json!({"status":status,"client":source.client,"class_map_sha256":hash,
        "varied":a.varied,"reviewed_train_grid":placement.measured,"planned_center_grid":placement.proposed,"open_npc_classes":units, "pending_by_npc":pending_units, "proposed_units":unit_history,
        "proposed":used,"proposed_ticks":times,"reviewed_only":a.reviewed_only || a.require_clock_proof,"require_clock_proof":a.require_clock_proof,"open_training_ids":ids,"unfilled_this_round":uncovered,
        "map_spawns":spawn_sites, "without_static_or_training_source_before":no_source,
        "hero_download_slots":hero_demand, "download_slots":slots,
        "available_npcs_before":available_units_before,"available_npcs_after":available_units_after,
        "unfilled_npcs_this_round":missed,"no_indexed_npc_source":absent,
        "eligible_recordings":recordings.len(),
        "available_before":before,"available_after":after,"frames":total,"queues":queues,"pending_by_hero_id":by_class,
        "image_goal":a.image_goal,"group_goal":a.group_goal,"excluded_matches":included,
        "note":"Counts are a sampling target. Never train directly from this queue."}),
    )?;
    fs::rename(tmp.path(), &a.out)?;
    println!(
        "{status}. {total} review candidates in {} recordings for {} / {} underrepresented heroes. {} NPC proposals across {} open NPC classes. No labels added.",
        queues.len(),
        by_class.len(),
        ids.len(),
        pending_units.len(),
        units.len()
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
