//! Offline candidate study for moving soul orbs and Graves's skulls.
//! Neither attackability metadata nor a state number certifies visible pixels.
use super::*;
#[path = "orb_later.rs"]
mod later;
#[path = "event_motion.rs"]
pub mod motion;
#[path = "orb_index.rs"]
pub mod orb_index;
#[path = "orb_order.rs"]
mod orb_order;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Events {
    /// Fresh NPC-aware index with stream membership.
    #[serde(skip)]
    pub index: PathBuf,
    #[serde(skip)]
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
    /// Only use the exact launch and two ticks selected by orb-index.
    #[arg(long, requires = "paired")]
    pub from_study: bool,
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
    /// Exclude other potential subjects, including nearby orbs, pickups and skulls.
    #[arg(long)]
    pub isolated: bool,
}
#[derive(clap::ValueEnum, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
    orb_pre_roll(f.tick, f.net, launch.first_net)
}

pub(crate) fn orb_pre_roll(tick: u32, engine: u32, first: u32) -> Option<u32> {
    let ticks = engine.checked_sub(first)?.checked_add(8)?.max(128);
    // The verified sequence starts with a 275-tick seek.
    if ticks > crate::sequence::SEEK_LEAD {
        return None;
    }
    tick.checked_sub(ticks).filter(|v| *v > 0)
}
// Check timing and stream membership before an expensive camera sweep.
// A sparse index can have hundreds of in-window samples and no controls.
fn controls<'a>(
    idx: &'a Index,
    l: &'a Launch,
    tick: u32,
    engine: u32,
) -> impl Iterator<Item = (&'a Frame, &'a Actor, f64)> {
    idx.frames.iter().rev().filter_map(move |f| {
        if f.tick < 1920
            || f.tick >= tick
            || f.net < l.first_net
            || engine.checked_sub(f.net)? != tick - f.tick
            || idx
                .pauses
                .range(f.net.checked_add(1)?..=engine)
                .next()
                .is_some()
        {
            return None;
        }
        let now = idx.seconds(f)?;
        if l.stage(f.net, now) != Some(true) {
            return None;
        }
        let actor = f.actors.iter().find(|x| l.consistent(x))?;
        Some((f, actor, now))
    })
}

// The hero and unit projections do not cover the transient objects studied
// here. A center behind scenery can still cast a visible marker or trail.
fn other_effect(f: &Frame, target: u32, eye: Vec3, angles: [f32; 2]) -> bool {
    f.actors.iter().any(|a| {
        if a.entity == target
            || a.in_stream != Some(true)
            || (a.orb.is_none() && a.skull.is_none() && a.pickup.is_none())
        {
            return false;
        }
        let q = Vec3::from(a.pos) - eye;
        q.length() < M || nearby_effect(q, angles).is_some()
    })
}

fn camera(
    map: &Map,
    f: &Frame,
    a: &Actor,
    identity: &str,
    isolated: bool,
    pair: Option<(&Index, &Launch, Option<u32>)>,
) -> Option<(Candidate, usize, Option<Record>)> {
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
        if (isolated && other_effect(f, a.entity, eye, angles))
            || map.trace(pos, eye).wall.is_some()
        {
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
        let control = if let Some((idx, l, prior)) = pair {
            // A good post-opening pose may put the earlier orb behind cover.
            let Some(r) = comparison(map, idx, l, &row, isolated, prior) else {
                continue;
            };
            Some(r)
        } else {
            None
        };
        best = Some((row, count, control));
        if count == 0 {
            break;
        }
        fewest = count;
    }
    best
}

// A before/after comparison must use the same camera at both times.
fn fixed_shot(
    map: &Map,
    f: &Frame,
    x: &Actor,
    view: &View,
    identity: &str,
    isolated: bool,
) -> Result<(Candidate, usize)> {
    let eye = view.eye;
    let [p, y] = view.angles;
    let pose = [
        eye.x as f64,
        eye.y as f64,
        eye.z as f64,
        p as f64,
        y as f64,
        0.,
    ];
    ensure!(
        !isolated || !other_effect(f, x.entity, eye, view.angles),
        "Nearby effect"
    );
    let shot = point_test(map, f, view, x, identity).context("Subject off screen")?;
    ensure!(
        shot.mask == 0
            && shot.clear == 15
            && shot.foreground == 0
            && shot.center.iter().all(|v| (0.10..=0.90).contains(v)),
        "View obstructed or clipped"
    );
    let count = inspect_view(map, f, pose, x.entity, 2560, 1440)
        .iter()
        .filter(|x| x.watch)
        .count();
    ensure!(
        !isolated || (count == 0 && lens_risks(f, eye.to_array(), x.entity).is_empty()),
        "Other subjects in view"
    );
    Ok((shot, count))
}

fn comparison(
    map: &Map,
    idx: &Index,
    l: &Launch,
    post: &Candidate,
    isolated: bool,
    prior: Option<u32>,
) -> Option<Record> {
    let view = fly_view(post.position, post.angles);
    for (f, x, now) in controls(idx, l, post.tick, post.engine) {
        if prior.is_some_and(|t| t != f.tick) {
            continue;
        }
        let Ok((mut shot, count)) = fixed_shot(map, f, x, &view, "orb_closed", isolated) else {
            continue;
        };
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
    ensure!(!a.out.exists(), "Use a fresh destination");
    let queue = sample(home, &a, None, None)?;
    let count = queue["rows"].as_array().context("Missing rows")?.len();
    println!(
        "{count} proposed views from {} eligible event snapshots. {} camera searches. No labels.",
        queue["known_event_snapshots"], queue["camera_searches"]
    );
    write(&a.out, &queue)
}

pub(crate) fn check_queue(
    home: &Path,
    index: &Path,
    q: &Value,
    play: replay::play::Play,
) -> Result<()> {
    // Use only the explicit directory argument. A recorded option cannot
    // redirect reads or publish a new file.
    let mut args: Events = serde_json::from_value(q["options"].clone())
        .context("Regenerate this queue with events before checking it")?;
    args.index = index.to_path_buf();
    let expected = sample(home, &args, Some(play), None)?;
    check_reproduction(q, &expected)
}

fn check_reproduction(q: &Value, expected: &Value) -> Result<()> {
    // Round-trip planner floats through the same encoding as the on-disk queue.
    let saved: Value = serde_json::from_slice(&serde_json::to_vec(expected)?)?;
    ensure!(
        *q == saved,
        "Event study no longer matches the recording, options or visibility checks"
    );
    Ok(())
}

pub(crate) fn sample(
    home: &Path,
    a: &Events,
    play: Option<replay::play::Play>,
    studio: Option<std::ops::Range<u32>>,
) -> Result<Value> {
    ensure!(
        (1..=128).contains(&a.limit) && !(a.before && a.paired),
        "Invalid event count or mode"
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
    let actual = idx.active()?;
    ensure!(
        play.is_none_or(|p| p == actual),
        "Event index has a different active interval"
    );
    ensure!(
        (a.kind != Kind::Pickup && !a.isolated) || idx.pickup_scan,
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
    let study = if a.from_study {
        ensure!(
            a.kind == Kind::Orb && a.paired && !a.before,
            "Use a paired orb study"
        );
        Some(orb_index::Requested::read_from(
            &a.index, &idx, &snap, &digest, &launches,
        )?)
    } else {
        None
    };
    let evidence = if studio.is_some() && a.kind == Kind::Deadhead {
        let report: replay::evidence::Report = read(&a.index.join("event-evidence.json"))?;
        report.check_source(&idx)?;
        Some(report)
    } else {
        None
    };
    let mut candidates = Vec::new();
    for f in &idx.frames {
        if studio
            .as_ref()
            .is_some_and(|range| !range.contains(&f.tick))
            || f.tick < 1920
            || a.tick.is_some_and(|t| f.tick != t)
        {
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
                if study
                    .as_ref()
                    .is_some_and(|v| v.before(l.key(), f.tick).is_none())
                    || !l.consistent(x)
                    || l.stage(f.net, now) != Some(a.before)
                {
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
                let mut event =
                    json!({"clock_seconds":now,"state":x.skull,"hp":x.hp,"research_only":true});
                if let Some(report) = &evidence {
                    let Some(life) = report.for_actor(x) else {
                        continue;
                    };
                    let life = json!(life);
                    if !event["state"].as_u64().is_some_and(|state| {
                        crate::transient::bullet(&life, x.entity, x.serial, state)
                    }) {
                        continue;
                    }
                    event["lifetime"] = life;
                }
                candidates.push((f, x, "deadhead", f.tick - 128, event));
            }
        }
    }
    // Probe across independent times before repeating a state. Preserve stable ordering.
    candidates.sort_by_key(|(f, x, _, _, _)| {
        (f.tick.wrapping_mul(2654435761) ^ x.entity, f.tick, x.entity)
    });
    if studio.is_some() && a.kind == Kind::Orb && a.subclass.is_none() {
        candidates = orb_order::mix(candidates, |(_, x, ..)| {
            x.orb.expect("only orb candidates").4
        });
    }
    let map = Map::open(&active)?;
    let available = candidates.len();
    let mut used = BTreeSet::new();
    let mut ticks = Vec::new();
    let mut rows = Vec::new();
    let mut probed = 0;
    for (f, x, id, roll, mut event) in
        candidates
            .into_iter()
            .take(if a.paired { available } else { 1024 })
    {
        let key = (x.entity, x.serial, x.orb.map(|o| o.0));
        if used.contains(&key) || ticks.iter().any(|t| f.tick.abs_diff(*t) < 128) {
            continue;
        }
        let pair = if a.paired {
            let launch = x.orb.context("Missing orb pair")?.0;
            let l = launches
                .get(&(x.entity, x.serial, launch))
                .context("Unknown launch")?;
            if controls(&idx, l, f.tick, f.net).next().is_none() {
                continue;
            }
            let prior = study.as_ref().and_then(|v| v.before(l.key(), f.tick));
            Some((&idx, l, prior))
        } else {
            None
        };
        if probed == 1024 {
            break;
        }
        probed += 1;
        let Some((mut shot, others, control)) = camera(&map, f, x, id, a.isolated, pair) else {
            continue;
        };
        if studio.is_some() {
            let Ok(previous) = idx
                .frames
                .binary_search_by_key(&(f.tick - 8), |frame| frame.tick)
            else {
                continue;
            };
            let warmup = &idx.frames[previous];
            let Some(hero) = f.actors.iter().find(|h| {
                h.living_hero()
                    && h.in_stream == Some(true)
                    && warmup.net.checked_add(8) == Some(f.net)
                    && warmup.actors.iter().any(|a| {
                        a.entity == h.entity
                            && a.serial == h.serial
                            && a.in_stream == Some(true)
                            && a.living_hero()
                    })
            }) else {
                continue;
            };
            let snapshot = |actor: &Actor| json!({"entity":actor.entity,"serial":actor.serial,"origin":actor.pos,"tick":f.tick,"net":f.net});
            event["snapshots"] = json!([snapshot(hero), snapshot(x)]);
        }
        shot.pre_roll = roll;
        if let Some((_, _, open, _, _)) = x.orb {
            // A hint for re-indexing. Actual ticks must pass the launch tests.
            let now = idx.seconds(f).context("Clock changed")?;
            if !a.before {
                let prior = f
                    .tick
                    .checked_sub(((f64::from(open) - now) * -64.).round() as u32 + 12);
                event["suggested_before_tick"] = json!(prior);
            }
            if a.paired {
                let control = control.context("Missing paired control")?;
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
    if let Some(v) = &study {
        v.check(&a.index)?
    }
    ensure!(
        install::identity()?.1 == *source
            && install::sha(&index)? == snap
            && install::sha(&path)? == digest,
        "Source changed during event study"
    );
    Ok(
        json!({"source":source,"match_id":idx.match_id,"demo":idx.demo,"options":a,
            "index_sha256":snap,"launches_sha256":digest,"status":"event_study_only","paired":a.paired,"rows":rows,
            "paired_study":study.as_ref().map(|s|s.source()),
            "pickup_scan":idx.pickup_scan,"known_event_snapshots":available,"camera_searches":probed,"labels_produced":0}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reproduce_every_pair_without_deserializing_paths() {
        let mut sample = json!({"status":"event_study_only","rows":[
            {"tick":1300,"target":2,"angles":[1.2f32,2.4],"event":{"research_only":true}},
            {"tick":1310,"target":2,"angles":[1.2f32,2.4],"event":{"research_only":true}}
        ],"options":{"kind":"orb","limit":2,"from_study":true,"isolated":true,"before":false,"paired":true}});
        let mut a: Events = serde_json::from_value(sample["options"].clone()).unwrap();
        a.out = PathBuf::from("do-not-write");
        a.index = PathBuf::from("do-not-read");
        let mut opts = serde_json::to_value(&a).unwrap();
        assert!(opts.get("index").is_none() && opts.get("out").is_none());
        opts["out"] = json!("arbitrary");
        assert!(serde_json::from_value::<Events>(opts).is_err());
        let original: Value =
            serde_json::from_slice(&serde_json::to_vec(&sample).unwrap()).unwrap();
        check_reproduction(&original, &sample).unwrap();
        for field in [
            "/rows/0/target",
            "/rows/1/tick",
            "/rows/0/angles/1",
            "/rows/1/event/research_only",
            "/options/isolated",
        ] {
            let mut changed = original.clone();
            *changed.pointer_mut(field).unwrap() = Value::Null;
            assert!(check_reproduction(&changed, &sample).is_err());
        }
        sample["rows"].as_array_mut().unwrap().reverse();
        assert!(check_reproduction(&original, &sample).is_err());
    }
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

#[cfg(test)]
mod pairing_tests {
    use super::*;
    fn orb(n: u32) -> Actor {
        serde_json::from_value(json!({
            "kind":"CItemXP","entity":n,"serial":4,"in_stream":true,
            "orb":[2,32.,32.65,33.35,7],"pos":[150.,0.,0.]
        }))
        .unwrap()
    }
    #[test]
    fn only_a_real_control_can_start_a_camera_search() {
        let l = Launch {
            entity: 17,
            serial: 4,
            launch: 2,
            subclass: 7,
            first_net: 2048,
            last_net: 2136,
            start: 32.,
            open: 32.65,
            close: 33.35,
        };
        let mut idx = Index {
            play: Some(replay::play::Play {
                start: 2,
                end_exclusive: 9000,
                winner: 3,
            }),
            match_id: 1,
            client: 1,
            pickup_scan: true,
            demo: "demo".into(),
            pauses: BTreeMap::from([(1, (0, false))]),
            frames: vec![Frame {
                tick: 1978,
                net: 2078,
                actors: vec![orb(17)],
            }],
        };
        let count = |i: &Index| controls(i, &l, 2002, 2102).count();
        assert_eq!(count(&idx), 1);
        assert!(controls(&idx, &l, 2002, 2103).next().is_none());
        idx.pauses.insert(2080, (0, true));
        assert_eq!(count(&idx), 0);
        idx.pauses.remove(&2080);
        idx.frames[0].actors[0].in_stream = Some(false);
        assert_eq!(count(&idx), 0);
        idx.frames[0].actors[0].in_stream = Some(true);
        idx.frames[0].actors[0].serial = 5;
        assert_eq!(count(&idx), 0);
        idx.frames[0].actors[0].serial = 4;
        idx.frames[0].actors[0].orb.as_mut().unwrap().0 += 1;
        assert_eq!(count(&idx), 0);
    }
    #[test]
    fn isolated_study_checks_competing_effects_but_ignores_its_subject() {
        let mut f = Frame {
            tick: 1978,
            net: 2078,
            actors: vec![orb(17)],
        };
        let risk = |f: &Frame| other_effect(f, 17, Vec3::ZERO, [0., 0.]);
        assert!(!risk(&f));
        f.actors.push(orb(18));
        assert!(risk(&f));
        f.actors[1].orb = None;
        f.actors[1].skull = Some(0);
        assert!(risk(&f));
        f.actors[1].skull = None;
        f.actors[1].pickup = Some(replay::Pickup {
            subclass: Some(3),
            moving_to_recipient: None,
        });
        assert!(risk(&f));
        f.actors[1].pos = [-160., 0., 0.];
        assert!(!risk(&f));
        f.actors[1].pos = [-10., 0., 0.];
        assert!(risk(&f));
        f.actors[1].in_stream = Some(false);
        assert!(!risk(&f));
    }
}
