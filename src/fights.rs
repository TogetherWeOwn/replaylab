//! Candidate camera poses for offline study. No game input or labels.
use super::*;
use crate::replay::combat::{self, Exchange, Handle};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

impl Handle {
    fn resolve<'a>(&self, f: &'a Frame) -> Option<&'a Actor> {
        f.actors.iter().find(|x| {
            x.entity == self.id
                && x.serial == self.serial
                && x.hp.is_some_and(|v| v > 0)
                && x.in_stream == Some(true)
        })
    }
}
#[derive(Serialize)]
struct FightView {
    zone: usize,
    class: String,
    #[serde(flatten)]
    camera: pose::Camera,
    hero_shot: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    retaliation: Option<u32>,
    hero: [u32; 2],
    unit: [u32; 2],
    neutral_xy: [f32; 2],
    hero_xy: [f32; 2],
    rays: [usize; 2],
    depth: f32,
    other_candidates: usize,
}

fn earlier_tick(shot: u32, retaliation: u32, lead: u32) -> Option<u32> {
    if !(1..=128).contains(&retaliation.checked_sub(shot)?) {
        return None;
    }
    retaliation.checked_sub(lead).filter(|t| *t >= shot)
}

fn request(mid: u32, views: &[FightView]) -> pose::Request {
    let mut by_actor = BTreeMap::<_, BTreeSet<u32>>::new();
    let mut cameras = vec![];
    for v in views {
        for actor in [v.unit, v.hero] {
            by_actor.entry(actor).or_default().insert(v.camera.tick);
        }
        if !cameras.contains(&v.camera) {
            cameras.push(v.camera);
        }
    }
    pose::Request {
        match_id: mid,
        actors: by_actor
            .into_iter()
            .map(|([entity, serial], ticks)| replay::motion::Selection {
                entity,
                serial,
                ticks: ticks.into_iter().collect(),
            })
            .collect(),
        cameras,
        map_sightlines: true,
    }
}

fn eye_for(center: Vec3, angles: [f32; 2], depth: f32, pixel: [f32; 2]) -> [f32; 3] {
    let (dir, right, down) = axes(angles);
    (center
        - depth
            * M
            * (dir + right * ((pixel[0] - 1280.) / 960.) + down * ((pixel[1] - 720.) / 960.)))
        .to_array()
}
fn zones(area: Viewport) -> [[f32; 2]; 13] {
    let [left, top] = area.offset.map(|v| v as f32);
    let [width, height] = area.size.map(|v| v as f32);
    [
        [400., 240.],
        [1280., 240.],
        [2160., 240.],
        [400., 720.],
        [1280., 720.],
        [2160., 720.],
        [400., 1200.],
        [1280., 1200.],
        [2160., 1200.],
        [left + 12., 720.],
        [left + width - 12., 720.],
        [1280., top + 12.],
        [1280., top + height - 12.],
    ]
}

#[test]
fn inset_projection_uses_the_original_camera_lens() -> Result<()> {
    let area = viewport::HudView::InsetClear.viewport([2560, 1440])?;
    assert_eq!(
        &zones(area)[9..],
        &[[140., 720.], [2420., 720.], [1280., 84.], [1280., 1356.]]
    );
    for xy in zones(area) {
        assert!(area.contains(xy[0], xy[1]));
        for angles in [[0., 0.], [18., 233.], [-5., 48.]] {
            let subject = Vec3::new(322., -255., 116.);
            let eye = eye_for(subject, angles, 8., xy);
            let [x, y, _] = fly_view(eye, angles).project(subject, 2560, 1440).unwrap();
            assert!((x - xy[0]).abs() < 0.01 && (y - xy[1]).abs() < 0.01)
        }
    }
    let raw = Viewport::full([2560, 1440]);
    for [x, y] in &zones(raw)[9..] {
        assert!(!area.contains(*x, *y));
    }
    assert!(edge_check([140., 720., 40.], 0.8, area));
    assert!(!edge_check([140., 720., 40.], 0.8, raw));
    Ok(())
}

pub fn run(
    home: &Path,
    index: &Path,
    pairs: &Path,
    out: &Path,
    reference: Option<[u64; 2]>,
) -> Result<()> {
    ensure!(!out.exists(), "Choose a new report");
    let source = index.join("index.json");
    let idx: Index = read(&source)?;
    let (source_build, cache) = match reference {
        None => {
            let s = npc::Catalog::training(home)?.source;
            let cache = install::active(home, &s)?;
            (s, cache)
        }
        Some([build, generation]) => {
            let path = index.with_file_name(format!("poses-{}.json", idx.match_id));
            let previous: serde_json::Value = read(&path)?;
            let receipt: serde_json::Value = read(
                &home
                    .join("library")
                    .join(idx.match_id.to_string())
                    .join("verified.json"),
            )?;
            ensure!(
                previous["match"] == idx.match_id
                    && previous["demo"] == idx.demo
                    && previous["index"] == install::sha(&source)?
                    && previous["pairs"] == install::sha(pairs)?
                    && receipt["sha256"] == idx.demo
                    && receipt["client"] == idx.client,
                "Different reference recording, pairs or index"
            );
            let cache = home.join(format!("build-{}-{}", build, generation));
            let manifest: install::Manifest = read(&cache.join("manifest.json"))?;
            ensure!(manifest.source.build == build, "Different build");
            install::valid(&cache, &manifest.source)?;
            (manifest.source, cache)
        }
    };
    let dem = home
        .join("library")
        .join(idx.match_id.to_string())
        .join(format!("{}.dem", idx.match_id));
    ensure!(
        idx.client == source_build.client && idx.demo == install::sha(&dem)?,
        "Stale index"
    );
    let map = Map::open(&cache)?;
    let area = viewport::HudView::InsetClear.viewport([2560, 1440])?;
    let exchange: Vec<Exchange> = read(pairs)?;
    let (eligible, views) = candidates(&idx, &exchange, &map, area, 0)?;
    let report = json!({"purpose":"Offline candidates only. No visual verification, commands, labels or game input.","match":idx.match_id,"demo":idx.demo,"index":install::sha(&source)?,"pairs":install::sha(pairs)?,"build":source_build.build,"reference":reference,"viewport":area,"eligible":eligible,"views":views});
    let mut tmp = tempfile::NamedTempFile::new_in(out.parent().context("Missing parent")?)?;
    serde_json::to_writer_pretty(&mut tmp, &report)?;
    tmp.persist_noclobber(out)?;
    println!("{} poses across {eligible} exchanges", views.len());
    Ok(())
}

fn candidates(
    idx: &Index,
    exchange: &[Exchange],
    map: &Map,
    area: Viewport,
    lead: u32,
) -> Result<(usize, Vec<FightView>)> {
    let play = idx.play.context("No active period")?;
    let targets = zones(area);
    let frames: BTreeMap<_, _> = idx.frames.iter().map(|f| (f.tick, f)).collect();
    ensure!(frames.len() == idx.frames.len(), "Duplicate recording tick");
    let mut views = vec![];
    let mut eligible = 0;
    for pair in exchange
        .iter()
        .filter(|x| x.mid == idx.match_id && npc::target(&x.kind))
    {
        let Some(tick) = earlier_tick(pair.shot, pair.retaliation, lead) else {
            continue;
        };
        let (Some(&start), Some(&end), Some(&f)) = (
            frames.get(&pair.shot),
            frames.get(&pair.retaliation),
            frames.get(&tick),
        ) else {
            continue;
        };
        if ![start, f, end].iter().all(|fr| {
            play.contains(fr.tick)
                && fr.net.checked_sub(start.net) == Some(fr.tick - start.tick)
                && pair.hero.resolve(fr).is_some_and(Actor::living_hero)
                && pair.unit.resolve(fr).is_some_and(|x| {
                    x.team == Some(4)
                        && x.unit
                            .as_ref()
                            .is_some_and(|u| u.in_stream && u.class.as_deref() == Some(&pair.kind))
                })
        }) {
            continue;
        }
        eligible += 1;
        let target = pair.unit.resolve(f).context("Actor changed")?;
        let pivot = Vec3::from(target.pos) + Vec3::Z * pivot_height(target) * M;
        let hero = pair.hero.resolve(f).context("Hero changed")?;
        let choose = |(zone, xy): (usize, &[f32; 2])| {
            let mut best = None;
            let mut max_score = 0;
            for i in 0..48 {
                let depth = [6., 10., 15.][(i / 16 + zone) % 3] * pivot_height(target).max(1.);
                // Keep the eye above the target even when it projects at the top.
                let pitch =
                    [4., 12., 1.][(i + zone) % 3] - ((xy[1] - 720.) / 960.).atan().to_degrees();
                let angles = [pitch, ((i % 16) as f32) * 22.5];
                let eye = eye_for(pivot, angles, depth, *xy);
                if map.trace(Vec3::from(eye), pivot).wall.is_some()
                    || map.enclosure(eye).suspect
                    || !lens_risks(f, eye, target.entity).is_empty()
                {
                    continue;
                }
                let pose = [
                    eye[0] as f64,
                    eye[1] as f64,
                    eye[2] as f64,
                    angles[0] as f64,
                    angles[1] as f64,
                    0.,
                ];
                // Only the two participants affect the score. Inspect the whole scene for the winning pose.
                let pair_view = inspect_actors(
                    map,
                    [target, hero].into_iter(),
                    &recorded_view(pose),
                    target.entity,
                    area,
                    false,
                );
                let [n, h] = pair_view.as_slice() else {
                    continue;
                };
                if n.clear < 6
                    || h.clear < 10
                    || !area.contains(h.x, h.y)
                    || !area.contains(n.x, n.y)
                    || (n.x - xy[0]).abs() > 2.
                    || (n.y - xy[1]).abs() > 2.
                    || (n.x - h.x).hypot(n.y - h.y) < 70.
                {
                    continue;
                }
                let score = n.clear + h.clear;
                if score > max_score {
                    max_score = score;
                    best = Some(pose);
                    if score == 70 || (zone >= 9 && score >= 52) {
                        break;
                    }
                }
            }
            let pose = best?;
            let scene = inspect_candidates(map, f, pose, target.entity, area, false);
            let n = scene.iter().find(|x| x.id == target.entity)?;
            let h = scene.iter().find(|x| x.id == hero.entity)?;
            let others = scene
                .iter()
                .filter(|x| x.clear > 0 && x.id != target.entity && x.id != hero.entity)
                .count();
            Some(FightView {
                zone,
                class: pair.kind.clone(),
                hero_shot: start.tick,
                camera: pose::Camera {
                    tick: f.tick,
                    engine: f.net,
                    pose,
                },
                retaliation: (lead > 0).then_some(end.tick),
                hero: [hero.entity, hero.serial],
                unit: [target.entity, target.serial],
                neutral_xy: [n.x, n.y],
                hero_xy: [h.x, h.y],
                rays: [n.clear, h.clear],
                depth: n.depth_m,
                other_candidates: others,
            })
        };
        let chosen: Vec<_> = targets.par_iter().enumerate().map(choose).collect();
        views.extend(chosen.into_iter().flatten());
    }
    ensure!(!views.is_empty(), "No usable paired views");
    Ok((eligible, views))
}

pub(crate) fn study(home: &Path, mid: u32, out: &Path, lead: u32) -> Result<()> {
    ensure!(!out.exists(), "Choose a new study directory");
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stage = tempfile::tempdir_in(parent)?;
    let recordings = home.join("library").join(mid.to_string());
    let demo = recordings.join(format!("{mid}.dem"));
    ensure!(
        demo.is_file() && recordings.join("verified.json").is_file(),
        "Missing verified match {mid}"
    );
    let catalog = npc::Catalog::training(home)?;
    let build = catalog.source.clone();
    let events = combat::exchanges(home, mid)?;
    ensure!(
        events.client == build.client && install::identity()?.1 == build,
        "Game changed during combat scan"
    );
    let ticks: BTreeSet<_> = events
        .pairs
        .iter()
        .filter_map(|pair| {
            let tick = earlier_tick(pair.shot, pair.retaliation, lead)?;
            Some([pair.shot, tick, pair.retaliation])
        })
        .flatten()
        .collect();
    ensure!(
        !ticks.is_empty(),
        "No qualifying neutral exchanges at this lead time"
    );
    let area = viewport::HudView::InsetClear.viewport([2560, 1440])?;
    let (eligible, views) = {
        let temp = tempfile::tempdir_in(parent)?;
        let src = temp.path().join("input");
        replay::run_with_units(
            &demo,
            &src,
            ticks.into_iter().collect(),
            0,
            build.client,
            Some(catalog),
        )?;
        let idx: Index = read(&src.join("index.json"))?;
        ensure!(
            idx.match_id == mid && idx.demo == events.demo && idx.client == events.client,
            "Recording changed before planning"
        );
        let map = Map::open(&install::active(home, &build)?)?;
        candidates(&idx, &events.pairs, &map, area, lead)?
    };
    let plan = request(mid, &views);
    let dir = stage.path();
    write(&dir.join("exchanges.json"), &events.pairs)?;
    write(&dir.join("views.json"), &views)?;
    write(&dir.join("plan.json"), &plan)?;
    let camera_count = plan.cameras.len();
    let counts = pose::analyze(
        home,
        plan,
        &dir.join("motion.json"),
        true,
        Some((&build, &events.demo)),
    )?;
    let mut files = BTreeMap::new();
    for name in ["exchanges.json", "views.json", "plan.json", "motion.json"] {
        files.insert(name, install::sha(&dir.join(name))?);
    }
    let summary = json!({
        "schema":1,"match_id":mid,"demo":events.demo,"source":build,"lead_ticks":lead,
        "eligible":eligible,"exchanges":events.pairs.len(),"views":views.len(),
        "cameras":camera_count,"viewport":area,"counts":counts,"sha256":files,
        "labels_produced":0,"note":"Numerical study of selected participants. Other actors and effects may hide them. No rendered image or label."
    });
    write(&dir.join("study.json"), &summary)?;
    ensure!(!out.exists(), "Study destination changed");
    std::fs::rename(stage.path(), out)?;
    println!(
        "{}",
        json!({"study":out,"eligible":eligible,"cameras":camera_count,"counts":counts})
    );
    Ok(())
}

#[test]
fn lead_is_measured_from_the_response_and_cannot_precede_the_shot() {
    assert_eq!(earlier_tick(100, 103, 0), Some(103));
    assert_eq!(earlier_tick(100, 103, 1), Some(102));
    assert_eq!(earlier_tick(100, 103, 3), Some(100));
    assert_eq!(earlier_tick(100, 103, 4), None);
    assert_eq!(earlier_tick(100, 99, 0), None);
    assert_eq!(earlier_tick(100, 100, 0), None);
    assert_eq!(earlier_tick(100, 229, 1), None);
    assert_eq!(earlier_tick(0, 1, 2), None);
}
