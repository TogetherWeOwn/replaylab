//! Separate missing projection evidence from a measured lack of front samples.
//! A view may have a visible actor and still need review for another actor.
use super::{BTreeMap, BTreeSet, Motion, Path, Sample, check_group, install, json, read};
use anyhow::{Context, Result, ensure};
use serde::Serialize;

#[path = "alternate.rs"]
mod alternate;

type Actor = [u32; 2];

#[derive(Clone, Copy, Serialize)]
struct Support {
    actor: Actor,
    samples: u32,
    uncertain: u32,
    clipped: bool,
}

#[derive(Serialize)]
struct Review {
    entity: u32,
    serial: u32,
    #[serde(flatten)]
    evidence: Evidence,
}

#[derive(Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
enum Evidence {
    Held,
    Unsampled,
    NoFront {
        blocked: u32,
        uncertain: u32,
        surface_mask: u32,
        nearer: u32,
        tied: u32,
        intercepted: u32,
    },
}

impl Evidence {
    fn uncertain(&self) -> bool {
        matches!(self, Self::NoFront { uncertain: 1.., .. })
    }
}

#[derive(Default, Serialize)]
struct View {
    index: usize,
    tick: u32,
    engine: u32,
    selected: usize,
    held: usize,
    outside: usize,
    unsampled: usize,
    with_front_samples: usize,
    front_samples: u64,
    blocked_samples: u64,
    uncertain_samples: u64,
    uncertain_surface_mask: u32,
    nearer_actor_samples: u64,
    tied_samples: u64,
    intercepted_front_samples: u64,
    review: Vec<Review>,
    #[serde(skip)]
    front: Vec<Support>,
}

#[derive(Default, Serialize)]
struct Totals {
    cameras: usize,
    all_projections_known: usize,
    with_front_samples: usize,
    supported_with_uncertain_peer: usize,
    zero_front_samples: usize,
    zero_with_holds: usize,
    zero_with_uncertain_map: usize,
    zero_with_breakable_hits: usize,
    zero_with_ties: usize,
    zero_with_unsampled_geometry: usize,
}

impl Totals {
    fn record(&mut self, view: &View) {
        self.cameras += 1;
        self.all_projections_known += usize::from(view.held == 0);
        if view.front_samples > 0 {
            self.with_front_samples += 1;
            self.supported_with_uncertain_peer +=
                usize::from(view.review.iter().any(|r| r.evidence.uncertain()));
        } else {
            self.zero_front_samples += 1;
            self.zero_with_holds += usize::from(view.held > 0);
            self.zero_with_uncertain_map += usize::from(view.uncertain_samples > 0);
            self.zero_with_breakable_hits += usize::from(view.intercepted_front_samples > 0);
            self.zero_with_ties += usize::from(view.tied_samples > 0);
            self.zero_with_unsampled_geometry += usize::from(view.unsampled > 0);
        }
    }
}

fn describe(motion: &Motion, index: usize, samples: &[&Sample]) -> Result<View> {
    let camera = motion.cameras[index];
    let frame = motion
        .breakables
        .as_ref()
        .and_then(|b| b.frames.get(&camera.tick))
        .context("Missing breakable frame")?;
    ensure!(frame.engine == camera.engine, "Different breakable clock");
    let group = samples
        .iter()
        .map(|&s| Ok((s, s.at(camera)?)))
        .collect::<Result<Vec<_>>>()?;
    let held = check_group(&group, Some(frame))?;
    let mut view = View {
        index,
        tick: camera.tick,
        engine: camera.engine,
        held,
        selected: samples.len(),
        ..View::default()
    };
    for (sample, p) in group {
        let review = |evidence| Review {
            entity: sample.entity,
            serial: sample.serial,
            evidence,
        };
        let Some(p) = p else {
            view.review.push(review(Evidence::Held));
            continue;
        };
        let map = p.map_sightlines.as_ref().context("Missing map counts")?;
        ensure!(map.step_px == Some(4), "Unexpected grid spacing");
        let mask = map.surface_mask.context("Missing surface mask")?;
        ensure!(
            mask & !0xfe == 0 && (map.uncertain_samples == 0 || mask != 0),
            "Inconsistent uncertain surface mask"
        );
        if p.hold.as_deref() == Some("no_area_in_inset") {
            ensure!(
                p.inset_xyxy_in_source.is_none(),
                "Unexpected crop outside the inset"
            );
            view.outside += 1;
        } else {
            ensure!(
                p.inset_xyxy_in_source.is_some() && p.unbounded_xyxy.is_some(),
                "Missing projection extent for actor {}",
                sample.entity
            );
            view.unsampled += usize::from(map.covered_samples == 0);
        }
        let measured = samples.len() - held;
        ensure!(
            p.measured_actor_sightlines.is_some() == (held > 0 && measured > 1),
            "Inconsistent partial comparison"
        );
        let (nearer, tied) = if measured > 1 {
            let peers = p
                .measured_actor_sightlines
                .as_ref()
                .or(p.actor_sightlines.as_ref())
                .context("Missing measured peers")?;
            ensure!(
                peers.held_peers == 0
                    && peers.peer_count == measured - 1
                    && peers.consistent(map.clear_samples)
                    && peers.front_centers_xyxy_in_source.is_some()
                        == peers.front_samples.is_some_and(|n| n > 0),
                "Inconsistent comparison with measured peers"
            );
            (
                peers.nearer_actor_samples.context("Missing nearer count")?,
                peers.tied_samples.context("Missing tied count")?,
            )
        } else {
            (0, 0)
        };
        view.nearer_actor_samples += u64::from(nearer);
        view.tied_samples += u64::from(tied);
        let hits = p
            .breakable_sightlines
            .as_ref()
            .context("Missing breakable counts")?;
        view.intercepted_front_samples += u64::from(hits.intercepted_front_samples);
        if hits.remaining_front_samples > 0 {
            view.front.push(Support {
                actor: [sample.entity, sample.serial],
                samples: hits.remaining_front_samples,
                uncertain: map.uncertain_samples,
                clipped: p.unbounded_xyxy != p.inset_xyxy_in_source,
            });
        }
        view.front_samples += u64::from(hits.remaining_front_samples);
        view.blocked_samples += u64::from(map.blocked_samples);
        view.uncertain_samples += u64::from(map.uncertain_samples);
        if map.uncertain_samples > 0 {
            view.uncertain_surface_mask |= mask;
        }
        if hits.remaining_front_samples == 0 && p.hold.is_none() {
            let evidence = if map.covered_samples == 0 {
                Evidence::Unsampled
            } else {
                Evidence::NoFront {
                    blocked: map.blocked_samples,
                    uncertain: map.uncertain_samples,
                    surface_mask: mask,
                    nearer,
                    tied,
                    intercepted: hits.intercepted_front_samples,
                }
            };
            view.review.push(review(evidence));
        }
    }
    view.with_front_samples = view.front.len();
    ensure!(
        view.review.len() + view.with_front_samples + view.outside == view.selected,
        "Unaccounted actor in camera {index}"
    );
    Ok(view)
}

fn audit(motion: &Motion) -> Result<(Totals, Vec<View>)> {
    let schema = if motion.check_frustum {
        12
    } else if motion.verify_idle {
        11
    } else {
        10
    };
    ensure!(
        motion.schema == schema
            && motion.labels_produced == 0
            && motion.measurements_requested
            && motion.neutral_pose_lag.is_none()
            && motion.breakables.is_some()
            && !motion.cameras.is_empty(),
        "Expected a measured, single-clock motion report with cameras and breakable checks"
    );
    let mut clocks = BTreeMap::new();
    for (i, c) in motion.cameras.iter().enumerate() {
        ensure!(
            c.pose.iter().all(|n| n.abs() <= f64::from(f32::MAX))
                && c.pose[3].abs() <= 90.
                && c.pose[4].abs() <= 360.
                && c.pose[5] == 0.,
            "Invalid camera"
        );
        let views = clocks.entry(c.tick).or_insert_with(Vec::new);
        ensure!(
            views
                .iter()
                .all(|prev: &usize| motion.cameras[*prev].engine == c.engine
                    && motion.cameras[*prev] != *c),
            "Duplicate camera or conflicting clocks"
        );
        views.push(i);
    }
    let mut keys = BTreeSet::new();
    let mut at = BTreeMap::new();
    for s in &motion.snapshots {
        ensure!(
            keys.insert((s.tick, s.entity, s.serial)),
            "Repeated actor sample"
        );
        let count = clocks.get(&s.tick).map_or(0, Vec::len);
        ensure!(
            s.projections.is_empty() || s.projections.len() == count,
            "Unexpected projection count"
        );
        at.entry(s.tick).or_insert_with(Vec::new).push(s);
    }
    let mut totals = Totals::default();
    let mut views = Vec::with_capacity(motion.cameras.len());
    for (index, c) in motion.cameras.iter().enumerate() {
        let samples = at.get(&c.tick).context("No actors for camera")?;
        let view = describe(motion, index, samples).with_context(|| format!("Camera {index}"))?;
        totals.record(&view);
        views.push(view);
    }
    Ok((totals, views))
}

pub(super) fn save(input: &Path, out: &Path, study: Option<&Path>) -> Result<serde_json::Value> {
    ensure!(!out.exists(), "Choose a new report");
    let digest = install::sha(input)?;
    let motion: Motion = read(input)?;
    let (totals, views) = audit(&motion)?;
    let mut result = json!({
        "schema":1,"motion_sha256":digest,"match_id":motion.match_id,
        "demo":motion.demo,"client":motion.source.client,"build":motion.source.build,
        "totals":totals,"views":views,"labels_produced":0,
        "note":"Review only. Zero front samples cannot establish an empty scene. Counts refer to selected actors. Missing projections, uncertain surfaces and untested objects can hide targets.",
        "surface_bits":{"2":"cosmic_veil","4":"cosmic_veil_doublesided","8":"dynamic_or_interactive","16":"cutout","32":"glass_refraction_or_water","64":"blended_effect_or_detail","128":"unnamed"}
    });
    if let Some(dir) = study {
        let (source, choices) = alternate::compare(input, dir, &motion, &views)?;
        result["schema"] = json!(2);
        result["study_sha256"] = json!(source);
        result["alternates"] = choices;
    }
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut tmp, &result)?;
    tmp.as_file().sync_all()?;
    ensure!(install::sha(input)? == digest, "Motion file changed");
    tmp.persist_noclobber(out)?;
    Ok(result["totals"].take())
}

pub(crate) fn run(input: &Path, out: &Path, study: Option<&Path>) -> Result<()> {
    let totals = save(input, out, study)?;
    println!(
        "{}",
        json!({"report":out,"totals":totals,"labels_produced":0})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn input() -> Value {
        let camera = json!({"tick":10,"engine":100,"pose":[1.,2.,3.,4.,5.,0.]});
        json!({
            "schema":12,"measurements_requested":true,"check_frustum":true,
            "match_id":123,"demo":"a".repeat(64),
            "source":{"build":1,"client":6950,"revision":0,"hashes":{}},
            "cameras":[camera],"breakables":{"frames":{"10":{"engine":100,"active":[]}}},
            "snapshots":[{"tick":10,"net":100,"entity":23,"serial":4,"projections":[{
                "camera":camera,"unbounded_xyxy":[128.,72.,240.,140.],
                "inset_xyxy_in_source":[128.,72.,240.,140.],
                "map_sightlines":{"covered_samples":4,"uncertain_samples":4,"blocked_samples":0,
                "clear_samples":0,"surface_mask":32,"step_px":4},
                "breakable_sightlines":{"map_clear_samples":0,"intercepted_samples":0,"remaining_samples":0,
                "intercepted_front_samples":0,"remaining_front_samples":0,"first_hits":[]}
            }]}],"labels_produced":0
        })
    }

    fn result(v: Value) -> Result<(Totals, Vec<View>)> {
        audit(&serde_json::from_value(v)?)
    }

    #[test]
    fn zero_behind_uncertain_surface_remains_in_review() -> Result<()> {
        let (totals, views) = result(input())?;
        assert_eq!(totals.zero_front_samples, 1);
        assert_eq!(totals.zero_with_uncertain_map, 1);
        assert_eq!(totals.zero_with_holds, 0);
        assert_eq!(views[0].uncertain_surface_mask, 32);
        assert_eq!(views[0].uncertain_samples, 4);
        assert_eq!(views[0].unsampled, 0);
        Ok(())
    }

    #[test]
    fn held_or_unknown_is_never_an_empty_crop() -> Result<()> {
        let mut v = input();
        v["snapshots"][0]["projections"] = json!([]);
        assert!(result(v.clone()).is_err());
        v["snapshots"][0]["playback_hold"] = json!("missing");
        let (totals, views) = result(v)?;
        assert_eq!(totals.all_projections_known, 0);
        assert_eq!(totals.zero_with_holds, 1);
        assert_eq!(views[0].held, 1);
        assert_eq!(views[0].outside, 0);
        assert_eq!(views[0].unsampled, 0);
        Ok(())
    }

    #[test]
    fn outside_is_different_from_geometry_between_grid_points() -> Result<()> {
        let mut v = input();
        let p = &mut v["snapshots"][0]["projections"][0];
        p["map_sightlines"]["covered_samples"] = json!(0);
        p["map_sightlines"]["uncertain_samples"] = json!(0);
        p["map_sightlines"]["surface_mask"] = json!(0);
        let (t, views) = result(v.clone())?;
        assert_eq!(t.zero_with_unsampled_geometry, 1);
        assert_eq!(views[0].outside, 0);
        let p = &mut v["snapshots"][0]["projections"][0];
        p["hold"] = json!("no_area_in_inset");
        p["inset_xyxy_in_source"] = Value::Null;
        let (t, views) = result(v)?;
        assert_eq!(t.zero_with_unsampled_geometry, 0);
        assert_eq!(views[0].outside, 1);
        Ok(())
    }

    #[test]
    fn count_only_front_points_left_after_the_prop() -> Result<()> {
        let mut v = input();
        let p = &mut v["snapshots"][0]["projections"][0];
        p["map_sightlines"] = json!({"covered_samples":4,"uncertain_samples":0,"blocked_samples":0,
        "clear_samples":4,"surface_mask":0,"step_px":4,"clear_centers_xyxy_in_source":[130,74,134,78]});
        p["breakable_sightlines"] = json!({"map_clear_samples":4,"intercepted_samples":2,
        "remaining_samples":2,"intercepted_front_samples":2,"remaining_front_samples":2,
        "remaining_front_centers_xyxy_in_source":[130,74,130,78],
        "first_hits":[{"entity":11,"serial":12,"samples":2,"bind_pose":false}]});
        assert!(result(v.clone()).is_err());
        v["breakables"]["frames"]["10"]["active"] = json!([{"entity":11,"serial":12}]);
        let (t, views) = result(v.clone())?;
        assert_eq!(t.with_front_samples, 1);
        assert_eq!(views[0].front_samples, 2);
        assert_eq!(views[0].intercepted_front_samples, 2);
        let b = &mut v["snapshots"][0]["projections"][0]["breakable_sightlines"];
        b["intercepted_samples"] = json!(4);
        b["intercepted_front_samples"] = json!(4);
        b["remaining_front_samples"] = json!(0);
        b["remaining_samples"] = json!(0);
        b["remaining_front_centers_xyxy_in_source"] = Value::Null;
        b["first_hits"][0]["samples"] = json!(4);
        assert_eq!(result(v)?.0.zero_with_breakable_hits, 1);
        Ok(())
    }

    #[test]
    fn reject_mixed_clocks_bad_counts_and_unmeasured_input() {
        for (ptr, value) in [
            ("/schema", json!(10)),
            ("/labels_produced", json!(1)),
            ("/measurements_requested", json!(false)),
            ("/breakables", Value::Null),
            ("/breakables/frames/10/engine", json!(101)),
            ("/snapshots/0/net", json!(99)),
            (
                "/snapshots/0/projections/0/map_sightlines/step_px",
                json!(1),
            ),
            (
                "/snapshots/0/projections/0/map_sightlines/surface_mask",
                json!(0),
            ),
            (
                "/snapshots/0/projections/0/map_sightlines/clear_samples",
                json!(1),
            ),
            (
                "/snapshots/0/projections/0/breakable_sightlines/remaining_front_samples",
                json!(1),
            ),
        ] {
            let mut v = input();
            *v.pointer_mut(ptr).unwrap() = value;
            assert!(result(v).is_err(), "{ptr}");
        }
        let mut v = input();
        v["neutral_pose_lag"] = json!(6);
        assert!(result(v).is_err());
        let mut v = input();
        let dup = v["cameras"][0].clone();
        v["cameras"].as_array_mut().unwrap().push(dup);
        assert!(result(v).is_err());
    }

    #[test]
    fn a_supported_actor_cannot_clear_a_different_actor_or_a_held_peer() -> Result<()> {
        let mut v = input();
        let mut second = v["snapshots"][0].clone();
        let first = &mut v["snapshots"][0]["projections"][0];
        first["map_sightlines"] = json!({"covered_samples":4,"uncertain_samples":2,"blocked_samples":0,
            "clear_samples":2,"surface_mask":32,"step_px":4,"clear_centers_xyxy_in_source":[130,74,130,78]});
        first["breakable_sightlines"]["map_clear_samples"] = json!(2);
        first["breakable_sightlines"]["remaining_samples"] = json!(2);
        second["entity"] = json!(24);
        let p = &mut second["projections"][0];
        p["map_sightlines"] = json!({"covered_samples":4,"uncertain_samples":0,"blocked_samples":0,
            "clear_samples":4,"surface_mask":0,"step_px":4,"clear_centers_xyxy_in_source":[130,74,134,78]});
        p["breakable_sightlines"] = json!({"map_clear_samples":4,"intercepted_samples":0,
            "remaining_samples":4,"intercepted_front_samples":0,"remaining_front_samples":3,
            "remaining_front_centers_xyxy_in_source":[130,74,134,78],"first_hits":[]});
        v["snapshots"].as_array_mut().unwrap().extend([
            second,
            json!({"entity":25,"serial":7,"tick":10,"net":100,"projection_hold":"missing"}),
        ]);
        for i in [0, 1] {
            let p = &mut v["snapshots"][i]["projections"][0];
            p["actor_sightlines"] = json!({"peer_count":2,"held_peers":1});
            p["measured_actor_sightlines"] = json!({"peer_count":1,"held_peers":0,
                "nearer_actor_samples":1-i,"tied_samples":1,"front_samples":3*i,
                "front_centers_xyxy_in_source":(i==1).then_some([130,74,134,78])});
        }
        let (totals, views) = result(v.clone())?;
        let view = &views[0];
        assert_eq!(
            (
                view.front_samples,
                view.nearer_actor_samples,
                view.tied_samples
            ),
            (3, 1, 2)
        );
        assert_eq!(totals.supported_with_uncertain_peer, 1);
        assert_eq!(totals.all_projections_known, 0);
        assert_eq!(totals.zero_front_samples, 0);
        assert_eq!(view.review.len(), 2);
        assert_eq!(view.review[0].entity, 23);
        assert!(view.review[0].evidence.uncertain());
        assert_eq!(view.review[1].entity, 25);
        assert!(matches!(view.review[1].evidence, Evidence::Held));
        v["snapshots"][1]["projections"][0]["measured_actor_sightlines"]["tied_samples"] = json!(2);
        assert!(result(v).is_err());
        Ok(())
    }

    #[test]
    fn earlier_single_clock_schemas_still_read() -> Result<()> {
        for (schema, idle) in [(10, false), (11, true)] {
            let mut v = input();
            v["schema"] = json!(schema);
            v["verify_idle"] = json!(idle);
            v["check_frustum"] = json!(false);
            let (totals, views) = result(v)?;
            assert_eq!(totals.zero_with_uncertain_map, 1);
            let row = serde_json::to_value(&views[0])?;
            assert_eq!(row["review"][0]["reason"], "no_front");
            assert_eq!(row["review"][0]["surface_mask"], 32);
        }
        Ok(())
    }

    #[test]
    fn output_is_tied_to_its_input_and_never_replaced() -> Result<()> {
        let d = tempfile::tempdir()?;
        let source = d.path().join("motion.json");
        let out = d.path().join("review.json");
        std::fs::write(&source, serde_json::to_vec(&input())?)?;
        run(&source, &out, None)?;
        let report: Value = read(&out)?;
        assert_eq!(report["schema"], 1);
        assert!(report.get("alternates").is_none());
        assert_eq!(report["motion_sha256"], install::sha(&source)?);
        assert_eq!(report["labels_produced"], 0);
        assert!(report.get("labels").is_none());
        let digest = install::sha(&out)?;
        assert!(run(&source, &out, None).is_err());
        assert_eq!(install::sha(&out)?, digest);
        Ok(())
    }
}
