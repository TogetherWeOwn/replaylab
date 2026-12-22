//! Offline candidate study for moving soul orbs and Graves's skulls.
//! Neither attackability metadata nor a state number certifies visible pixels.
use super::*;
#[path = "orb_index.rs"]
pub mod orb_index;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(clap::Args)]
pub struct Events {
    /// Fresh NPC-aware index with stream membership.
    pub index: PathBuf,
    pub out: PathBuf,
    /// Queue an airborne orb, pickup or Deadhead study.
    #[arg(long, value_enum)]
    pub kind: Kind,
    /// For an orb study, request the time before attackability.
    #[arg(long)]
    pub before: bool,
    /// Require both sides of the same orb opening from one pose. Limit counts pairs.
    #[arg(long, conflicts_with = "before")]
    pub paired: bool,
    #[arg(long)]
    pub subclass: Option<u32>,
    #[arg(long)]
    pub state: Option<i32>,
    #[arg(long)]
    pub tick: Option<u32>,
    #[arg(long)]
    pub actor: Option<u32>,
    #[arg(long, default_value_t = 5)]
    pub limit: usize,
    /// Exclude views with other potentially visible heroes or units.
    #[arg(long)]
    pub isolated: bool,
}
#[derive(clap::ValueEnum, Copy, Clone, PartialEq, Eq)]
pub enum Kind {
    Orb,
    Pickup,
    Deadhead,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct Launch {
    entity: u32,
    serial: u32,
    launch: i32,
    start: f32,
    open: f32,
    close: f32,
    subclass: u32,
    first_net: u32,
    last_net: u32,
}
type Key = (u32, u32, i32);
impl Launch {
    fn key(&self) -> Key {
        (self.entity, self.serial, self.launch)
    }
    fn consistent(&self, a: &Actor) -> bool {
        a.kind == "CItemXP"
            && a.in_stream == Some(true)
            && a.entity == self.entity
            && a.serial == self.serial
            && a.orb
                == Some((
                    self.launch,
                    self.start,
                    self.open,
                    self.close,
                    self.subclass,
                ))
            && self.start > 0.
            && self.start < self.open
            && self.open < self.close
            && self.last_net >= self.first_net
    }
    // A conservative study band. Five ticks from state transitions, at
    // least three more ticks of witnessed updates, and pre-roll before launch.
    fn stage(&self, net: u32, now: f64) -> Option<bool> {
        const GUARD: f64 = 5. / 64.;
        if net < self.first_net
            || net.checked_add(3)? > self.last_net
            || !now.is_finite()
            || now < f64::from(self.start) + GUARD
            || now >= f64::from(self.close) - GUARD
            || (now - f64::from(self.open)).abs() < GUARD
        {
            return None;
        }
        Some(now < f64::from(self.open))
    }
}
#[derive(Serialize)]
struct Record {
    #[serde(flatten)]
    shot: Candidate,
    event: Value,
    other_candidates: usize,
}
fn clocks(launch: &Launch, f: &Frame) -> Option<u32> {
    let ticks = f
        .net
        .checked_sub(launch.first_net)?
        .checked_add(8)?
        .max(128);
    // The verified sequence starts with a 275-tick seek.
    if ticks > 275 {
        return None;
    }
    f.tick.checked_sub(ticks).filter(|v| *v > 0)
}
fn camera(
    map: &Map,
    f: &Frame,
    a: &Actor,
    identity: &str,
    isolated: bool,
) -> Option<(Candidate, usize)> {
    let pos = Vec3::from(a.pos);
    let mut best = None;
    let mut fewest = usize::MAX;
    for i in 0..16 {
        let angles = [
            [9., 22., -5., 32.][(i % 4) as usize],
            fly_yaw(f.tick ^ a.entity, i, 16),
        ];
        let (dir, right, down) = axes(angles);
        let eye = pos - dir * [3.7, 4.7, 3.2, 5.1][(i % 4) as usize] * M;
        if map.trace(pos, eye).wall.is_some() {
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
        let Some(row) = point_test(map, f, &v, a, identity) else {
            continue;
        };
        if row.clear != 15 || row.foreground != 0 || row.mask != 0 || scout::near_wall(map, &row) {
            continue;
        }
        let p = [
            eye.x as f64,
            eye.y as f64,
            eye.z as f64,
            angles[0] as f64,
            angles[1] as f64,
            0.,
        ];
        let count = inspect_view(map, f, p, a.entity, 2560, 1440)
            .iter()
            .filter(|x| x.watch)
            .count();
        if (isolated && (count > 0 || !lens_risks(f, eye.to_array(), a.entity).is_empty()))
            || count >= fewest
        {
            continue;
        }
        best = Some((row, count));
        if count == 0 {
            break;
        }
        fewest = count;
    }
    best
}

// Re-use the exact post-opening camera for the pre-opening control.
// Recompute the projected center, occlusion and clock checks for each tick.
fn comparison(
    map: &Map,
    idx: &Index,
    l: &Launch,
    post: &Candidate,
    isolated: bool,
) -> Option<Record> {
    let (dir, right, down) = axes(post.angles);
    let eye = Vec3::from(post.position);
    let view = View {
        eye,
        dir,
        right,
        down,
        angles: post.angles,
        slot: None,
        clip: false,
    };
    let [p, y] = post.angles;
    let pose = [
        eye.x as f64,
        eye.y as f64,
        eye.z as f64,
        p as f64,
        y as f64,
        0.,
    ];
    for f in idx
        .frames
        .iter()
        .rev()
        .filter(|f| f.tick >= 1920 && f.tick < post.tick && f.net >= l.first_net)
    {
        if post.engine.checked_sub(f.net) != post.tick.checked_sub(f.tick) {
            continue;
        }
        let Some(now) = idx.seconds(f) else { continue };
        if l.stage(f.net, now) != Some(true) {
            continue;
        }
        let Some(x) = f.actors.iter().find(|x| l.consistent(x)) else {
            continue;
        };
        let Some(mut shot) = point_test(map, f, &view, x, "orb_closed") else {
            continue;
        };
        if shot.mask != 0
            || shot.clear != 15
            || shot.foreground != 0
            || !shot.center.iter().all(|v| (0.10..=0.90).contains(v))
        {
            continue;
        }
        let count = inspect_view(map, f, pose, x.entity, 2560, 1440)
            .iter()
            .filter(|x| x.watch)
            .count();
        if isolated && (count > 0 || !lens_risks(f, eye.to_array(), x.entity).is_empty()) {
            continue;
        }
        shot.pre_roll = clocks(l, f)?;
        return Some(Record {
            shot,
            other_candidates: count,
            event: json!({"clock_seconds":now,"launch":l,"research_only":true,"paired_tick":post.tick}),
        });
    }
    None
}

// The camera can see a pickup and a CItemXP at the same time. Record even
// partially occluded origins for review. These are never YOLO coordinates.
pub(crate) fn pickup_hints(
    map: &Map,
    position: [f32; 3],
    angles: [f32; 2],
    target: u32,
    f: &Frame,
) -> Vec<Value> {
    let eye = Vec3::from(position);
    f.actors
        .iter()
        .filter_map(|x| {
            let p = x.pickup.as_ref()?;
            if x.in_stream != Some(true) || x.entity == target {
                return None;
            }
            let pos = Vec3::from(x.pos);
            let (center, z) = nearby_effect(pos - eye, angles)?;

            let visible = map.trace(eye, pos).wall.is_none();
            Some(
                json!({"actor":x.entity,"serial":x.serial,"kind":x.kind,"metadata":p,
            "projected_origin":center,"depth_m":z/M,"ray_clear":visible}),
            )
        })
        .collect()
}

// Effects can extend around a corner even when a ray to the origin is blocked.
pub(super) fn nearby_effect(q: Vec3, angles: [f32; 2]) -> Option<([f32; 2], f32)> {
    let (dir, right, down) = axes(angles);
    let z = q.dot(dir);
    if !(8.0..=M * 28.).contains(&z) {
        return None;
    }
    let center = [
        0.5 + 0.375 * q.dot(right) / z,
        0.5 + 0.375 * (16. / 9.) * q.dot(down) / z,
    ];
    center
        .iter()
        .all(|v| (-0.2..=1.2).contains(v))
        .then_some((center, z))
}

#[test]
fn pickup_at_partially_occluded_corner_needs_review() {
    let (c, z) = nearby_effect(Vec3::new(-355., -243., -91.), [31., 199.]).unwrap();
    assert!((c[0] - 0.394).abs() < 0.003 && (c[1] - 0.276).abs() < 0.003);
    assert!((z / M - 10.2).abs() < 0.1);
    assert!(nearby_effect(Vec3::NEG_X * M, [0.; 2]).is_none());
    assert!(nearby_effect(Vec3::X * 30. * M, [0.; 2]).is_none());
    assert!(nearby_effect(Vec3::new(M, 4. * M, 0.), [0.; 2]).is_none());
}

pub fn run(home: &Path, a: Events) -> Result<()> {
    ensure!(
        !a.out.exists() && (1..=128).contains(&a.limit),
        "Use a fresh destination and 1 to 128 events"
    );
    ensure!(
        match a.kind {
            Kind::Orb => a.state.is_none(),
            Kind::Pickup => a.state.is_none() && !a.before && !a.paired,
            Kind::Deadhead => !a.before && !a.paired && a.subclass.is_none(),
        },
        "Use an orb or pickup subclass, a Deadhead state, or an orb pair"
    );
    let index = a.index.join("index.json");
    let snap = install::sha(&index)?;
    let idx: Index = read(&index)?;
    idx.active()?;
    ensure!(
        a.kind != Kind::Pickup || idx.pickup_scan,
        "Re-index with pickup support and --npcs"
    );
    let registry = npc::Catalog::current(home)?;
    registry.verify(&idx, &a.index.join("npcs.json"))?;
    let source = &registry.source;
    let active = install::active(home, source)?;
    ensure!(
        idx.frames
            .iter()
            .flat_map(|f| &f.actors)
            .all(|x| x.in_stream.is_some()),
        "Re-index with stream membership and --npcs"
    );
    let path = a.index.join("launches.json");
    let digest = install::sha(&path)?;
    let mut launches = BTreeMap::<Key, Launch>::new();
    for l in read::<Vec<Launch>>(&path)? {
        ensure!(launches.insert(l.key(), l).is_none(), "Duplicate launch");
    }
    let mut candidates = Vec::new();
    for f in &idx.frames {
        if f.tick < 1920 || a.tick.is_some_and(|t| f.tick != t) {
            continue;
        }
        let Some(now) = idx.seconds(f) else { continue };
        for x in &f.actors {
            if x.in_stream != Some(true) || a.actor.is_some_and(|r| r != x.entity) {
                continue;
            }
            if a.kind == Kind::Orb {
                let Some((id, _, _, _, subclass)) = x.orb else {
                    continue;
                };
                if a.subclass.is_some_and(|s| s != subclass) {
                    continue;
                }
                let Some(l) = launches.get(&(x.entity, x.serial, id)) else {
                    continue;
                };
                if !l.consistent(x) || l.stage(f.net, now) != Some(a.before) {
                    continue;
                }
                let Some(roll) = clocks(l, f) else { continue };
                let title = if a.before { "orb_closed" } else { "orb_window" };
                candidates.push((
                    f,
                    x,
                    title,
                    roll,
                    json!({"clock_seconds":now,"launch":l,"research_only":true}),
                ));
            } else if a.kind == Kind::Pickup {
                let Some(meta) = x.pickup.as_ref() else {
                    continue;
                };
                if a.subclass.is_some_and(|s| Some(s) != meta.subclass) {
                    continue;
                }
                candidates.push((f,x,"pickup",f.tick-128,json!({"clock_seconds":now,"family":x.kind,"metadata":meta,"research_only":true})));
            } else if x.kind == "CNecro_HauntingSkullEntity"
                && x.hp.is_some_and(|n| n > 0)
                && x.skull.is_some()
                && a.state.is_none_or(|s| Some(s) == x.skull)
            {
                candidates.push((
                    f,
                    x,
                    "deadhead",
                    f.tick - 128,
                    json!({"clock_seconds":now,"state":x.skull,"hp":x.hp,"research_only":true}),
                ));
            }
        }
    }
    // Probe across independent times before repeating a state. Preserve stable ordering.
    candidates.sort_by_key(|(f, x, _, _, _)| {
        (f.tick.wrapping_mul(2654435761) ^ x.entity, f.tick, x.entity)
    });
    let map = Map::open(&active)?;
    let available = candidates.len();
    let mut used = BTreeSet::new();
    let mut ticks = Vec::new();
    let mut rows = Vec::new();
    for (f, x, id, roll, mut event) in candidates.into_iter().take(1024) {
        let key = (x.entity, x.serial, x.orb.map(|o| o.0));
        if used.contains(&key) || ticks.iter().any(|t| f.tick.abs_diff(*t) < 128) {
            continue;
        }
        let Some((mut shot, others)) = camera(&map, f, x, id, a.isolated) else {
            continue;
        };
        shot.pre_roll = roll;
        if let Some((n, _, open, _, _)) = x.orb {
            // A hint for re-indexing. Actual ticks must pass the launch tests.
            let now = idx.seconds(f).context("Clock changed")?;
            if !a.before {
                let prior = f
                    .tick
                    .checked_sub(((f64::from(open) - now) * -64.).round() as u32 + 12);
                event["suggested_before_tick"] = json!(prior);
            }
            if a.paired {
                let l = launches
                    .get(&(x.entity, x.serial, n))
                    .context("Unknown launch")?;
                let Some(control) = comparison(&map, &idx, l, &shot, a.isolated) else {
                    continue;
                };
                event["paired_tick"] = json!(control.shot.tick);
                rows.push(control);
            }
        }
        rows.push(Record {
            shot,
            event,
            other_candidates: others,
        });
        used.insert(key);
        ticks.push(f.tick);
        if used.len() == a.limit {
            break;
        }
    }
    rows.sort_by_key(|r| r.shot.tick);
    if idx.pickup_scan {
        for r in &mut rows {
            let f = idx
                .frames
                .iter()
                .find(|f| f.tick == r.shot.tick && f.net == r.shot.engine)
                .context("Study frame missing")?;
            r.event["pickup_candidates"] = json!(pickup_hints(
                &map,
                r.shot.position,
                r.shot.angles,
                r.shot.target,
                f
            ));
        }
    }
    ensure!(
        install::identity()?.1 == *source
            && install::sha(&index)? == snap
            && install::sha(&path)? == digest,
        "Source changed during event study"
    );
    println!(
        "{} proposed views from {available} eligible event snapshots. No labels.",
        rows.len()
    );
    write(
        &a.out,
        &json!({"source":source,"match_id":idx.match_id,"demo":idx.demo,
            "index_sha256":snap,"launches_sha256":digest,"status":"event_study_only","paired":a.paired,"rows":rows,
            "pickup_scan":idx.pickup_scan,"known_event_snapshots":available,"labels_produced":0}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ignore_missing_updates_phase_edges_and_paused_clocks() {
        let mut l = Launch {
            entity: 1,
            serial: 3,
            launch: 2,
            start: 22.,
            open: 22.65,
            close: 23.35,
            subclass: 3,
            first_net: 1408,
            last_net: 1496,
        };
        assert_eq!(l.stage(1420, 1420. / 64.), Some(true));
        assert_eq!(l.stage(1450, 1450. / 64.), None);
        assert_eq!(l.stage(1466, 1466. / 64.), Some(false));
        assert_eq!(l.stage(1491, 1491. / 64.), None);
        assert_eq!(l.stage(1466, f64::NAN), None);
        l.last_net = 1468;
        assert_eq!(l.stage(1466, 1466. / 64.), None);
        l.first_net = 1090;
        let f = Frame {
            tick: 2030,
            net: 2502,
            actors: vec![],
        };
        assert_eq!(clocks(&l, &f), None);
        l.first_net = 2340;
        assert_eq!(clocks(&l, &f), Some(1860));
    }
}
