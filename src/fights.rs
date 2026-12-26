//! Candidate camera poses for offline study. No game input or labels.
use super::*;
use crate::replay::combat::{self, Encounters, Exchange, Handle};
use crate::replay::motion::{self, Selection, Snapshot};
use crate::viewport::StudyFrame;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

#[path = "fight_review.rs"]
pub(crate) mod review;
#[path = "study_part.rs"]
mod study_part;
pub(crate) use study_part::StudyPart;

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

#[derive(Serialize, Deserialize)]
pub(crate) struct Bystander {
    actor: [u32; 2],
    class: String,
    clear: usize,
    edge_check: bool,
    transitioning: bool,
    surface_mask: u32,
    class_in_scope: bool,
}

pub(crate) fn represented(
    watch: &[Bystander],
    actor: impl Fn([u32; 2]) -> bool,
    vault: impl Fn([u32; 2]) -> bool,
) -> bool {
    watch.iter().all(|b| {
        if b.transitioning || b.class_in_scope != npc::target(&b.class) {
            return false;
        }
        if b.class_in_scope {
            actor(b.actor)
        } else {
            b.class == "neutral_sinners_sacrifice" && vault(b.actor)
        }
    })
}

impl Bystander {
    fn eligible(&self) -> bool {
        self.class_in_scope && !self.transitioning
    }
}

#[derive(Serialize, Deserialize)]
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
    #[serde(skip_serializing_if = "Option::is_none")]
    bystanders: Option<Vec<Bystander>>,
}

impl Exchange {
    fn moments(&self, clock: Clock) -> Option<[u32; 3]> {
        match self.retaliation {
            Some(reply) if !self.kind.starts_with("summon_") => Some([
                self.shot,
                earlier_tick(self.shot, reply, clock.probe_lead())?,
                reply,
            ]),
            None if matches!(clock, Clock::Aligned(_)) && self.kind.starts_with("summon_") => {
                Some([self.shot; 3])
            }
            _ => None,
        }
    }
}

fn earlier_tick(shot: u32, retaliation: u32, lead: u32) -> Option<u32> {
    if !(1..=128).contains(&retaliation.checked_sub(shot)?) {
        return None;
    }
    retaliation.checked_sub(lead).filter(|t| *t >= shot)
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Participants {
    Pair,
    PairAndEligibleBystanders,
}

#[derive(Clone, Copy)]
pub(crate) enum Clock {
    Fixed(u32),
    Aligned(Participants),
}

impl Clock {
    fn probe_lead(self) -> u32 {
        match self {
            Self::Fixed(lead) => lead,
            Self::Aligned(_) => 1,
        }
    }
}

fn selections(rows: impl Iterator<Item = ([u32; 2], u32)>) -> Vec<Selection> {
    let mut by_actor = BTreeMap::<_, BTreeSet<u32>>::new();
    for (actor, tick) in rows {
        by_actor.entry(actor).or_default().insert(tick);
    }
    by_actor
        .into_iter()
        .map(|([entity, serial], ticks)| Selection {
            entity,
            serial,
            ticks: ticks.into_iter().collect(),
        })
        .collect()
}

fn subjects(views: &[FightView], participants: Participants) -> Vec<Selection> {
    selections(views.iter().flat_map(|v| {
        let bystanders = match participants {
            Participants::Pair => &[][..],
            Participants::PairAndEligibleBystanders => v.bystanders.as_deref().unwrap_or_default(),
        };
        let eligible = bystanders.iter().filter(|b| b.eligible()).map(|b| b.actor);
        [v.unit, v.hero]
            .into_iter()
            .chain(eligible)
            .map(move |actor| (actor, v.camera.tick))
    }))
}

fn request(mid: u32, views: &[FightView], participants: Participants) -> pose::Request {
    let actors = subjects(views, participants);
    let mut cameras = vec![];
    for v in views {
        if !cameras.contains(&v.camera) {
            cameras.push(v.camera);
        }
    }
    pose::Request {
        frame: StudyFrame::Inset,
        match_id: mid,
        neutral_pose_lag: None,
        verify_repeats: false,
        verify_idle: false,
        check_frustum: false,
        actors,
        cameras,
        map_sightlines: true,
        check_breakables: false,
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
    let windows = windows(&idx, &exchange, Clock::Fixed(0))?;
    let eligible = windows.len();
    let views = candidates(&windows, &map, StudyFrame::Inset)?;
    let report = json!({"purpose":"Offline candidates only. No visual verification, commands, labels or game input.","match":idx.match_id,"demo":idx.demo,"index":install::sha(&source)?,"pairs":install::sha(pairs)?,"build":source_build.build,"reference":reference,"viewport":area,"eligible":eligible,"views":views});
    let mut tmp = tempfile::NamedTempFile::new_in(out.parent().context("Missing parent")?)?;
    serde_json::to_writer_pretty(&mut tmp, &report)?;
    tmp.persist_noclobber(out)?;
    println!("{} poses across {eligible} exchanges", views.len());
    Ok(())
}

struct Window<'a> {
    pair: &'a Exchange,
    response: &'a Frame,
    sample: &'a Frame,
    clock: Clock,
}

fn windows<'a>(idx: &'a Index, exchange: &'a [Exchange], clock: Clock) -> Result<Vec<Window<'a>>> {
    let play = idx.play.context("No active period")?;
    let frames: BTreeMap<_, _> = idx.frames.iter().map(|f| (f.tick, f)).collect();
    ensure!(frames.len() == idx.frames.len(), "Duplicate recording tick");
    let mut windows = vec![];
    for pair in exchange
        .iter()
        .filter(|x| x.mid == idx.match_id && npc::target(&x.kind))
    {
        let Some([_, tick, anchor]) = pair.moments(clock) else {
            continue;
        };
        let (Some(&start), Some(&response)) = (frames.get(&pair.shot), frames.get(&anchor)) else {
            continue;
        };
        let valid = |fr: &Frame| {
            play.contains(fr.tick)
                && fr.net.checked_sub(start.net) == Some(fr.tick - start.tick)
                && pair.hero.resolve(fr).is_some_and(Actor::living_hero)
                && pair.unit.resolve(fr).is_some_and(|x| {
                    let Some(u) = x.unit.as_ref().filter(|u| u.in_stream) else {
                        return false;
                    };
                    let Some(role) = u.class.as_deref() else {
                        return false;
                    };
                    if npc::visual(role) != pair.kind {
                        return false;
                    }
                    if pair.kind.starts_with("neutral_") {
                        return x.team == Some(4);
                    }
                    let Some(team @ (2 | 3)) = x.team else {
                        return false;
                    };
                    let side = pair.hero.resolve(fr).and_then(|a| a.team);
                    matches!(clock, Clock::Aligned(_))
                        && matches!(side, Some(2 | 3))
                        && side != Some(team)
                        && npc::source_matches(role, Some(team.into()))
                        && npc::validate_team(&pair.kind, Some(team.into()))
                        && ready_for_camera(x)
                })
        };
        if !valid(start) || !valid(response) {
            continue;
        }
        let sample = match frames.get(&tick) {
            Some(&f) if valid(f) => f,
            _ if matches!(clock, Clock::Aligned(_)) => response,
            _ => continue,
        };
        windows.push(Window {
            pair,
            response,
            sample,
            clock,
        });
    }
    Ok(windows)
}

#[derive(Default, Serialize)]
struct Alignment {
    #[serde(skip_serializing_if = "is_zero")]
    direct_hit: usize,
    response: usize,
    one_tick_earlier: usize,
    held: usize,
}

fn is_zero(x: &usize) -> bool {
    *x == 0
}

type Samples = BTreeMap<(Handle, u32), Snapshot>;

impl<'a> Window<'a> {
    fn view(&self, zone: usize, pose: [f64; 6], scene: &[Projected]) -> Option<FightView> {
        let pair = self.pair;
        let f = self.sample;
        let n = scene.iter().find(|x| x.id == pair.unit.id)?;
        let h = scene.iter().find(|x| x.id == pair.hero.id)?;
        let mut bystanders = Vec::new();
        for x in scene.iter().filter(|x| x.watch) {
            // Projections carry an entity index only. Resolve it at the chosen tick.
            let mut actors = f.actors.iter().filter(|a| a.entity == x.id);
            let actor = actors.next()?;
            if actors.next().is_some() {
                return None;
            }
            if x.id == n.id || x.id == h.id {
                continue;
            }
            bystanders.push(Bystander {
                actor: [actor.entity, actor.serial],
                class: x.class.clone(),
                clear: x.clear,
                edge_check: x.edge_check,
                transitioning: x.transitioning,
                surface_mask: x.surface_mask,
                class_in_scope: npc::target(&x.class),
            });
        }
        bystanders.sort_unstable_by_key(|x| x.actor);
        Some(FightView {
            zone,
            class: pair.kind.clone(),
            hero_shot: pair.shot,
            camera: pose::Camera {
                tick: f.tick,
                engine: f.net,
                pose,
            },
            retaliation: pair.retaliation.filter(|&t| f.tick != t),
            hero: [pair.hero.id, pair.hero.serial],
            unit: [pair.unit.id, pair.unit.serial],
            neutral_xy: [n.x, n.y],
            hero_xy: [h.x, h.y],
            rays: [n.clear, h.clear],
            depth: n.depth_m,
            other_candidates: bystanders.iter().filter(|x| x.clear > 0).count(),
            bystanders: matches!(self.clock, Clock::Aligned(_)).then_some(bystanders),
        })
    }

    fn aligned(&self, samples: &Samples) -> Option<&'a Frame> {
        let at = |actor, frame: &Frame| {
            samples
                .get(&(actor, frame.tick))
                .filter(|s| s.net == frame.net && s.graph_update_enabled == Some(true))
        };
        let actors = [self.pair.hero, self.pair.unit];
        let [Some(hero), Some(unit)] = actors.map(|actor| at(actor, self.response)) else {
            return None;
        };
        if [hero, unit]
            .iter()
            .all(|s| s.network_stamp() == Some(s.net))
        {
            return Some(self.response);
        }
        for (actor, now) in actors.into_iter().zip([hero, unit]) {
            let prev = at(actor, self.sample)?;
            if prev.network_stamp() != Some(prev.net)
                || prev.kind != now.kind
                || prev.model != now.model
                || prev.graph != now.graph
                || prev.primary_graph_id != now.primary_graph_id
                || prev.graph_iteration != now.graph_iteration
                || prev.context_iteration != now.context_iteration
                || prev.external_resources != now.external_resources
            {
                return None;
            }
            // A stale stamp alone cannot prove that the recorded recipe was held over.
            if now.network_stamp() != Some(now.net)
                && (prev.dynamic != now.dynamic
                    || prev.topology != now.topology
                    || prev.slot != now.slot
                    || prev.algorithm != now.algorithm
                    || prev.version != now.version)
            {
                return None;
            }
        }
        Some(self.sample)
    }
}

fn probes(windows: &[Window<'_>]) -> Vec<Selection> {
    selections(windows.iter().flat_map(|w| {
        [w.response.tick, w.sample.tick]
            .into_iter()
            .flat_map(move |tick| [w.pair.hero, w.pair.unit].map(|h| ([h.id, h.serial], tick)))
    }))
}

fn format_holds(unsupported: &motion::Unsupported, actors: &[Selection]) -> motion::Unsupported {
    actors
        .iter()
        .flat_map(|s| s.ticks.iter().map(|t| (*t, [s.entity, s.serial])))
        .filter_map(|k| unsupported.get(&k).map(|&format| (k, format)))
        .collect()
}

fn align(windows: &mut Vec<Window<'_>>, snapshots: Vec<Snapshot>) -> Alignment {
    let samples: Samples = snapshots
        .into_iter()
        .map(|s| {
            let actor = Handle {
                id: s.entity,
                serial: s.serial,
            };
            ((actor, s.tick), s)
        })
        .collect();
    let mut counts = Alignment::default();
    windows.retain_mut(|w| {
        let Some(frame) = w.aligned(&samples) else {
            counts.held += 1;
            return false;
        };
        if w.pair.retaliation.is_none() {
            counts.direct_hit += 1;
        } else if frame.tick == w.response.tick {
            counts.response += 1;
        } else {
            counts.one_tick_earlier += 1;
        }
        w.sample = frame;
        true
    });
    counts
}

fn candidates(windows: &[Window<'_>], map: &Map, frame: StudyFrame) -> Result<Vec<FightView>> {
    let area = frame.viewport();
    let targets = zones(area);
    let mut views = vec![];
    for window in windows {
        let pair = window.pair;
        let f = window.sample;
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
                if (frame == StudyFrame::Native && map.clips_lens(eye))
                    || map.trace(Vec3::from(eye), pivot).wall.is_some()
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
            window.view(zone, pose, &scene)
        };
        let chosen: Vec<_> = targets.par_iter().enumerate().map(choose).collect();
        views.extend(chosen.into_iter().flatten());
    }
    ensure!(!views.is_empty(), "No usable paired views");
    Ok(views)
}

pub(crate) enum StudyMode {
    Standard {
        verify_repeats: bool,
        check_breakables: bool,
    },
    Offline {
        per_zone: u8,
        encounters: Encounters,
        study_part: Option<StudyPart>,
    },
}

pub(crate) fn study(
    home: &Path,
    mid: u32,
    out: &Path,
    clock: Clock,
    prepared: Option<install::Generation>,
    mode: StudyMode,
) -> Result<()> {
    let (verify_repeats, check_breakables) = match mode {
        StudyMode::Offline { .. } => (true, true),
        StudyMode::Standard {
            verify_repeats,
            check_breakables,
        } => (verify_repeats, check_breakables),
    };
    let offline = matches!(mode, StudyMode::Offline { .. });
    ensure!(
        !(verify_repeats || check_breakables)
            || matches!(
                clock,
                Clock::Aligned(Participants::PairAndEligibleBystanders)
            ),
        "Checking repeated recipes or breakables requires aligned bystanders"
    );
    ensure!(!out.exists(), "Choose a new study directory");
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stage = tempfile::tempdir_in(parent)?;
    let frame = if offline && prepared.is_none() {
        let (_, source) = install::identity()?;
        replay::Recording::open(home, mid, source.client)?;
        install::build(home, false, false)?;
        StudyFrame::Native
    } else {
        StudyFrame::Inset
    };
    let inputs = install::Study::open(home, prepared)?;
    let build = &inputs.source;
    let recording = replay::Recording::open(home, mid, build.client)?;
    let (encounters, study_part) = match mode {
        StudyMode::Offline {
            encounters,
            study_part,
            ..
        } => (encounters, study_part),
        StudyMode::Standard { .. } => (Encounters::Neutrals, None),
    };
    let (pairs, catalog) = combat::exchanges(encounters, &recording, inputs.catalog()?)?;
    inputs
        .check()
        .context("Source changed during combat scan")?;
    let ticks: BTreeSet<_> = pairs
        .iter()
        .filter_map(|pair| pair.moments(clock))
        .flatten()
        .collect();
    ensure!(
        !ticks.is_empty(),
        "No qualifying encounters at this lead time"
    );
    let area = frame.viewport();
    let mut holds = motion::Unsupported::new();
    let (eligible, mut views, alignment) = {
        let temp = tempfile::tempdir_in(parent)?;
        let src = temp.path().join("input");
        let unsupported = replay::index_study(
            &inputs,
            &recording.path,
            &src,
            ticks.into_iter().collect(),
            catalog,
        )?;
        let idx: Index = read(&src.join("index.json"))?;
        ensure!(
            idx.match_id == mid && idx.demo == recording.digest() && idx.client == build.client,
            "Recording changed before planning"
        );
        let mut windows = windows(&idx, &pairs, clock)?;
        if offline {
            holds = format_holds(&unsupported, &probes(&windows));
            let bad = holds.keys().map(|k| k.0).collect::<BTreeSet<_>>();
            windows.retain(|w| !bad.contains(&w.response.tick) && !bad.contains(&w.sample.tick));
        }
        let alignment = match clock {
            Clock::Fixed(_) => None,
            Clock::Aligned(_) => {
                let actors = probes(&windows);
                ensure!(!actors.is_empty(), "No eligible encounters");
                let snapshots = motion::sample(&recording.path, mid, build.client, &actors)?;
                Some(align(&mut windows, snapshots))
            }
        };
        let map = Map::open(&inputs.map()?)?;
        let mut views = candidates(&windows, &map, frame)?;
        if offline {
            // Angles at one tick share a single cast. Never solve a partial scene by removing an actor.
            holds.extend(format_holds(
                &unsupported,
                &subjects(&views, Participants::PairAndEligibleBystanders),
            ));
            let bad = holds.keys().map(|k| k.0).collect::<BTreeSet<_>>();
            views.retain(|v| !bad.contains(&v.camera.tick));
            ensure!(
                !views.is_empty(),
                "No complete camera groups use supported animation formats"
            );
        }
        (windows.len(), views, alignment)
    };
    if let Some(part) = study_part {
        let selected = part.select(views.iter().map(|view| view.camera.tick))?;
        views.retain(|view| selected.contains(&view.camera.tick));
    }
    let (schema, selection) = match clock {
        Clock::Fixed(_) => (1, None),
        Clock::Aligned(Participants::Pair) => (2, None),
        Clock::Aligned(participants) => (3, Some(participants)),
    };
    let mut plan = request(mid, &views, selection.unwrap_or(Participants::Pair));
    plan.verify_repeats = verify_repeats;
    plan.check_breakables = check_breakables;
    plan.verify_idle = offline;
    plan.check_frustum = offline;
    plan.frame = frame;
    let dir = stage.path();
    write(&dir.join("exchanges.json"), &pairs)?;
    write(&dir.join("views.json"), &views)?;
    write(&dir.join("plan.json"), &plan)?;
    let camera_count = plan.cameras.len();
    let counts = pose::analyze(
        &inputs,
        plan,
        &dir.join("motion.json"),
        true,
        Some(recording.digest()),
    )?;
    let mut files = BTreeMap::new();
    for name in ["exchanges.json", "views.json", "plan.json", "motion.json"] {
        files.insert(name, install::sha(&dir.join(name))?);
    }
    if offline {
        let path = dir.join("world.json");
        crate::world::write(&inputs, &path)?;
        files.insert("world.json", install::sha(&path)?);
    }
    let (key, timing) = match alignment {
        Some(counts) => ("alignment", json!(counts)),
        None => ("lead_ticks", json!(clock.probe_lead())),
    };
    let mut summary = json!({
        "schema":schema,"match_id":mid,"demo":recording.digest(),"source":build,(key):timing,
        "eligible":eligible,"exchanges":pairs.len(),"views":views.len(),
        "cameras":camera_count,"viewport":area,"counts":counts,"sha256":files,
        "labels_produced":0,"note":"Numerical study of selected participants. Other actors and effects may hide them. No rendered image or label."
    });
    if !holds.is_empty() {
        summary["unsupported_poses"] = serde_json::Value::Array(
            holds
                .into_iter()
                .map(|((tick, actor), format)| json!({"tick":tick,"actor":actor,"format":format}))
                .collect(),
        );
    }
    if let Some(participants) = selection {
        if verify_repeats {
            summary["schema"] = json!(4);
            summary["verify_repeats"] = json!(true);
        }
        if check_breakables {
            summary["schema"] = json!(5);
            summary["check_breakables"] = json!(true);
        }
        if offline {
            summary["schema"] = json!(6);
            if let Some(part) = study_part {
                summary["study_part"] = json!(part);
            }
            if encounters != Encounters::Neutrals {
                summary["encounters"] = json!(encounters);
            }
            summary["verify_idle"] = json!(true);
            summary["check_frustum"] = json!(true);
        }
        summary["selection"] = json!(participants);
        summary["cross_view"] = review::summarize(&views, &summary, dir)?;
    }
    write(&dir.join("study.json"), &summary)?;
    if let StudyMode::Offline { per_zone, .. } = mode {
        review::offline(dir, per_zone)?;
        recording.check()?;
        inputs.check()?;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    const ALIGNED: Clock = Clock::Aligned(Participants::Pair);
    const WITH_BYSTANDERS: Clock = Clock::Aligned(Participants::PairAndEligibleBystanders);

    fn exchange() -> Exchange {
        Exchange {
            mid: 7,
            kind: "neutral_plant".into(),
            hero: Handle { id: 8, serial: 2 },
            unit: Handle { id: 9, serial: 3 },
            shot: 100,
            retaliation: Some(102),
        }
    }

    fn index() -> Index {
        let frames: Vec<_> = (100..=102)
            .map(|tick| {
                json!({
                    "tick":tick, "net":900 + tick, "actors":[
                        {"entity":8,"serial":2,"kind":"CCitadelPlayerPawn","hero":11,
                         "pos":[0,0,0],"hp":100,"in_stream":true},
                        {"entity":9,"serial":3,"kind":"CNPC_Neutral","team":4,
                         "pos":[1,1,1],"hp":70,"in_stream":true,
                         "unit":{"in_stream":true,"class":"neutral_plant"}}
                    ]
                })
            })
            .collect();
        serde_json::from_value(json!({
            "match_id":7,"client":1,"demo":"test","frames":frames,"pauses":{},
            "play":{"start":100,"end_exclusive":103,"winner":2}
        }))
        .unwrap()
    }

    fn projected(id: u32, class: &str, clear: usize, edge_check: bool) -> Projected {
        Projected {
            id,
            class: class.into(),
            clear,
            edge_check,
            watch: clear > 0 || edge_check,
            transitioning: false,
            surface_mask: 0,
            hero_model: None,
            zipline_lane: None,
            x: 0.,
            y: 0.,
            depth_m: 1.,
            on_screen: 10,
            tip_only: false,
            hand_only: false,
            shrine_only: false,
            primary: id == 9,
        }
    }

    #[test]
    fn summons_use_the_actual_shot_without_inventing_a_reply() -> Result<()> {
        let mut idx = index();
        let pairs = [Exchange {
            kind: "summon_turret".to_owned(),
            retaliation: None,
            ..exchange()
        }];
        assert_eq!(pairs[0].moments(WITH_BYSTANDERS), Some([100; 3]));
        assert!(pairs[0].moments(Clock::Fixed(0)).is_none());
        assert!(
            Exchange {
                retaliation: None,
                ..exchange()
            }
            .moments(ALIGNED)
            .is_none()
        );
        let cast = &mut idx.frames[0].actors;
        cast[0].team = Some(2);
        cast[1].team = Some(3);
        cast[1].kind = "CNPC_ShieldedSentry".to_owned();
        cast[1].unit.as_mut().unwrap().class = Some("summon_turret_sapphire".to_owned());
        let complete = windows(&idx, &pairs, WITH_BYSTANDERS)?;
        assert_eq!(complete.len(), 1);
        assert_eq!(complete[0].sample.tick, 100);
        idx.frames[0].actors[0].team = Some(3);
        assert!(windows(&idx, &pairs, WITH_BYSTANDERS)?.is_empty());
        idx.frames[0].actors[0].team = Some(2);
        idx.frames[0].actors[1].team = Some(2);
        assert!(windows(&idx, &pairs, WITH_BYSTANDERS)?.is_empty());
        Ok(())
    }

    #[test]
    fn trooper_identity_and_appearance_must_be_continuous() -> Result<()> {
        let mut idx = index();
        let pairs = [Exchange {
            kind: "trooper_ranged_amber".to_owned(),
            ..exchange()
        }];
        for f in &mut idx.frames {
            f.actors[0].team = Some(3);
            let u = &mut f.actors[1];
            u.team = Some(2);
            u.kind = "CNPC_Trooper".to_owned();
            u.trooper_history = Some(true);
            u.unit.as_mut().unwrap().class = Some(pairs[0].kind.clone());
        }
        assert_eq!(windows(&idx, &pairs, WITH_BYSTANDERS)?.len(), 1);
        idx.frames[2].actors[1].trooper_history = Some(false);
        assert!(windows(&idx, &pairs, WITH_BYSTANDERS)?.is_empty());
        idx.frames[2].actors[1].trooper_history = Some(true);
        idx.frames[2].actors[1].team = Some(3);
        assert!(windows(&idx, &pairs, WITH_BYSTANDERS)?.is_empty());
        Ok(())
    }

    #[test]
    fn unknown_formats_are_local_to_a_selected_actor_serial_and_tick() {
        let format = motion::Format {
            algorithm: Some(2),
            version: Some(0),
        };
        let rejected = motion::Unsupported::from([
            ((5, [9, 15]), format),
            ((6, [9, 13]), format),
            ((7, [9, 13]), format),
        ]);
        let actors = selections([([9, 13], 5), ([9, 13], 6), ([9, 14], 7)].into_iter());
        assert_eq!(
            format_holds(&rejected, &actors)
                .into_keys()
                .collect::<Vec<_>>(),
            [(6, [9, 13])]
        );
    }

    #[test]
    fn native_cast_covers_the_watch_list_including_edges_and_vaults() {
        let mut b = Bystander {
            actor: [3828, 862],
            class: "hero_31".into(),
            class_in_scope: true,
            clear: 0,
            edge_check: true,
            transitioning: false,
            surface_mask: 5,
        };
        let found = |k| k == [3828, 862];
        let match_cast = |b: &Bystander| represented(std::slice::from_ref(b), found, |_| false);
        assert!(match_cast(&b));
        b.actor[1] += 1;
        assert!(!match_cast(&b));
        b.actor[1] -= 1;
        b.transitioning = true;
        assert!(!match_cast(&b));
        b.transitioning = false;
        for class in ["guardian_amber", "summon_rat_sapphire", "neutral_rat"] {
            b.class = class.into();
            b.class_in_scope = false;
            assert!(!represented(std::slice::from_ref(&b), found, found));
            b.class_in_scope = true;
            assert!(!match_cast(&b));
        }
        b.class = "neutral_sinners_sacrifice".into();
        b.class_in_scope = false;
        assert!(!match_cast(&b));
        assert!(represented(std::slice::from_ref(&b), |_| false, found));
    }

    #[test]
    fn aligned_views_keep_edge_only_and_out_of_scope_bystanders() -> Result<()> {
        let mut idx = index();
        let pairs = [exchange()];
        let mut edge = projected(10, "hero_12", 0, true);
        edge.transitioning = true;
        edge.surface_mask = 5;
        let scene = [
            projected(8, "hero_11", 10, false),
            projected(9, "neutral_plant", 6, false),
            projected(11, "guardian_amber", 3, false),
            edge,
            projected(12, "hero_13", 0, false),
        ];
        idx.frames[1]
            .actors
            .extend(serde_json::from_value::<Vec<Actor>>(json!([
                {"entity":10,"serial":4,"kind":"CCitadelPlayerPawn","hero":12,"hp":0,"pos":[0,0,0]},
                {"entity":11,"serial":7,"kind":"CNPC_BarrackBoss","pos":[1,1,1]}
            ]))?);
        let view = |clock| {
            windows(&idx, &pairs, clock).unwrap()[0]
                .view(0, [0.; 6], &scene)
                .unwrap()
        };
        let mut aligned = json!(view(ALIGNED));
        assert_eq!(json!(view(WITH_BYSTANDERS)), aligned);
        assert_eq!(aligned["other_candidates"], 1);
        assert_eq!(
            aligned["bystanders"],
            json!([
                {"actor":[10,4],"class":"hero_12","clear":0,"edge_check":true,
                 "transitioning":true,"surface_mask":5,"class_in_scope":true},
                {"actor":[11,7],"class":"guardian_amber","clear":3,"edge_check":false,
                 "transitioning":false,"surface_mask":0,"class_in_scope":false}
            ])
        );
        let pair = request(7, &[view(ALIGNED)], Participants::Pair);
        let fixed = request(7, &[view(Clock::Fixed(1))], Participants::Pair);
        let expanded = request(
            7,
            &[view(WITH_BYSTANDERS)],
            Participants::PairAndEligibleBystanders,
        );
        assert_eq!(
            serde_json::to_vec_pretty(&pair)?,
            serde_json::to_vec_pretty(&fixed)?
        );
        assert_eq!(
            serde_json::to_vec_pretty(&expanded)?,
            serde_json::to_vec_pretty(&pair)?
        );
        aligned.as_object_mut().unwrap().remove("bystanders");
        assert_eq!(json!(view(Clock::Fixed(1))), aligned);
        Ok(())
    }

    #[test]
    fn bystanders_are_unioned_across_cameras_only_at_their_recorded_tick() -> Result<()> {
        let mut idx = index();
        let pairs = [exchange()];
        idx.frames[1].actors.extend(serde_json::from_value::<Vec<Actor>>(json!([
            {"entity":10,"serial":5,"kind":"CCitadelPlayerPawn","hero":12,"hp":50,"pos":[0,0,0]},
            {"entity":11,"serial":6,"kind":"CCitadelPlayerPawn","hero":13,"hp":50,"pos":[1,1,1]}
        ]))?);
        idx.frames[2].actors.push(serde_json::from_value(json!(
            {"entity":10,"serial":3,"kind":"CCitadelPlayerPawn","hero":14,"hp":50,"pos":[0,0,0]}
        ))?);
        let mut window = windows(&idx, &pairs, WITH_BYSTANDERS)?.remove(0);
        let scene = |other| {
            [
                projected(8, "hero_11", 10, false),
                projected(9, "neutral_plant", 6, false),
                other,
            ]
        };
        let a = [0.; 6];
        let b = [1., 0., 0., 0., 0., 0.];
        let edge = scene(projected(10, "hero_12", 0, true));
        let clear = scene(projected(11, "hero_13", 3, false));
        let left = window.view(0, a, &edge).unwrap();
        let right = window.view(1, b, &clear).unwrap();
        let duplicate = window.view(0, a, &edge).unwrap();
        window.sample = window.response;
        let reused = window
            .view(0, a, &scene(projected(10, "hero_14", 1, false)))
            .unwrap();
        let views = [reused, left, right, duplicate];
        let pair = request(7, &views, Participants::Pair);
        assert_eq!(
            json!(pair.actors),
            json!([
                {"entity":8,"serial":2,"ticks":[101,102]},
                {"entity":9,"serial":3,"ticks":[101,102]}
            ])
        );
        let expanded = request(7, &views, Participants::PairAndEligibleBystanders);
        assert_eq!(
            json!(expanded.actors),
            json!([
                {"entity":8,"serial":2,"ticks":[101,102]},
                {"entity":9,"serial":3,"ticks":[101,102]},
                {"entity":10,"serial":3,"ticks":[102]},
                {"entity":10,"serial":5,"ticks":[101]},
                {"entity":11,"serial":6,"ticks":[101]}
            ])
        );
        assert_eq!(
            json!(expanded.cameras),
            json!([
                {"tick":102,"engine":1002,"pose":a},
                {"tick":101,"engine":1001,"pose":a},
                {"tick":101,"engine":1001,"pose":b}
            ])
        );
        assert_eq!(json!(expanded.cameras), json!(pair.cameras));
        assert!(expanded.map_sightlines);
        Ok(())
    }

    #[test]
    fn watched_identity_must_be_unique_at_the_chosen_tick() -> Result<()> {
        let mut idx = index();
        let pairs = [exchange()];
        let scene = [
            projected(8, "hero_11", 10, false),
            projected(9, "neutral_plant", 6, false),
            projected(10, "hero_12", 2, false),
        ];
        let view = |idx: &Index| windows(idx, &pairs, ALIGNED).unwrap()[0].view(0, [0.; 6], &scene);
        let actor = |serial: u32| {
            serde_json::from_value::<Actor>(json!({
                "entity":10,"serial":serial,"kind":"CCitadelPlayerPawn","hero":12,"hp":50,"pos":[0,0,0]
            }))
        };
        idx.frames[2].actors.push(actor(6)?);
        assert!(view(&idx).is_none());
        idx.frames[1].actors.push(actor(5)?);
        assert_eq!(
            json!(view(&idx).unwrap())["bystanders"][0]["actor"],
            json!([10, 5])
        );
        idx.frames[1].actors.push(actor(6)?);
        assert!(view(&idx).is_none());
        Ok(())
    }

    #[test]
    fn probe_only_valid_windows_and_deduplicate_shared_ticks() -> Result<()> {
        let mut idx = index();
        let pairs = [exchange(), exchange()];
        let requests = |idx: &Index| -> Result<Vec<Vec<u32>>> {
            Ok(probes(&windows(idx, &pairs, ALIGNED)?)
                .into_iter()
                .map(|actor| actor.ticks)
                .collect())
        };
        assert_eq!(requests(&idx)?, [[101, 102], [101, 102]]);
        idx.frames[1].net = 1000;
        assert_eq!(requests(&idx)?, [[102], [102]]);
        assert!(windows(&idx, &pairs, Clock::Fixed(1))?.is_empty());
        idx.frames[1].net = 1001;
        idx.frames[1].actors[1].in_stream = Some(false);
        assert_eq!(requests(&idx)?, [[102], [102]]);
        idx.frames[2].net = 1003;
        assert!(requests(&idx)?.is_empty());
        idx.frames[2].net = 1002;
        idx.frames[0].actors[0].serial += 1;
        assert!(requests(&idx)?.is_empty());
        Ok(())
    }

    fn choose(stamps: [u32; 2], edit: impl FnOnce(&mut [Snapshot])) -> Option<(u32, u32)> {
        let idx = index();
        let pairs = [exchange()];
        let mut windows = windows(&idx, &pairs, ALIGNED).unwrap();
        let sample = |actor: Handle, tick: u32, stamp: u32| Snapshot {
            entity: actor.id,
            serial: actor.serial,
            tick,
            net: tick + 900,
            model: 4,
            graph: 5,
            graph_update_enabled: Some(true),
            dynamic: stamp.to_le_bytes().to_vec(),
            topology: vec![6],
            ..Default::default()
        };
        let mut rows = vec![
            sample(pairs[0].hero, 102, stamps[0]),
            sample(pairs[0].unit, 102, stamps[1]),
            sample(pairs[0].hero, 101, 1001),
            sample(pairs[0].unit, 101, 1001),
        ];
        edit(&mut rows);
        let counts = align(&mut windows, rows);
        let chosen = windows.first().map(|w| (w.sample.tick, w.sample.net));
        assert_eq!(counts.response, usize::from(chosen == Some((102, 1002))));
        assert_eq!(
            counts.one_tick_earlier,
            usize::from(chosen == Some((101, 1001)))
        );
        assert_eq!(counts.held, usize::from(chosen.is_none()));
        chosen
    }

    #[test]
    fn prefer_response_or_shift_both_actors_to_the_same_fresh_tick() {
        assert_eq!(choose([1002, 1002], |_| {}), Some((102, 1002)));
        for stamps in [[1001, 1002], [1002, 1001], [1001, 1001]] {
            assert_eq!(choose(stamps, |_| {}), Some((101, 1001)));
        }
    }

    #[test]
    fn hold_when_there_is_no_shared_verified_pose_tick() {
        assert_eq!(choose([1002, 1000], |_| {}), None);
        assert_eq!(choose([1002, 1003], |_| {}), None);
        let check = |edit: fn(&mut [Snapshot])| {
            assert_eq!(choose([1002, 1001], edit), None);
        };
        check(|s| s[2].dynamic = 1000u32.to_le_bytes().to_vec());
        check(|s| s[1].dynamic.truncate(3));
        check(|s| s[1].dynamic.push(1));
        check(|s| s[1].topology.push(2));
        check(|s| s[1].serial += 1);
        check(|s| s[3].entity += 1);
        check(|s| s[3].graph += 1);
        check(|s| s[3].model += 1);
        check(|s| s[1].net += 1);
        check(|s| s[2].net += 1);
        check(|s| s[0].graph_update_enabled = None);
        check(|s| s[3].graph_update_enabled = Some(false));
    }
}
