//! Choose review examples from an NPC-aware offline index. A clean sightline
//! and an apparently isolated target never imply an approved annotation.
use super::*;
use serde_json::json;
use std::collections::{BTreeMap as Tree, BTreeSet as Set};

/// Filter camera targets by the raw travel marker, never by an inferred
/// condition such as invulnerability. Unknown readings match neither group.
#[derive(Clone, Copy, clap::ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
enum Lane {
    Zero,
    Nonzero,
}
impl Lane {
    fn accepts(self, value: Option<u32>) -> bool {
        value.is_some_and(|lane| (lane == 0) == matches!(self, Self::Zero))
    }
}
#[test]
fn travel_selection_needs_a_measurement() {
    for mode in [Lane::Zero, Lane::Nonzero] {
        assert!(!mode.accepts(None));
    }
    for value in [0, 1, 4, 6, 8] {
        assert_eq!(Lane::Zero.accepts(Some(value)), value == 0);
        assert_eq!(Lane::Nonzero.accepts(Some(value)), value != 0);
    }
}
#[derive(clap::Args)]
pub struct Scout {
    /// Index directory created with --npcs.
    pub index: PathBuf,
    /// New capture queue (JSON).
    pub out: PathBuf,
    /// Exact class keys, such as trooper_medic_sapphire or hero_86.
    #[arg(long = "class", value_delimiter = ',')]
    pub classes: Vec<String>,
    /// Filter hero targets by recorded zipline lane. Requires an index with lane values.
    #[arg(long, value_enum)]
    zipline_lane: Option<Lane>,
    /// Audit this export again and sample its underrepresented classes.
    #[arg(long)]
    pub gaps: Option<PathBuf>,
    /// Require every image in the input dataset to have verified replay clocks.
    #[arg(long, requires = "gaps")]
    pub require_clock_proof: bool,
    #[arg(long, default_value_t = 10)]
    pub images: usize,
    #[arg(long, default_value_t = 3)]
    pub groups: usize,
    #[arg(long, default_value_t = 2)]
    pub per_class: usize,
    /// Vary the actual camera angle so subjects appear away from screen center.
    #[arg(long)]
    pub varied: bool,
    /// Set field angle above the subject in whole degrees before off-center aiming. Changes the camera location.
    #[arg(long,allow_negative_numbers=true,value_parser=clap::value_parser!(i32).range(-45..=65))]
    pub elevation: Option<i32>,
    /// Lower bound on depth along the final camera axis in metres.
    #[arg(long, default_value_t = 0.)]
    pub min_depth_m: f32,
    /// Optional upper bound on depth. No fallback to a different scale.
    #[arg(long)]
    pub max_depth_m: Option<f32>,
    /// Search this many angles for each actor.
    #[arg(long, default_value_t = 8)]
    pub fly: u32,
    /// Maximum candidate views to trace in detail per class, spread across the replay.
    #[arg(long, default_value_t = 96)]
    pub probes: usize,
    /// Total frames to prepare for inspection.
    #[arg(long, default_value_t = 12)]
    pub limit: usize,
    /// Select only views with a single potentially visible subject.
    #[arg(long)]
    pub isolated: bool,
    /// Look for exactly one additional candidate with a clear view. Check both in the image.
    #[arg(long, conflicts_with = "isolated")]
    pair: bool,
    #[arg(long)]
    pub tick: Option<u32>,
    #[arg(long)]
    pub actor: Option<u32>,
    /// Skip moments already assigned to other batches.
    #[arg(long)]
    pub after: Vec<PathBuf>,
}

pub(super) fn near_wall(map: &Map, c: &Candidate) -> bool {
    let (d, r, down) = axes(c.angles);
    let at = Vec3::from(c.position);
    // Catch a free camera embedded in a wall beside an otherwise clear ray.
    for du in [-1.4_f32, -0.7, 0., 0.7, 1.4] {
        for dv in [-0.8_f32, 0., 0.8] {
            let v = d + du * r + dv * down;
            if map.trace(at, at + v * 0.65 * M).wall.is_some()
                || map.trace(at, at - v * 0.35 * M).wall.is_some()
            {
                return true;
            }
        }
    }
    map.enclosure(c.position).suspect
}
#[derive(Serialize)]
struct Ranked {
    #[serde(flatten)]
    row: Candidate,
    #[serde(skip_serializing_if = "Option::is_none")]
    zipline_lane: Option<u32>,
    other_candidates: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    review_candidates: Vec<Projected>,
    #[serde(skip_serializing_if = "Option::is_none")]
    companion: Option<u32>,
    primary_clear: usize,
    primary_samples: usize,
    distance_m: f32,
}
// Full ray grids help locate pairs. Actual visibility is still a review
// decision, including actors at the edges or absent from the projection.
fn second_candidate(points: &[Projected]) -> Option<u32> {
    let mut visible = points.iter().filter(|p| !p.primary && p.watch);
    let p = visible.next()?;
    (visible.next().is_none()
        && !p.transitioning
        && !p.edge_check
        && !p.partial_structure()
        && p.surface_mask == 0
        && p.clear == 35
        && p.on_screen == 35
        && p.depth_m > 0.
        && p.depth_m.is_finite())
    .then_some(p.id)
}
#[cfg(test)]
fn example_point(id: u32) -> Projected {
    Projected {
        id,
        class: "hero_1".into(),
        clear: 35,
        on_screen: 35,
        depth_m: 12.,
        x: 844.,
        y: 522.,
        primary: id == 1,
        watch: true,
        edge_check: false,
        tip_only: false,
        hand_only: false,
        shrine_only: false,
        transitioning: false,
        surface_mask: 0,
        hero_model: None,
        zipline_lane: None,
    }
}
#[test]
fn old_scout_rows_must_still_match() {
    let old = json!({"other_candidates":1, "companion":2});
    assert!(same_subjects(&old, Some(2), &[example_point(2)]).is_ok());
    assert!(same_subjects(&old, None, &[example_point(2)]).is_err());
    assert!(same_subjects(&old, Some(2), &[]).is_err());
    let partial = Projected {
        hand_only: true,
        ..example_point(2)
    };
    assert!(same_subjects(&old, Some(2), &[partial]).is_err());
    let new = json!({"other_candidates":1,"review_candidates":[example_point(2)]});
    assert!(same_subjects(&new, None, &[example_point(2)]).is_ok());
    assert!(same_subjects(&new, None, &[example_point(9)]).is_err());
    let other = Projected {
        class: "hero_37".into(),
        ..example_point(2)
    };
    assert!(same_subjects(&new, None, &[other]).is_err());
}
#[test]
fn pair_requires_a_single_clean_secondary() {
    let point = example_point;
    assert_eq!(second_candidate(&[point(1), point(2)]), Some(2));
    assert_eq!(second_candidate(&[point(1)]), None);
    assert_eq!(second_candidate(&[point(1), point(2), point(3)]), None);
    assert_eq!(
        second_candidate(&[
            point(1),
            point(2),
            Projected {
                clear: 0,
                watch: false,
                ..point(3)
            }
        ]),
        Some(2)
    );
    for second in [
        Projected {
            shrine_only: true,
            ..point(2)
        },
        Projected {
            hand_only: true,
            ..point(2)
        },
        Projected {
            clear: 34,
            ..point(2)
        },
        Projected {
            edge_check: true,
            ..point(2)
        },
        Projected {
            surface_mask: 1,
            ..point(2)
        },
        Projected {
            transitioning: true,
            ..point(2)
        },
        Projected {
            on_screen: 19,
            clear: 19,
            ..point(2)
        },
        Projected {
            depth_m: f32::NAN,
            ..point(2)
        },
    ] {
        assert_eq!(second_candidate(&[point(1), second]), None);
    }
}
pub(super) fn usable_primary<'a>(
    projected: &'a [Projected],
    identity: &str,
) -> Option<&'a Projected> {
    // A known partial structure or a possible respawn already needs
    // a hold at review. Avoid spending a capture on that pose.
    if projected.iter().any(|p| {
        p.watch
            && (p.partial_structure()
                || p.transitioning
                || p.hero_model.as_ref().is_some_and(|m| !m.unchanged()))
    }) {
        return None;
    }
    let target = projected.iter().find(|p| p.primary)?;
    if target.class != identity
        || target.clear < 30
        || target.clear != target.on_screen
        || target.surface_mask != 0
    {
        return None;
    }
    Some(target)
}
#[test]
fn same_visibility_bar_on_joint_heroes_and_units() {
    let normal = example_point(1);
    assert!(usable_primary(std::slice::from_ref(&normal), "hero_1").is_some());
    assert!(usable_primary(std::slice::from_ref(&normal), "hero_2").is_none());
    for bad in [
        Projected {
            clear: 34,
            ..example_point(1)
        },
        Projected {
            clear: 29,
            on_screen: 29,
            ..example_point(1)
        },
        Projected {
            surface_mask: 8,
            ..example_point(1)
        },
        Projected {
            transitioning: true,
            ..example_point(1)
        },
    ] {
        assert!(usable_primary(&[bad], "hero_1").is_none());
    }
    assert!(
        usable_primary(
            &[
                normal,
                Projected {
                    tip_only: true,
                    ..example_point(2)
                }
            ],
            "hero_1"
        )
        .is_none()
    );
}
fn rank(map: &Map, frame: &Frame, c: Candidate, isolated: bool, pair: bool) -> Option<Ranked> {
    if c.mode != "fly"
        || c.mask != 0
        || c.foreground != 0
        || c.clear < 15
        || c.clip
        || near_wall(map, &c)
    {
        return None;
    }
    let [x, y, z] = c.position;
    let [p, q] = c.angles;
    let projected = inspect_candidates(
        map,
        frame,
        [x.into(), y.into(), z.into(), p.into(), q.into(), 0.],
        c.target,
        Viewport::full([2560, 1440]),
        isolated,
    );
    let target = usable_primary(&projected, &c.identity)?;
    let companion = if pair {
        if target.clear != 35 || !lens_risks(frame, c.position, c.target).is_empty() {
            return None;
        }
        let id = second_candidate(&projected)?;
        let other = frame.actors.iter().find(|a| a.entity == id)?;
        if id == c.target
            || !other.review_candidate()
            || !ready_for_camera(other)
            || !fits_subject(other, &fly_view(c.position, c.angles))
        {
            return None;
        }
        Some(id)
    } else {
        None
    };
    let other_candidates = projected.iter().filter(|p| !p.primary && p.watch).count();
    Some(Ranked {
        row: c,
        zipline_lane: target.zipline_lane,
        other_candidates,
        companion,
        primary_clear: target.clear,
        primary_samples: target.on_screen,
        distance_m: target.depth_m,
        review_candidates: projected
            .into_iter()
            .filter(|p| !p.primary && p.watch)
            .collect(),
    })
}
fn same_subjects(
    row: &serde_json::Value,
    companion: Option<u32>,
    watching: &[Projected],
) -> Result<()> {
    let expected: Option<u32> = serde_json::from_value(row["companion"].clone())?;
    ensure!(
        expected == companion && row["other_candidates"] == watching.len(),
        "Secondary subject count or companion changed"
    );
    ensure!(
        !watching
            .iter()
            .any(|p| p.partial_structure() || p.transitioning),
        "Inspect a partial structure or possible respawn before scheduling"
    );
    // Older scout files have counts only. New queues can also detect a
    // change of subject with an unchanged count.
    if let Some(old) = row.get("review_candidates") {
        let old = old.as_array().context("Malformed review candidates")?;
        ensure!(
            old.len() == watching.len()
                && old
                    .iter()
                    .zip(watching)
                    .all(|(a, b)| a["id"] == b.id && a["class"] == b.class),
            "Secondary subject identity changed"
        );
    }
    Ok(())
}

pub(crate) fn check_queue(
    home: &Path,
    path: &Path,
    q: &serde_json::Value,
    rows: &[usize],
    play: replay::play::Play,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    let bytes = fs::read(path.join("index.json"))?;
    ensure!(
        q["index_sha256"] == format!("{:x}", Sha256::digest(&bytes)),
        "Provide the exact NPC index used for this scout or joint collection queue"
    );
    let idx: Index = serde_json::from_slice(&bytes)?;
    ensure!(
        !idx.needs_hero_models(),
        "Re-index with hero model evidence and regenerate the queue"
    );
    ensure!(
        idx.active()? == play && q["match_id"] == idx.match_id && q["demo"] == idx.demo,
        "Index is for a different recording or time range"
    );
    let registry = npc::Catalog::training(home)?;
    registry.verify(&idx, &path.join("npcs.json"))?;
    ensure!(
        serde_json::to_value(&registry.source)? == q["source"],
        "Game changed"
    );
    let isolated = q["isolated"]
        .as_bool()
        .context("Expected a scout or joint collection queue")?;
    let pair = q
        .get("pair")
        .map(|v| v.as_bool().context("Invalid pair flag"))
        .transpose()?
        .unwrap_or(false);
    ensure!(!(isolated && pair), "Invalid scout mode");
    let map = Map::open(&install::active(home, &registry.source)?)?;
    for &i in rows {
        let row = &q["rows"][i];
        let recheck = || -> Result<()> {
            let c: Candidate = serde_json::from_value(row.clone())?;
            ensure!(
                npc::target(&c.identity),
                "This target is outside the training scope"
            );
            let frame = idx
                .frames
                .iter()
                .find(|f| f.tick == c.tick && f.net == c.engine)
                .context("Missing or changed replay clocks")?;
            ensure!(idx.seconds(frame).is_some(), "Unplayable tick");
            let actor = frame
                .actors
                .iter()
                .find(|a| a.entity == c.target && a.serial == c.serial)
                .context("Missing or reused actor")?;
            ensure!(
                actor.review_candidate() && ready_for_camera(actor),
                "Actor is unstable"
            );
            let v = fly_view(c.position, c.angles);
            ensure!(fits_subject(actor, &v), "Subject may be clipped");
            let updated = point_test(&map, frame, &v, actor, &c.identity)
                .and_then(|r| rank(&map, frame, r, isolated, pair))
                .context("Pose no longer passes visibility, isolation or pairing checks")?;
            same_subjects(row, updated.companion, &updated.review_candidates)?;
            Ok(())
        };
        recheck().with_context(|| format!("Queue row {i} needs a new view"))?;
    }
    ensure!(
        install::identity()?.1 == registry.source,
        "Game changed during preflight"
    );
    Ok(())
}

fn gap_keys(report: &serde_json::Value, images: usize, groups: usize) -> Result<Vec<String>> {
    let mut keys = vec![];
    for c in report["classes"].as_array().context("Missing classes")? {
        let key = c["class"].as_str().context("No class")?;
        let counts = &c["split"]["train"];
        let n = counts["reviewed_images"]
            .as_u64()
            .context("No image count")? as usize;
        let g = counts["reviewed_groups"]
            .as_u64()
            .context("No group count")? as usize;
        if n < images || g < groups {
            keys.push((g.min(groups), n.min(images), key.to_string()));
        }
    }
    keys.sort();
    Ok(keys.into_iter().map(|(_, _, k)| k).collect())
}
// Count measured training placements separately from proposals. No held-out
// image or synthetic render gets a vote in where to look next.
#[derive(Default)]
pub(crate) struct Placement {
    pub(crate) measured: [usize; 9],
    pub(crate) proposed: [usize; 9],
    per_class: Tree<String, [usize; 9]>,
}
#[derive(Clone, Copy)]
pub(crate) struct Preference([(usize, usize); 9]);
impl Preference {
    pub(super) fn rank(&self, center: [f32; 2]) -> (usize, usize) {
        self.0[region(center)]
    }
}
impl Placement {
    pub(crate) fn from_report(report: &serde_json::Value) -> Result<Self> {
        let mut out = Self::default();
        for row in report["classes"].as_array().context("Missing classes")? {
            let name = row["class"].as_str().context("No class name")?;
            let counts: [usize; 9] =
                serde_json::from_value(row["split"]["train"]["reviewed_center_grid"].clone())?;
            ensure!(
                out.per_class.insert(name.to_string(), counts).is_none(),
                "Repeated class"
            );
            for (dest, n) in out.measured.iter_mut().zip(counts) {
                *dest += n;
            }
        }
        Ok(out)
    }
    pub(crate) fn prefer(&self, class: &str, varied: bool) -> Option<Preference> {
        varied.then(|| {
            let per = self
                .per_class
                .get(npc::visual(class))
                .copied()
                .unwrap_or_default();
            Preference(std::array::from_fn(|i| {
                (per[i], self.measured[i] + self.proposed[i])
            }))
        })
    }
    pub(crate) fn plan(&mut self, class: &str, center: [f32; 2]) {
        let i = region(center);
        self.proposed[i] += 1;
        self.per_class
            .entry(npc::visual(class).to_string())
            .or_default()[i] += 1;
    }
}
#[test]
fn placement_prefers_gaps_in_reviewed_train_only() -> Result<()> {
    let report = json!({"classes":[
        {"class":"hero_1","split":{"train":{"reviewed_center_grid":[0,0,0,0,1,0,0,0,0],"center_grid":[50,100,0,0,1,1,1,1,1]},
            "val":{"reviewed_center_grid":[9,3,7,9,0,2,2,2,2]}}},
        {"class":"walker","split":{"train":{"reviewed_center_grid":[1,0,0,0,0,0,0,0,0]}}}
    ]});
    let mut p = Placement::from_report(&report)?;
    let (a, b, c) = ([0.1, 0.1], [0.5, 0.5], [0.5, 0.1]);
    let v = p.prefer("hero_1", true).unwrap();
    assert!(v.rank(c) < v.rank(a) && v.rank(a) < v.rank(b));
    assert!(p.prefer("hero_1", false).is_none());
    let w = p.prefer("walker_sapphire", true).unwrap();
    assert!(w.rank(b) < w.rank(a));
    p.plan("walker_amber", c);
    assert_eq!(p.measured, [1, 0, 0, 0, 1, 0, 0, 0, 0]);
    assert_eq!(p.proposed, [0, 1, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(p.prefer("walker", true).unwrap().rank(c), (1, 1));
    Ok(())
}
fn region([x, y]: [f32; 2]) -> usize {
    let third = |c: f32| ((c * 3.) as usize).min(2);
    third(x) + 3 * third(y)
}
#[test]
fn camera_regions_cover_the_frame_without_padding() {
    for k in 0..9 {
        let x = (k % 3) as f32 / 3. + 0.15;
        let y = (k / 3) as f32 / 3. + 0.15;
        assert_eq!(region([x, y]), k);
    }
    assert_eq!(region([1., 1.]), 8);
}
fn fresh(used: &[u32], t: u32) -> bool {
    used.iter().all(|v| t.abs_diff(*v) >= 640)
}
fn depth_range(min: f32, max: Option<f32>) -> Result<std::ops::RangeInclusive<f32>> {
    ensure!(
        min.is_finite() && min >= 0. && max.is_none_or(|v| v.is_finite() && v > 0. && v >= min),
        "Specify a valid camera depth range"
    );
    Ok(min..=max.unwrap_or(f32::MAX))
}
#[test]
fn restrict_camera_depth_before_scheduling() -> Result<()> {
    for pair in [
        (f32::NAN, None),
        (0., Some(f32::INFINITY)),
        (7., Some(6.)),
        (-1., Some(1.)),
        (0., Some(0.)),
    ] {
        assert!(depth_range(pair.0, pair.1).is_err());
    }
    let test = depth_range(8., Some(32.))?;
    assert!(
        !test.contains(&7.9) && test.contains(&8.) && test.contains(&32.) && !test.contains(&32.1)
    );
    Ok(())
}
pub fn run(home: &Path, a: Scout) -> Result<()> {
    let depth = depth_range(a.min_depth_m, a.max_depth_m)?;
    let pattern = Pattern {
        varied: a.varied,
        elevation: a.elevation,
    };
    ensure!(
        !a.out.exists()
            && a.limit > 0
            && a.limit <= 512
            && a.per_class > 0
            && a.per_class <= 64
            && (1..=36).contains(&a.fly)
            && a.images > 0
            && a.groups > 0
            && (1..=4096).contains(&a.probes),
        "Use a new queue path and bounded positive sampling counts"
    );
    ensure!(
        a.gaps.is_some() || !a.classes.is_empty(),
        "Choose --class or a dataset with --gaps"
    );
    let idx: Index = read(&a.index.join("index.json"))?;
    idx.active()?;
    ensure!(
        !idx.needs_hero_models(),
        "Re-index with hero model evidence into a fresh directory"
    );
    let registry = npc::Catalog::training(home)?;
    registry.verify(&idx, &a.index.join("npcs.json"))?;
    let source = &registry.source;
    let dir = install::active(home, source)?;
    let allowed = registry
        .classes()
        .into_iter()
        .chain(registry.visual_classes())
        .chain(roster::Roster::current(home)?.names.into_keys())
        .filter(|key| npc::target(key))
        .collect::<Set<_>>();
    let mut placement = Placement::default();
    let keys = if let Some(path) = &a.gaps {
        let report = quality::coverage_report(path, a.require_clock_proof)?;
        ensure!(
            report["match_splits"]
                .get(idx.match_id.to_string())
                .is_none(),
            "Use a fresh match for coverage collection"
        );
        placement = Placement::from_report(&report)?;
        let mut v = gap_keys(&report, a.images, a.groups)?;
        v.retain(|key| allowed.contains(key));
        if !a.classes.is_empty() {
            v.retain(|n| a.classes.contains(n));
        }
        v
    } else {
        a.classes.clone()
    };
    let selected = keys.iter().collect::<Set<_>>();
    ensure!(
        selected.len() == keys.len() && keys.iter().chain(&a.classes).all(|s| allowed.contains(s)),
        "Unknown, excluded or repeated class"
    );
    if a.zipline_lane.is_some() {
        ensure!(
            !a.classes.is_empty() && a.classes.iter().all(|k| k.starts_with("hero_")),
            "Use --zipline-lane with explicit hero classes only"
        );
        ensure!(
            idx.frames
                .iter()
                .flat_map(|f| &f.actors)
                .any(|o| o.kind == "CCitadelPlayerPawn" && o.zipline_lane.is_some()),
            "No zipline lane measurements. Re-index the original replay before filtering"
        );
    }
    let mut used = vec![];
    for path in &a.after {
        let q: serde_json::Value = read(path)?;
        ensure!(
            q["match_id"] == idx.match_id && q["demo"] == idx.demo,
            "Previous queue is for another replay"
        );
        if let Some(history) = q.get("exclude_ticks") {
            used.extend(serde_json::from_value::<Vec<u32>>(history.clone())?);
        }
        for r in q["rows"].as_array().context("No queue rows")? {
            used.push(serde_json::from_value::<u32>(r["tick"].clone())?);
        }
    }
    let map = Map::open(&dir)?;
    let mut ranked = Tree::new();
    let mut empty = vec![];
    for key in &keys {
        let hero = key
            .strip_prefix("hero_")
            .map(str::parse::<u32>)
            .transpose()?;
        let unit = hero.is_none().then_some(key.as_str());
        let mut candidates: Vec<_> = idx
            .frames
            .par_iter()
            .filter(|f| {
                f.tick >= 1920
                    && idx.seconds(f).is_some()
                    && a.tick.is_none_or(|t| t == f.tick)
                    && fresh(&used, f.tick)
            })
            .filter(|f| {
                f.actors.iter().any(|o| {
                    if !o.review_candidate() || a.actor.is_some_and(|n| n != o.entity) {
                        return false;
                    }
                    if let Some(id) = hero {
                        o.hero == Some(id)
                            && a.zipline_lane
                                .is_none_or(|lane| lane.accepts(o.zipline_lane))
                    } else {
                        o.unit.as_ref().is_some_and(|v| {
                            v.in_stream
                                && v.class
                                    .as_deref()
                                    .is_some_and(|s| s == key || npc::visual(s) == key)
                        })
                    }
                })
            })
            .flat_map_iter(|f| {
                let m = &map;
                frame(m, &idx, f, hero, a.fly, unit, pattern)
                    .into_iter()
                    .filter(|r| {
                        (r.identity == *key || npc::visual(&r.identity) == key)
                            && a.actor.is_none_or(|n| n == r.target)
                            && a.zipline_lane.is_none_or(|lane| {
                                f.actors.iter().any(|o| {
                                    o.entity == r.target
                                        && o.serial == r.serial
                                        && o.hero == hero
                                        && lane.accepts(o.zipline_lane)
                                })
                            })
                            && r.mode == "fly"
                            && r.mask == 0
                            && r.foreground == 0
                            && r.clear == 15
                            && !r.clip
                    })
                    .map(move |r| (f, r))
            })
            .collect();
        // Deterministic shuffle to avoid repeatedly selecting the same pose or the start of a match.
        candidates.sort_unstable_by_key(|(_, r)| {
            let seed = r.tick.wrapping_mul(2654435761)
                ^ r.target.wrapping_mul(7919)
                ^ r.angles[1].to_bits().rotate_left(11);
            (
                seed.wrapping_mul(2246822519),
                r.tick,
                r.target,
                r.angles[1].to_bits(),
            )
        });
        candidates.truncate(a.probes);
        let mut options: Vec<_> = candidates
            .into_par_iter()
            .filter_map(|(f, r)| rank(&map, f, r, a.isolated, a.pair))
            .filter(|r| (!a.isolated || r.other_candidates == 0) && depth.contains(&r.distance_m))
            .collect();
        options.sort_by_key(|r| {
            (
                r.other_candidates,
                std::cmp::Reverse(r.primary_clear),
                (r.distance_m * 100.).round() as u32,
                r.row.tick,
                r.row.target,
                r.row.angles[1].to_bits(),
            )
        });
        if options.is_empty() {
            empty.push(key.clone());
        }
        ranked.insert(key.clone(), options);
    }
    let mut rows = vec![];
    for _ in 0..a.per_class {
        for k in &keys {
            if rows.len() >= a.limit {
                break;
            }
            let choices = ranked.get_mut(k).unwrap();
            let preference = placement.prefer(k, a.varied);
            // The candidates are sorted by safety and then distance. Within
            // equally clear views, sample a less represented area when asked.
            let choice = choices
                .iter()
                .enumerate()
                .filter(|(_, r)| fresh(&used, r.row.tick))
                .min_by_key(|(i, r)| {
                    (
                        r.other_candidates,
                        std::cmp::Reverse(r.primary_clear),
                        preference.map(|p| p.rank(r.row.center)),
                        *i,
                    )
                })
                .map(|(i, _)| i);
            if let Some(i) = choice {
                let r = choices.remove(i);
                placement.plan(k, r.row.center);
                used.push(r.row.tick);
                rows.push(r);
            }
        }
        if rows.len() >= a.limit {
            break;
        }
    }
    used.sort_unstable();
    used.dedup();
    rows.sort_by_key(|r| r.row.tick);
    ensure!(
        install::identity()?.1 == *source,
        "Game changed while scouting"
    );
    println!(
        "{} review candidates from {} requested identities. {} have no qualifying view.",
        rows.len(),
        keys.len(),
        empty.len()
    );
    write(
        &a.out,
        &json!({"source":source,"match_id":idx.match_id,"demo":idx.demo,
       "index_sha256":install::sha(&a.index.join("index.json"))?,"status":"pending","rows":rows,
       "zipline_lane":a.zipline_lane,"no_view":empty,"requested":keys,"planned_center_grid":placement.proposed,"reviewed_train_grid":placement.measured,"elevation":a.elevation,"min_depth_m":a.min_depth_m,"max_depth_m":a.max_depth_m,"varied":a.varied,"isolated":a.isolated,"pair":a.pair,"require_clock_proof":a.require_clock_proof,"exclude_ticks":used}),
    )
}
/// Choose an isolated NPC for a mixed collection round. The caller has
/// already verified the replay, NPC identities, class map and held-out matches.
pub(crate) fn isolated_unit(
    map: &Map,
    idx: &Index,
    key: &str,
    used: &[u32],
    preference: Option<Preference>,
) -> Result<Option<(u32, serde_json::Value)>> {
    let mut frames: Vec<_> = idx
        .frames
        .iter()
        .filter(|f| {
            f.tick >= 1920
                && idx.seconds(f).is_some()
                && fresh(used, f.tick)
                && f.actors.iter().any(|a| {
                    a.review_candidate()
                        && a.known_form()
                        && a.unit.as_ref().is_some_and(|u| {
                            u.in_stream && u.class.as_deref().is_some_and(|s| npc::visual(s) == key)
                        })
                })
        })
        .collect();
    frames.sort_by_key(|f| (f.tick.wrapping_mul(2654435761) ^ idx.match_id, f.tick));
    // Bound the traces even for a structure present throughout the round.
    // find_map_first preserves the serial result across thread counts.
    let best = frames.into_par_iter().take(16).find_map_first(|f| {
        let mut candidates = frame(
            map,
            idx,
            f,
            None,
            12,
            Some(key),
            Pattern {
                varied: preference.is_some(),
                ..Default::default()
            },
        );
        candidates.retain(|c| {
            c.mode == "fly"
                && c.clear == 15
                && c.foreground == 0
                && c.mask == 0
                && !c.clip
                && npc::visual(&c.identity) == key
        });
        // Prefer different orientations on independent matches.
        candidates.sort_by_key(|c| {
            (
                preference.map(|p| p.rank(c.center)),
                c.angles[1].to_bits() ^ idx.match_id,
                c.target,
            )
        });
        for candidate in candidates {
            if let Some(v) = rank(map, f, candidate, true, false)
                && v.other_candidates == 0
            {
                return Some((f.tick, v));
            }
        }
        None
    });
    best.map(|(tick, v)| Ok((tick, serde_json::to_value(v)?)))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uses_real_train_counts_and_spaces_moments() -> Result<()> {
        let stats = json!({"classes":[
            {"class":"guardian_sapphire","split":{"train":{"reviewed_images":0,"reviewed_groups":0,"images":300},"test":{"reviewed_images":99}}},
            {"class":"hero_1","split":{"train":{"reviewed_images":10,"reviewed_groups":2}}},
            {"class":"hero_2","split":{"train":{"reviewed_images":10,"reviewed_groups":3}}}
        ]});
        assert_eq!(gap_keys(&stats, 10, 3)?, ["guardian_sapphire", "hero_1"]);
        assert!(!fresh(&[100, 2000], 1361));
        assert!(fresh(&[100, 2000], 1360));
        Ok(())
    }
}
