//! Candidate camera poses for offline study. No game input or labels.
use super::*;
use serde_json::json;

#[derive(Deserialize)]
struct Handle {
    id: u32,
    serial: u32,
}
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
#[derive(Deserialize)]
struct Exchange {
    #[serde(rename = "match")]
    mid: u32,
    kind: String,
    hero: Handle,
    unit: Handle,
    shot: u32,
    retaliation: u32,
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
    let play = idx.play.context("No active period")?;
    let map = Map::open(&cache)?;
    let area = viewport::HudView::InsetClear.viewport([2560, 1440])?;
    let targets = zones(area);
    let exchange: Vec<Exchange> = read(pairs)?;
    let mut views = vec![];
    let mut eligible = 0;
    for pair in exchange
        .iter()
        .filter(|x| x.mid == idx.match_id && npc::target(&x.kind))
    {
        let Some(start) = idx.frames.iter().find(|f| f.tick == pair.shot) else {
            continue;
        };
        let Some(f) = idx.frames.iter().find(|f| f.tick == pair.retaliation) else {
            continue;
        };
        if !(1..=128).contains(&f.tick.saturating_sub(start.tick))
            || ![start, f].iter().all(|fr| {
                play.contains(fr.tick)
                    && pair.hero.resolve(fr).is_some_and(Actor::living_hero)
                    && pair.unit.resolve(fr).is_some_and(|x| {
                        x.team == Some(4)
                            && x.unit.as_ref().is_some_and(|u| {
                                u.in_stream && u.class.as_deref() == Some(&pair.kind)
                            })
                    })
            })
        {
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
                    &map,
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
            let scene = inspect_candidates(&map, f, pose, target.entity, area, false);
            let n = scene.iter().find(|x| x.id == target.entity)?;
            let h = scene.iter().find(|x| x.id == hero.entity)?;
            let others = scene
                .iter()
                .filter(|x| x.clear > 0 && x.id != target.entity && x.id != hero.entity)
                .count();
            Some(json!({
                "zone": zone, "class": pair.kind, "tick": f.tick, "hero_shot": start.tick,
                "engine": f.net, "pose": pose, "hero": [hero.entity, hero.serial],
                "unit": [target.entity, target.serial], "neutral_xy": [n.x,n.y],
                "hero_xy": [h.x,h.y], "rays": [n.clear,h.clear], "depth": n.depth_m,
                "other_candidates": others
            }))
        };
        let chosen: Vec<_> = targets.par_iter().enumerate().map(choose).collect();
        views.extend(chosen.into_iter().flatten());
    }
    ensure!(!views.is_empty(), "No usable paired views");
    let report = json!({"purpose":"Offline candidates only. No visual verification, commands, labels or game input.","match":idx.match_id,"demo":idx.demo,"index":install::sha(&source)?,"pairs":install::sha(pairs)?,"build":source_build.build,"reference":reference,"viewport":area,"eligible":eligible,"views":views});
    let mut tmp = tempfile::NamedTempFile::new_in(out.parent().context("Missing parent")?)?;
    serde_json::to_writer_pretty(&mut tmp, &report)?;
    tmp.persist_noclobber(out)?;
    println!("{} poses across {eligible} exchanges", views.len());
    Ok(())
}
