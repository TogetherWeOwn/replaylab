use crate::{
    geo::Map,
    replay::{Actor, Frame, Index},
    *,
};
use glam::Vec3;
use rayon::prelude::*;
const M: f32 = 1. / 0.0254;
#[derive(Serialize)]
struct Candidate {
    tick: u32,
    engine: u32,
    viewer: Option<u32>,
    target: u32,
    serial: u32,
    identity: String,
    mode: String,
    position: [f32; 3],
    angles: [f32; 2],
    clip: bool,
    clear: u32,
    foreground: u32,
    mask: u32,
    front: bool,
    back: bool,
    center: [f32; 2],
    command: String,
    pre_roll: u32,
}
struct View {
    eye: Vec3,
    dir: Vec3,
    right: Vec3,
    down: Vec3,
    angles: [f32; 2],
    slot: Option<u32>,
    clip: bool,
}
fn axes(angles: [f32; 2]) -> (Vec3, Vec3, Vec3) {
    let (s, c) = angles[1].to_radians().sin_cos();
    let (v, u) = angles[0].to_radians().sin_cos();
    let dir = Vec3::new(u * c, u * s, -v);
    let right = Vec3::new(s, -c, 0.);
    (dir, right, dir.cross(right))
}
fn shoulder(map: &Map, a: &Actor) -> Option<View> {
    let slot = a.controller.filter(|v| (1..=12).contains(v))?;
    let angles = a.angles?;
    let (dir, right, down) = axes(angles);
    let pivot = Vec3::from(a.pos) + Vec3::Z * 2.28 * M;
    let arm = (right * 1.06 - dir * 2.73) * M;
    let dist = map.trace(pivot, pivot + arm).wall;
    let eye = pivot + arm.normalize() * dist.map_or(arm.length(), |d| (d - 0.12 * M).max(0.));
    Some(View {
        eye,
        dir,
        right,
        down,
        slot: Some(slot),
        angles,
        clip: dist.is_some(),
    })
}
fn visible_actor(a: &Actor) -> bool {
    a.hero.is_some_and(|id| id > 0) && a.hp.is_some_and(|hp| hp > 0)
}
fn point_test(map: &Map, f: &Frame, v: &View, a: &Actor, id: &str) -> Option<Candidate> {
    let size = if a.orb.is_some() || a.skull.is_some() {
        0.
    } else {
        1.
    };
    let base = Vec3::from(a.pos);
    let uv = |pt: Vec3| {
        let diff = pt - v.eye;
        let depth = diff.dot(v.dir);
        if depth < 8. {
            return None;
        }
        let x = 0.5 + 0.375 * diff.dot(v.right) / depth;
        let y = 0.5 + 0.375 * 16. / 9. * diff.dot(v.down) / depth;
        ((0.0..1.).contains(&x) && (0.0..1.).contains(&y)).then_some([x, y])
    };
    let center = uv(base + Vec3::Z * size * M)?;
    let mut clear = 0;
    let mut foreground = 0;
    let mut mask = 0;
    let mut front = false;
    let mut back = false;
    for h in [0.18, 0.55, 0.95, 1.35, 1.72] {
        for w in [-0.26, 0., 0.26] {
            let p = base
                + M * (v.right * w * if size == 0. { 0.4 } else { 1. }
                    + Vec3::Z * if size == 0. { (h - 0.95) * 0.14 } else { h });
            if uv(p).is_none() {
                continue;
            }
            let hit = map.trace(v.eye, p);
            mask |= hit.surface_mask;
            front |= hit.front;
            back |= hit.back;
            if hit.wall.is_some() {
                continue;
            }
            let ray = p - v.eye;
            if f.actors.iter().any(|b| {
                if a.entity == b.entity
                    || !b.hp.is_some_and(|x| x > 0)
                    || !(b.hero.is_some() || b.kind.starts_with("CNPC_"))
                {
                    return false;
                }
                let delta = Vec3::from(b.pos) + Vec3::Z * M - v.eye;
                let t = delta.dot(ray) / ray.length_squared();
                let q = delta - t * ray;
                t > 0.005 && t < 0.995 && q.truncate().length() < 0.47 * M && q.z.abs() < 1.12 * M
            }) {
                foreground += 1;
                continue;
            }
            clear += 1;
        }
    }
    let command = match v.slot {
        Some(s) => format!("spec_player {s}"),
        None => format!(
            "spec_goto {:.3} {:.3} {:.3} {:.3} {:.3}",
            v.eye.x, v.eye.y, v.eye.z, v.angles[0], v.angles[1]
        ),
    };
    Some(Candidate {
        tick: f.tick,
        engine: f.net,
        viewer: v.slot,
        target: a.entity,
        serial: a.serial,
        identity: id.into(),
        mode: if v.slot.is_some() { "player" } else { "fly" }.into(),
        position: v.eye.to_array(),
        angles: v.angles,
        clip: v.clip,
        clear,
        foreground,
        mask,
        front,
        back,
        center,
        command,
        pre_roll: f.tick.saturating_sub(128).max(1),
    })
}
fn frame(map: &Map, index: &Index, f: &Frame, filter: Option<u32>, fly: u32) -> Vec<Candidate> {
    let Some(now) = index.seconds(f) else {
        return vec![];
    };
    let mut out = vec![];
    let views: Vec<_> = f
        .actors
        .iter()
        .filter(|a| visible_actor(a))
        .filter_map(|a| shoulder(map, a))
        .collect();
    for a in &f.actors {
        if filter.is_some() && filter != a.hero {
            continue;
        }
        let id = if visible_actor(a) {
            format!("hero_{}", a.hero.unwrap())
        } else if let Some((_, start, open, close, _)) = a.orb {
            if now < start as f64 || now >= close as f64 {
                continue;
            }
            if (now - open as f64).abs() < 0.05 || close as f64 - now < 0.05 {
                "orb_boundary"
            } else if now < open as f64 {
                "orb_closed"
            } else {
                "orb_window"
            }
            .into()
        } else if a.skull.is_some() && a.hp.unwrap_or(0) > 0 {
            "deadhead".into()
        } else if a.kind.starts_with("CNPC_") && a.hp.unwrap_or(0) > 0 {
            a.kind.clone()
        } else {
            continue;
        };
        for v in &views {
            if a.controller.is_some() && v.slot == a.controller {
                continue;
            }
            if let Some(row) = point_test(map, f, v, a, &id) {
                out.push(row)
            }
        }
        if !visible_actor(a) && a.orb.is_none() && a.skull.is_none() {
            continue;
        }
        let pivot = Vec3::from(a.pos) + Vec3::Z * if visible_actor(a) { M } else { 0. };
        for i in 0..fly {
            let angles = [
                8. + (i % 3) as f32 * 5.,
                (360. * i as f32 / fly as f32 + ((f.tick ^ a.entity) % 360) as f32) % 360.,
            ];
            let (dir, right, down) = axes(angles);
            let eye = pivot
                - dir
                    * if visible_actor(a) {
                        (6. + (i % 4) as f32 * 2.) * M
                    } else {
                        210.
                    };
            if map.trace(pivot, eye).wall.is_some() {
                continue;
            }
            let v = View {
                eye,
                dir,
                right,
                down,
                angles,
                slot: None,
                clip: false,
            };
            if let Some(row) = point_test(map, f, &v, a, &id) {
                out.push(row)
            }
        }
    }
    out
}
pub fn run(home: &Path, path: &Path, out: &Path, hero: Option<u32>, fly: u32) -> Result<()> {
    ensure!(fly <= 360, "Use up to one view per degree");
    let s = install::identity()?.1;
    let idx: Index = read(&path.join("index.json"))?;
    ensure!(s.client == idx.client, "Stale index");
    ensure!(!out.exists(), "Choose a new queue path");
    let dir = match install::active(home, &s) {
        Ok(dir) => dir,
        Err(_) => {
            install::build(home, false, false)?;
            install::active(home, &s)?
        }
    };
    let roster = install::heroes(&dir)?;
    for a in idx
        .frames
        .iter()
        .flat_map(|f| &f.actors)
        .filter(|a| visible_actor(a))
    {
        ensure!(
            roster.contains_key(&a.hero.unwrap()),
            "Unrecognized hero ID. Hold this recording."
        );
    }
    let map = Map::open(&dir)?;
    let rows: Vec<_> = idx
        .frames
        .par_iter()
        .flat_map_iter(|f| frame(&map, &idx, f, hero, fly))
        .collect();
    let mut rows = rows;
    rows.sort_by_key(|r| (r.tick, r.viewer, r.target, r.angles[1].to_bits()));
    println!(
        "{} candidates. {} with clear samples. All pending pixel review.",
        rows.len(),
        rows.iter().filter(|r| r.clear > 0).count()
    );
    write(
        out,
        &serde_json::json!({"source":s,"match_id":idx.match_id,"demo":idx.demo,"status":"pending","rows":rows}),
    )
}
#[test]
fn basis() {
    let (f, r, d) = axes([0., 0.]);
    assert_eq!(f, Vec3::X);
    assert_eq!(r, -Vec3::Y);
    assert_eq!(d, -Vec3::Z);
}
