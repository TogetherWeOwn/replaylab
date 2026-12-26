//! Compare the initial per-camera watch list against the meshes of all actors
//! selected at the same tick. A clear map sample still has to pass peer review.
use super::{BTreeMap, BTreeSet, FightView, Participants, install, json, pose, read, request};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

#[path = "view_audit.rs"]
pub(crate) mod audit;
#[path = "fight_capture.rs"]
pub(crate) mod capture;
#[path = "fight_queue.rs"]
pub(crate) mod queue;

#[derive(Deserialize)]
struct PropClock {
    engine: u32,
    active: Vec<PropId>,
}
#[derive(Deserialize)]
struct PropId {
    kind: Option<String>,
    entity: u32,
    serial: u32,
}
#[derive(Deserialize)]
struct PropFrames {
    frames: BTreeMap<u32, PropClock>,
}

#[derive(Deserialize)]
struct Motion {
    #[serde(default)]
    frame: crate::viewport::StudyFrame,
    breakables: Option<PropFrames>,
    schema: u32,
    #[serde(default)]
    measurements_requested: bool,
    #[serde(default)]
    verify_idle: bool,
    #[serde(default)]
    check_frustum: bool,
    neutral_pose_lag: Option<u32>,
    #[serde(default)]
    verify_repeats: bool,
    match_id: u32,
    demo: String,
    source: install::Source,
    cameras: Vec<pose::Camera>,
    snapshots: Vec<Sample>,
    labels_produced: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdleClock {
    tick: u32,
    net: u32,
    repeated_at: Option<crate::replay::motion::RecipeSource>,
}

#[derive(Deserialize)]
struct Sample {
    idle_from: Option<IdleClock>,
    tick: u32,
    net: u32,
    entity: u32,
    serial: u32,
    kind: Option<String>,
    repeated_from: Option<crate::replay::motion::RecipeSource>,
    prefix_u32: Option<u32>,
    net_minus_prefix: Option<i64>,
    graph_update_enabled: Option<bool>,
    playback_hold: Option<String>,
    measurement_hold: Option<String>,
    projection_hold: Option<String>,
    #[serde(default)]
    projections: Vec<Projection>,
}

#[derive(Deserialize)]
struct Projection {
    camera: pose::Camera,
    hold: Option<String>,
    unbounded_xyxy: Option<[f64; 4]>,
    inset_xyxy_in_source: Option<[f64; 4]>,
    measured_actor_sightlines: Option<Peers>,
    map_sightlines: Option<World>,
    actor_sightlines: Option<Peers>,
    breakable_sightlines: Option<pose::Coverage>,
}

#[test]
fn repeat_provenance_needs_both_clocks_and_an_explicit_study() -> Result<()> {
    let mut row: Sample = serde_json::from_value(json!({
        "entity":10,"serial":4,"tick":40,"net":103,"kind":"CNPC_Trooper","graph_update_enabled":true,
        "prefix_u32":102,"net_minus_prefix":1,"repeated_from":{"tick":39,"net":102}
    }))?;
    row.check_stamp(true, false)?;
    assert!(row.check_stamp(false, false).is_err());
    row.tick += 1;
    assert!(row.check_stamp(true, false).is_err());
    row.tick -= 1;
    row.net += 1;
    assert!(row.check_stamp(true, false).is_err());
    row.net -= 1;
    row.repeated_from = None;
    assert!(row.check_stamp(true, false).is_err());
    row.playback_hold = Some("different_network_tick".into());
    row.check_stamp(true, false)
}

#[derive(Deserialize)]
struct World {
    step_px: Option<u32>,
    surface_mask: Option<u32>,
    covered_samples: u32,
    blocked_samples: u32,
    uncertain_samples: u32,
    clear_samples: u32,
    clear_centers_xyxy_in_source: Option<[u32; 4]>,
}

#[derive(Deserialize)]
struct Peers {
    held_peers: usize,
    peer_count: usize,
    nearer_actor_samples: Option<u32>,
    tied_samples: Option<u32>,
    front_samples: Option<u32>,
    front_centers_xyxy_in_source: Option<[u32; 4]>,
}

impl Peers {
    fn consistent(&self, clear: u32) -> bool {
        match (
            self.nearer_actor_samples,
            self.tied_samples,
            self.front_samples,
        ) {
            (None, None, None) => self.held_peers > 0,
            (Some(near), Some(tied), Some(front)) => {
                self.held_peers == 0
                    && near.checked_add(tied).and_then(|n| n.checked_add(front)) == Some(clear)
            }
            _ => false,
        }
    }
}

fn check_group(
    group: &[(&Sample, Option<&Projection>)],
    props: Option<&PropClock>,
) -> Result<usize> {
    let absent = group
        .iter()
        .filter(|(_, projection)| projection.is_none())
        .count();
    for p in group.iter().filter_map(|(_, p)| *p) {
        let map = p.map_sightlines.as_ref().context("Missing map counts")?;
        let solo;
        let peers = if group.len() == 1 {
            ensure!(
                p.actor_sightlines.is_none() && p.measured_actor_sightlines.is_none(),
                "Unexpected peers for a single actor"
            );
            solo = Peers {
                peer_count: 0,
                held_peers: 0,
                nearer_actor_samples: Some(0),
                tied_samples: Some(0),
                front_samples: Some(map.clear_samples),
                front_centers_xyxy_in_source: map.clear_centers_xyxy_in_source,
            };
            &solo
        } else {
            p.actor_sightlines
                .as_ref()
                .context("Missing actor counts")?
        };
        ensure!(
            peers.peer_count == group.len() - 1
                && peers.held_peers == absent
                && peers.consistent(map.clear_samples)
                && map
                    .blocked_samples
                    .checked_add(map.uncertain_samples)
                    .and_then(|n| n.checked_add(map.clear_samples))
                    == Some(map.covered_samples)
                && map.clear_centers_xyxy_in_source.is_some() == (map.clear_samples != 0),
            "Inconsistent camera or held peer counts"
        );
        ensure!(
            p.breakable_sightlines.is_some() == props.is_some(),
            "Missing or unexpected breakable evidence"
        );
        if let (Some(coverage), Some(frame)) = (&p.breakable_sightlines, props) {
            let measured = p.measured_actor_sightlines.as_ref().unwrap_or(peers);
            let visible = measured
                .front_samples
                .map(|n| (n, measured.front_centers_xyxy_in_source));
            ensure!(
                visible.is_some() || peers.peer_count == absent,
                "Missing measured front samples"
            );
            let (n, bounds) =
                visible.unwrap_or((map.clear_samples, map.clear_centers_xyxy_in_source));
            coverage.check(map.clear_samples, n, bounds)?;
            ensure!(
                coverage
                    .actors()
                    .all(|(e, s)| frame.active.iter().any(|a| a.entity == e && a.serial == s)),
                "Unrecorded breakable hit"
            );
        }
    }
    Ok(absent)
}

impl Sample {
    fn check_stamp(&self, verify: bool, idle: bool) -> Result<()> {
        if let Some(old) = &self.idle_from {
            let elapsed = self
                .tick
                .checked_sub(old.tick)
                .context("Future stationary reference")?;
            ensure!(
                idle && self.repeated_from.is_none()
                    && self.kind.as_deref() == Some("CNPC_TrooperNeutral")
                    && self.graph_update_enabled == Some(false)
                    && self.prefix_u32 == Some(old.net)
                    && self.net.checked_sub(old.net) == Some(elapsed)
                    && self.net_minus_prefix == Some(i64::from(elapsed))
                    && elapsed > 0
                    && old.repeated_at.is_none_or(|r| verify
                        && elapsed > 1
                        && old.tick.checked_add(1) == Some(r.tick)
                        && old.net.checked_add(1) == Some(r.net)),
                "Invalid stationary animation clock"
            );
            return Ok(());
        }
        if let Some(old) = self.repeated_from {
            ensure!(
                verify
                    && matches!(
                        self.kind.as_deref(),
                        Some("CNPC_Trooper" | "CNPC_TrooperNeutral")
                    )
                    && old.tick.checked_add(1) == Some(self.tick)
                    && old.net.checked_add(1) == Some(self.net)
                    && self.prefix_u32 == Some(old.net)
                    && self.net_minus_prefix == Some(1)
                    && self.graph_update_enabled == Some(true),
                "Invalid previous animation clock"
            );
        } else if verify && self.playback_hold.is_none() {
            ensure!(
                self.prefix_u32 == Some(self.net)
                    && self.net_minus_prefix == Some(0)
                    && self.graph_update_enabled == Some(true),
                "Unverified animation clock"
            );
        }
        Ok(())
    }

    fn at(&self, camera: pose::Camera) -> Result<Option<&Projection>> {
        ensure!(
            self.tick == camera.tick && self.net == camera.engine,
            "Different recording clocks"
        );
        let held = self.playback_hold.is_some()
            || self.measurement_hold.is_some()
            || self.projection_hold.is_some();
        if held {
            ensure!(
                self.projections.is_empty(),
                "Held actor contains measurements"
            );
            return Ok(None);
        }
        let mut matches = self.projections.iter().filter(|x| x.camera == camera);
        let p = matches.next().context("Unaccounted camera")?;
        ensure!(matches.next().is_none(), "Repeated projection");
        match p.hold.as_deref() {
            // An empty crop is still a known empty footprint for peer comparisons.
            Some("no_area_in_inset") => ensure!(
                p.map_sightlines
                    .as_ref()
                    .is_some_and(|m| m.covered_samples == 0),
                "Nonempty samples outside inset"
            ),
            Some("near_plane_or_invalid_point") => {
                ensure!(
                    p.map_sightlines.is_none()
                        && p.actor_sightlines.is_none()
                        && p.measured_actor_sightlines.is_none()
                        && p.breakable_sightlines.is_none(),
                    "Held projection contains measurements"
                );
                return Ok(None);
            }
            Some(_) => anyhow::bail!("Unrecognized projection hold"),
            None => (),
        }
        Ok(Some(p))
    }
}

fn additions(views: &[FightView], motion: &Motion, plan: &pose::Request) -> Result<Value> {
    let mut expected = BTreeSet::new();
    for actor in &plan.actors {
        for &tick in &actor.ticks {
            expected.insert((tick, actor.entity, actor.serial));
        }
    }
    let mut camera_counts = BTreeMap::new();
    for camera in &plan.cameras {
        *camera_counts.entry(camera.tick).or_insert(0usize) += 1;
    }
    let mut by_tick = BTreeMap::new();
    for s in &motion.snapshots {
        s.check_stamp(motion.verify_repeats, motion.verify_idle)?;
        ensure!(
            expected.remove(&(s.tick, s.entity, s.serial)),
            "Unexpected or repeated actor sample"
        );
        ensure!(
            s.projections.is_empty() || camera_counts.get(&s.tick) == Some(&s.projections.len()),
            "Wrong projection count"
        );
        by_tick.entry(s.tick).or_insert_with(Vec::new).push(s);
    }
    ensure!(expected.is_empty(), "Missing actor samples");
    let mut held_views = 0;
    let mut extra = vec![];
    let mut additions = 0;
    for (index, v) in views.iter().enumerate() {
        let group = by_tick
            .get(&v.camera.tick)
            .context("No actors for camera")?
            .iter()
            .map(|&s| Ok((s, s.at(v.camera)?)))
            .collect::<Result<Vec<_>>>()?;
        let frame = motion
            .breakables
            .as_ref()
            .and_then(|b| b.frames.get(&v.camera.tick));
        let held = check_group(&group, frame)?;
        held_views += usize::from(held > 0);
        let known = v.bystanders.as_ref().context("Missing watch list")?;
        let mut found = vec![];
        for (s, p) in group {
            let actor = [s.entity, s.serial];
            if actor == v.hero || actor == v.unit || known.iter().any(|b| b.actor == actor) {
                continue;
            }
            let Some(p) = p else { continue };
            let world = p.map_sightlines.as_ref().context("Missing map counts")?;
            if world.clear_samples == 0 {
                continue;
            }
            let peers = p
                .actor_sightlines
                .as_ref()
                .context("Missing actor counts")?;
            found.push(json!({
                "actor":actor, "clear_samples":world.clear_samples,
                "clear_centers_xyxy_in_source":world.clear_centers_xyxy_in_source,
                "front_samples":peers.front_samples,
            }));
        }
        if !found.is_empty() {
            additions += found.len();
            extra.push(json!({
                "view":index, "zone":v.zone, "camera":v.camera,
                "held_actors":held, "additional_actors":found
            }));
        }
    }
    Ok(json!({
        "views":views.len(), "views_with_held_actors":held_views,
        "views_with_additions":extra.len(), "additional_projections":additions,
        "review":extra,
        "note":"Additional actors with a clear map ray. Held actors leave front counts unknown. Clear sample centers are not boxes. Empty results cannot certify an empty scene."
    }))
}

pub(super) fn summarize(views: &[FightView], study: &Value, dir: &Path) -> Result<Value> {
    Ok(validated(views, study, dir)?.1)
}

fn validated(views: &[FightView], study: &Value, dir: &Path) -> Result<(Motion, Value)> {
    let verify = study["verify_repeats"] == true;
    let props = study["check_breakables"] == true;
    let offline = study["schema"] == 6;
    if let Some(part) = study.get("study_part") {
        ensure!(offline, "Unexpected study part");
        serde_json::from_value::<super::StudyPart>(part.clone())?;
    }
    if offline {
        ensure!(
            verify && props && study["verify_idle"] == true && study["check_frustum"] == true,
            "Incomplete offline checks"
        );
    } else {
        ensure!(
            study.get("verify_idle").is_none() && study.get("check_frustum").is_none(),
            "Unexpected offline settings"
        );
    }
    let schema = if offline {
        6
    } else if props {
        5
    } else if verify {
        4
    } else {
        3
    };
    ensure!(
        study["schema"] == schema
            && (verify || study.get("verify_repeats").is_none())
            && (props || study.get("check_breakables").is_none())
            && study["selection"] == "pair_and_eligible_bystanders"
            && study["labels_produced"] == 0
            && study["views"] == views.len()
            && !views.is_empty(),
        "Expected an aligned fight study with bystanders"
    );
    let motion: Motion = read(&dir.join("motion.json"))?;
    let mut plan = request(
        motion.match_id,
        views,
        Participants::PairAndEligibleBystanders,
    );
    ensure!(
        motion.frame.is_inset() || offline,
        "Unexpected native measurement"
    );
    plan.frame = motion.frame;
    plan.verify_repeats = verify;
    plan.check_breakables = props;
    if let Some(b) = &motion.breakables {
        ensure!(
            b.frames.len()
                == plan
                    .cameras
                    .iter()
                    .map(|c| c.tick)
                    .collect::<BTreeSet<_>>()
                    .len()
                && plan
                    .cameras
                    .iter()
                    .all(|c| b.frames.get(&c.tick).is_some_and(|f| f.engine == c.engine)),
            "Breakable frame clocks disagree"
        );
    }
    ensure!(
        motion.schema
            == (if offline {
                12
            } else if props {
                10
            } else if verify {
                9
            } else {
                7
            })
            && motion.verify_idle == offline
            && motion.check_frustum == offline
            && (!offline || (motion.measurements_requested && motion.neutral_pose_lag.is_none()))
            && motion.breakables.is_some() == props
            && motion.verify_repeats == verify
            && motion.labels_produced == 0
            && study["match_id"] == motion.match_id
            && study["demo"] == motion.demo
            && study["source"] == json!(motion.source)
            && study["counts"]["snapshots"] == motion.snapshots.len()
            && study["cameras"] == motion.cameras.len()
            && motion.cameras == plan.cameras
            && read::<Value>(&dir.join("plan.json"))? == json!(plan),
        "Study, plan and motion inputs disagree"
    );
    let cross_view = additions(views, &motion, &plan)?;
    Ok((motion, cross_view))
}

fn selected_queue(dir: &Path, per_zone: u8) -> Result<Value> {
    let checked = checked(dir)?;
    let selection = queue::Criteria::offline(per_zone);
    selection.select(
        &checked.motion,
        &checked.views,
        &checked.review,
        &checked.study,
        &checked.digest,
    )
}

pub(crate) fn engine_queue(dir: &Path) -> Result<Value> {
    let path = dir.join("queue.json");
    let queue: Value = read(&path)?;
    let per_zone = queue["per_zone"]
        .as_u64()
        .and_then(|n| u8::try_from(n).ok())
        .context("Queue zone budget")?;
    let expected = selected_queue(dir, per_zone)?;
    ensure!(
        serde_json::to_vec(&expected)? == std::fs::read(path)?,
        "Camera queue differs from the verified offline study"
    );
    Ok(expected)
}

pub(super) fn offline(dir: &Path, per_zone: u8) -> Result<()> {
    let queue = selected_queue(dir, per_zone)?;
    std::fs::write(dir.join("queue.json"), serde_json::to_vec(&queue)?)?;
    audit::save(
        &dir.join("motion.json"),
        &dir.join("visibility.json"),
        Some(dir),
    )?;
    Ok(())
}

pub(crate) fn run(dir: &Path, out: &Path) -> Result<()> {
    publish(dir, out, None)
}

pub(crate) fn verify_files(dir: &Path, study: &Value, digest: &str) -> Result<()> {
    ensure!(
        install::sha(&dir.join("study.json"))? == digest,
        "Study changed"
    );
    if study["schema"] == 6 {
        ensure!(
            study["sha256"]["world.json"] == install::sha(&dir.join("world.json"))?,
            "World inventory changed"
        );
    }
    for name in ["exchanges.json", "views.json", "plan.json", "motion.json"] {
        ensure!(
            study["sha256"][name] == install::sha(&dir.join(name))?,
            "Study file changed: {name}"
        );
    }
    Ok(())
}

struct Checked {
    digest: String,
    study: Value,
    views: Vec<FightView>,
    motion: Motion,
    review: Value,
}

fn checked(dir: &Path) -> Result<Checked> {
    let summary = dir.join("study.json");
    let digest = install::sha(&summary)?;
    let study: Value = read(&summary)?;
    verify_files(dir, &study, &digest)?;
    let views: Vec<FightView> = read(&dir.join("views.json"))?;
    let (motion, review) = validated(&views, &study, dir)?;
    if let Some(first) = study.get("cross_view") {
        ensure!(first == &review, "Review changed");
    }
    Ok(Checked {
        digest,
        study,
        views,
        motion,
        review,
    })
}

fn publish(dir: &Path, out: &Path, queue: Option<&queue::Criteria>) -> Result<()> {
    ensure!(!out.exists(), "Choose a new report");
    let Checked {
        digest,
        study,
        views,
        motion,
        review,
    } = checked(dir)?;
    let (result, message) = if let Some(q) = queue {
        let plan = q.select(&motion, &views, &review, &study, &digest)?;
        let message = json!({"queue":out, "selected":plan["selected"],"zones":plan["zones"]});
        (plan, message)
    } else {
        let result = json!({
            "schema":1,"match_id":study["match_id"],"demo":study["demo"],"study_sha256":digest,
            "labels_produced":0,"cross_view":review
        });
        let message = json!({"report":out,"views_with_additions":review["views_with_additions"],"additional_projections":review["additional_projections"]});
        (result, message)
    };
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut tmp, &result)?;
    tmp.as_file().sync_all()?;
    verify_files(dir, &study, &digest)?;
    tmp.persist_noclobber(out)?;
    println!("{message}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::Bystander;
    use super::*;

    pub(super) fn view(zone: usize, actor: [u32; 2]) -> FightView {
        FightView {
            zone,
            class: "neutral_plant".into(),
            camera: pose::Camera {
                tick: 100,
                engine: 300,
                pose: [zone as f64, 0., 0., 0., 90., 0.],
            },
            hero_shot: 90,
            retaliation: Some(100),
            hero: [1, 5],
            unit: [2, 6],
            hero_xy: [0.5, 0.5],
            neutral_xy: [0.1, 0.3],
            rays: [1, 1],
            depth: 17.,
            other_candidates: 1,
            bystanders: Some(vec![Bystander {
                actor,
                class: "hero_10".into(),
                clear: 4,
                edge_check: false,
                transitioning: false,
                surface_mask: 0,
                class_in_scope: true,
            }]),
        }
    }

    fn study() -> (Vec<FightView>, pose::Request, Value) {
        let views = vec![view(0, [3, 7]), view(1, [4, 8])];
        let plan = request(44, &views, Participants::PairAndEligibleBystanders);
        let snapshots=plan.actors.iter().map(|actor|{
            let projections=plan.cameras.iter().map(|cam| json!({
                "camera":cam,"hold":null,
                "map_sightlines":{"covered_samples":4,"blocked_samples":1,"uncertain_samples":1,
                    "clear_samples":2,"clear_centers_xyxy_in_source":[130,74,134,74]},
                "actor_sightlines":{"peer_count":3,"held_peers":0,"front_samples":1,"nearer_actor_samples":1,"tied_samples":0}
            })).collect::<Vec<_>>();
            json!({"entity":actor.entity,"serial":actor.serial,"tick":100,"net":300,"projections":projections})
        }).collect::<Vec<_>>();
        let motion = json!({"schema":7,"match_id":44,"demo":"demo","labels_produced":0,
            "source":{"build":7,"client":3,"hashes":{},"revision":1},"cameras":plan.cameras,"snapshots":snapshots});
        (views, plan, motion)
    }

    #[test]
    fn only_adds_unlisted_actors_with_map_support() -> Result<()> {
        let (mut views, plan, mut data) = study();
        let check = |views: &[FightView], data: &Value| {
            additions(views, &serde_json::from_value(data.clone())?, &plan)
        };
        let both = check(&views, &data)?;
        assert_eq!(both["views_with_additions"], 2);
        assert_eq!(both["additional_projections"], 2);
        assert_eq!(
            both["review"][0]["additional_actors"][0]["actor"],
            json!([4, 8])
        );
        assert_eq!(
            both["review"][1]["additional_actors"][0]["actor"],
            json!([3, 7])
        );
        let p = &mut data["snapshots"][3]["projections"][0];
        p["hold"] = json!("no_area_in_inset");
        p["map_sightlines"] = json!({"covered_samples":0,"clear_samples":0,"blocked_samples":0,"uncertain_samples":0});
        p["actor_sightlines"]["front_samples"] = json!(0);
        p["actor_sightlines"]["nearer_actor_samples"] = json!(0);
        let one = check(&views, &data)?;
        assert_eq!(one["views_with_held_actors"], 0);
        assert_eq!(one["additional_projections"], 1);
        let mut candidate = view(1, [3, 9]).bystanders.unwrap().pop().unwrap();
        candidate.transitioning = true;
        let known = views[1].bystanders.as_mut().unwrap();
        known.push(candidate);
        assert_eq!(check(&views, &data)?["additional_projections"], 1);
        views[1].bystanders.as_mut().unwrap()[1].actor = [3, 7];
        assert_eq!(check(&views, &data)?["additional_projections"], 0);
        Ok(())
    }

    #[test]
    fn unmeasured_peer_keeps_the_front_count_unknown() -> Result<()> {
        let (views, plan, mut data) = study();
        let rows = &mut data["snapshots"];
        let camera = views[0].camera;
        rows[0]["projections"][0] = json!({"camera":camera,"hold":"near_plane_or_invalid_point"});
        for index in 1..=3 {
            let p = &mut rows[index]["projections"][0];
            p["actor_sightlines"] = json!({"peer_count":3,"held_peers":1});
            p["measured_actor_sightlines"] = json!({"peer_count":2,"held_peers":0,"front_samples":1,"nearer_actor_samples":1,"tied_samples":0});
        }
        let got = additions(&views, &serde_json::from_value(data.clone())?, &plan)?;
        assert_eq!(got["views_with_held_actors"], 1);
        let first = &got["review"][0];
        assert_eq!(first["held_actors"], 1);
        assert_eq!(first["additional_actors"][0]["clear_samples"], 2);
        assert!(first["additional_actors"][0]["front_samples"].is_null());
        data["snapshots"][3]["projections"][0]["actor_sightlines"]["front_samples"] = json!(2);
        assert!(additions(&views, &serde_json::from_value(data)?, &plan).is_err());
        Ok(())
    }
    #[test]
    fn rejects_drift_duplicate_rows_and_missing_or_wrong_projections() -> Result<()> {
        let (views, plan, data) = study();
        let rejects = |candidate: Value| -> Result<()> {
            assert!(additions(&views, &serde_json::from_value(candidate)?, &plan).is_err());
            Ok(())
        };
        let mut candidate = data.clone();
        candidate["snapshots"][1]["net"] = json!(301);
        rejects(candidate)?;
        let mut candidate = data.clone();
        candidate["snapshots"][1] = candidate["snapshots"][0].clone();
        rejects(candidate)?;
        let mut candidate = data.clone();
        candidate["snapshots"].as_array_mut().unwrap().pop();
        rejects(candidate)?;
        let mut candidate = data.clone();
        let p = &mut candidate["snapshots"][0]["projections"];
        p[1] = p[0].clone();
        rejects(candidate)?;
        let mut candidate = data.clone();
        candidate["snapshots"][1]["projections"]
            .as_array_mut()
            .unwrap()
            .pop();
        rejects(candidate)?;
        let mut candidate = data.clone();
        candidate["snapshots"][3]["projections"][0]["map_sightlines"]["covered_samples"] = json!(1);
        rejects(candidate)?;
        let mut candidate = data.clone();
        candidate["snapshots"][3]["projections"][0]["actor_sightlines"]["tied_samples"] = json!(2);
        rejects(candidate)?;
        let mut candidate = data;
        candidate["snapshots"][0]["measurement_hold"] = json!("missing");
        rejects(candidate)
    }

    #[test]
    fn ties_output_to_the_whole_study_and_never_replaces_files() -> Result<()> {
        let (views, plan, data) = study();
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let out = root.join("review.json");
        let later = root.join("later.json");
        let mut hashes = BTreeMap::new();
        for (name, value) in [
            ("plan.json", json!(plan)),
            ("views.json", json!(views)),
            ("exchanges.json", json!([])),
            ("motion.json", data.clone()),
        ] {
            let path = root.join(name);
            crate::write(&path, &value)?;
            hashes.insert(name, install::sha(&path)?);
        }
        let mut meta = json!({"schema":3,"selection":"pair_and_eligible_bystanders",
            "match_id":44,"demo":"demo","source":data["source"],"sha256":hashes,
            "labels_produced":0,"views":2,"cameras":2,"counts":{"snapshots":4}});
        let manifest = root.join("study.json");
        crate::write(&manifest, &meta)?;
        run(root, &out)?;
        let first: Value = read(&out)?;
        assert_eq!(first["study_sha256"], install::sha(&manifest)?);
        assert_eq!(first["labels_produced"], 0);
        assert!(run(root, &out).is_err());
        assert_eq!(read::<Value>(&out)?, first);
        meta["cross_view"] = first["cross_view"].clone();
        meta["cross_view"]["additional_projections"] = json!(0);
        std::fs::write(&manifest, serde_json::to_vec(&meta)?)?;
        assert!(run(root, &later).is_err());
        assert!(!later.exists());
        meta["cross_view"] = first["cross_view"].clone();
        std::fs::write(&manifest, serde_json::to_vec(&meta)?)?;
        std::fs::write(root.join("exchanges.json"), "[1]")?;
        assert!(run(root, &later).is_err());
        assert!(!later.exists());
        Ok(())
    }
}

#[test]
fn stationary_pose_must_have_a_consistent_earlier_clock() -> Result<()> {
    let source = json!({
        "entity":10,"serial":4,"tick":40,"net":103,"kind":"CNPC_TrooperNeutral",
        "graph_update_enabled":false,"prefix_u32":99,"net_minus_prefix":4,
        "idle_from":{"tick":36,"net":99,"repeated_at":{"tick":37,"net":100}}
    });
    let row: Sample = serde_json::from_value(source.clone())?;
    row.check_stamp(true, true)?;
    assert!(row.check_stamp(false, true).is_err());
    assert!(row.check_stamp(true, false).is_err());
    for (field, value) in [
        ("net", json!(104)),
        ("tick", json!(41)),
        ("kind", json!("CCitadelPlayerPawn")),
        ("graph_update_enabled", json!(true)),
        ("net_minus_prefix", json!(3)),
        ("repeated_from", json!({"tick":39,"net":102})),
        ("prefix_u32", json!(101)),
        (
            "idle_from",
            json!({"tick":36,"net":99,"repeated_at":{"tick":38,"net":101}}),
        ),
    ] {
        let mut bad = source.clone();
        bad[field] = value;
        let row: Sample = serde_json::from_value(bad)?;
        assert!(row.check_stamp(true, true).is_err(), "{field}");
    }
    Ok(())
}
