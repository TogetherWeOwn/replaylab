//! Measure the poses from verified playback at the study's original actor ticks.
use super::{
    BTreeSet, Checked, Participants, checked, install, json, pose, queue, read, request,
    verify_files,
};
use crate::{capture::verify_pose, write};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::num::NonZeroU32;
use std::path::Path;

fn recorded_plan(
    mut plan: pose::Request,
    expected: &Value,
    proof: &[Value],
) -> Result<pose::Request> {
    let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(expected)?));
    let mut ticks = BTreeSet::new();
    let mut cameras = Vec::new();
    for shot in proof {
        ensure!(
            shot["queue_sha256"] == hash,
            "The capture must use the original fight queue"
        );
        let index: usize = serde_json::from_value(shot["row"].clone())?;
        let row = expected["rows"]
            .get(index)
            .context("No such fight request")?;
        ensure!(
            row == &shot["requested"] && row["mode"] == "fly",
            "Capture request changed"
        );
        let end = &shot["arrived"];
        ensure!(
            end["tick"] == row["tick"] && end["engine"] == row["engine"],
            "Capture clock changed"
        );
        let view = &row["comparison"];
        let tick = serde_json::from_value(view["tick"].clone())?;
        let engine = serde_json::from_value(view["engine"].clone())?;
        let pose =
            verify_pose(row, end["pose"].as_str())?.context("Missing recorded free camera")?;
        ensure!(ticks.insert(tick), "Repeated fight tick");
        cameras.push(pose::Camera { tick, engine, pose });
    }
    ensure!(!cameras.is_empty(), "No confirmed cameras");
    // All actors seen from any angle at this time may occlude the selected camera.
    for actor in &mut plan.actors {
        actor.ticks.retain(|t| ticks.contains(t));
    }
    plan.actors.retain(|actor| !actor.ticks.is_empty());
    plan.cameras = cameras;
    Ok(plan)
}

// Keep this pair-only timing control separate. Missing bystanders in the control
// must never count as cleared sightlines in the full measurement.
fn pair_control(plan: &pose::Request, proof: &[Value], lag: NonZeroU32) -> Result<pose::Request> {
    #[derive(serde::Deserialize)]
    struct Pair {
        tick: u32,
        engine: u32,
        hero: [u32; 2],
        unit: [u32; 2],
    }

    ensure!(
        plan.cameras.len() == proof.len(),
        "Missing comparison camera"
    );
    let clocks: BTreeSet<_> = plan.cameras.iter().map(|c| c.tick).collect();
    let mut rows = vec![];
    for (shot, camera) in proof.iter().zip(&plan.cameras) {
        let pair: Pair = serde_json::from_value(shot["requested"]["comparison"].clone())?;
        ensure!(
            (pair.tick, pair.engine) == (camera.tick, camera.engine) && pair.hero != pair.unit,
            "Timing pair does not match the recorded camera"
        );
        let earlier = pair
            .tick
            .checked_sub(lag.get())
            .context("Timing comparison predates the recording")?;
        // motion-batch interprets any sample at a camera tick as an actor in that view.
        ensure!(
            !clocks.contains(&earlier),
            "Timing sample coincides with another capture. Compare the views separately"
        );
        rows.extend([
            (pair.hero, pair.tick),
            (pair.unit, pair.tick),
            (pair.unit, earlier),
        ]);
    }
    Ok(pose::Request {
        frame: plan.frame,
        match_id: plan.match_id,
        actors: super::super::selections(rows.into_iter()),
        cameras: plan.cameras.clone(),
        map_sightlines: true,
        check_breakables: plan.check_breakables,
        neutral_pose_lag: Some(lag),
        verify_repeats: false,
        verify_idle: false,
        check_frustum: false,
    })
}

pub(crate) fn measure(
    inputs: &install::Study<'_>,
    dir: &Path,
    original: &Path,
    proof: &[Value],
    out: &Path,
    compare_neutral_lag: Option<NonZeroU32>,
    check_breakables: bool,
) -> Result<Value> {
    let Checked {
        digest,
        study,
        views,
        motion,
        review,
    } = checked(dir)?;
    let selection: queue::Criteria = read(original)?;
    let expected = selection.select(&motion, &views, &review, &study, &digest)?;
    let mut request = request(
        motion.match_id,
        &views,
        Participants::PairAndEligibleBystanders,
    );
    ensure!(
        motion.frame.is_inset(),
        "A native plan cannot verify a screen capture"
    );
    request.verify_repeats = motion.verify_repeats;
    request.verify_idle = motion.verify_idle;
    request.check_frustum = motion.check_frustum;
    let check_breakables = check_breakables || motion.breakables.is_some();
    request.check_breakables = check_breakables;
    let plan = recorded_plan(request, &expected, proof)?;
    let timing = compare_neutral_lag
        .map(|lag| pair_control(&plan, proof, lag))
        .transpose()?;
    ensure!(
        inputs.source == motion.source,
        "Capture study needs matching game data"
    );
    let demo = motion.demo;
    drop(motion.snapshots);
    let path = out.join("motion-plan.json");
    write(&path, &plan)?;
    let report = out.join("motion.json");
    let counts = pose::analyze(inputs, plan, &report, true, Some(&demo))?;
    let mut measurements = json!({
        "study_sha256":digest,"plan_sha256":install::sha(&path)?,"motion_sha256":install::sha(&report)?,
        "counts":counts,"labels_produced":0,"cameras":proof.len(),
        "note":"Verified camera positions at the study ticks. The pause offset is experimental. Image alignment and label completeness require review."
    });
    if check_breakables {
        measurements["check_breakables"] = json!(true);
    }
    if let Some(timing) = timing {
        let path = out.join("timing-plan.json");
        let report = out.join("timing.json");
        write(&path, &timing)?;
        let counts = pose::analyze(inputs, timing, &report, true, Some(&demo))?;
        measurements["pair_control"] = json!({
            "neutral_pose_lag":compare_neutral_lag,
            "plan_sha256":install::sha(&path)?, "motion_sha256":install::sha(&report)?,
            "counts":counts, "labels_produced":0,"cameras":proof.len(),
            "note":"Pair-only timing experiment. Other actors were omitted. Use motion.json for scene visibility."
        });
    }
    verify_files(dir, &study, &digest)?;
    ensure!(
        install::sha(original)? == proof[0]["queue_sha256"],
        "Capture queue changed"
    );
    Ok(measurements)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (pose::Request, Value, Value) {
        let plan = serde_json::from_value(json!({
          "match_id":12,"actors":[
            {"entity":2,"serial":4,"ticks":[2000,3000]},
            {"entity":3,"serial":5,"ticks":[2000]},
            {"entity":4,"serial":4,"ticks":[3000]},
            {"entity":5,"serial":4,"ticks":[2000]}],
          "cameras":[{"tick":2000,"engine":6000,"pose":[0.,0.,0.,0.,0.,0.]}],
          "map_sightlines":true,"verify_repeats":true
        }))
        .unwrap();
        let row = json!({"mode":"fly","position":[2.001,4.,7.],"angles":[1.,5.],
            "comparison":{"hero":[2,4],"unit":[3,5],"tick":2000,"engine":6000},
            "tick":2002,"engine":6002});
        let queue = json!({"rows":[row]});
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&queue).unwrap()));
        let shot = json!({
          "requested":row,"row":0,"queue_sha256":hash,
          "arrived":{"tick":2002,"engine":6002,"pose":"setpos 2.000000 4.000000 7.000000;setang 1.000000 5.000000 0.000000"}
        });
        (plan, queue, shot)
    }

    #[test]
    fn actual_origin_study_clock_and_actors_from_other_angles_are_preserved() -> Result<()> {
        let (plan, q, s) = fixture();
        let batch = recorded_plan(plan, &q, &[s])?;
        assert_eq!(batch.cameras.len(), 1);
        let c = batch.cameras[0];
        assert_eq!((c.tick, c.engine), (2000, 6000));
        assert_eq!(c.pose, [2., 4., 7., 1., 5., 0.]);
        assert!(batch.map_sightlines && batch.verify_repeats);
        assert!(batch.actors.iter().all(|a| a.ticks == [2000]));
        assert_eq!(
            batch.actors.iter().map(|a| a.entity).collect::<Vec<_>>(),
            [2, 3, 5]
        );
        Ok(())
    }

    #[test]
    fn timing_control_preserves_the_observed_camera_and_only_changes_the_neutral_pose() -> Result<()>
    {
        let (plan, q, s) = fixture();
        let proof = [s];
        let mut full = recorded_plan(plan, &q, &proof)?;
        assert!(!full.check_breakables);
        assert!(
            serde_json::to_value(&full)?
                .get("check_breakables")
                .is_none()
        );
        full.check_breakables = true;
        let lag = NonZeroU32::new(6).unwrap();
        let control = pair_control(&full, &proof, lag)?;
        assert!(control.check_breakables);
        assert_eq!(control.match_id, full.match_id);
        assert!(control.cameras == full.cameras && control.map_sightlines);
        assert!(control.neutral_pose_lag == Some(lag) && !control.verify_repeats);
        assert_eq!(
            serde_json::to_value(&control.actors)?,
            json!([
                {"entity":2,"serial":4,"ticks":[2000]},
                {"entity":3,"serial":5,"ticks":[1994,2000]}
            ])
        );
        assert_eq!(full.actors.len(), 3);
        assert!(full.verify_repeats && full.neutral_pose_lag.is_none());
        Ok(())
    }

    #[test]
    fn timing_control_rejects_underflow_and_aliases_between_cameras() -> Result<()> {
        let (plan, q, s) = fixture();
        let mut proof = [s.clone(), s];
        let mut full = recorded_plan(plan, &q, &proof[..1])?;
        assert!(pair_control(&full, &proof[..1], NonZeroU32::new(2001).unwrap()).is_err());
        let lag = NonZeroU32::new(6).unwrap();
        assert!(pair_control(&full, &proof, lag).is_err());
        full.cameras.push(pose::Camera {
            tick: 2006,
            engine: 6006,
            ..full.cameras[0]
        });
        assert!(pair_control(&full, &proof, lag).is_err());
        proof[1]["requested"]["comparison"]["tick"] = json!(2006);
        proof[1]["requested"]["comparison"]["engine"] = json!(6006);
        assert!(pair_control(&full, &proof, lag).is_err());
        let control = pair_control(&full, &proof, NonZeroU32::new(4).unwrap())?;
        assert_eq!(control.actors[0].ticks, [2000, 2006]);
        assert_eq!(control.actors[1].ticks, [1996, 2000, 2002, 2006]);
        Ok(())
    }

    #[test]
    fn changed_queue_row_pause_or_camera_cannot_generate_an_observed_plan() {
        for alter in [
            (|s: &mut Value| s["queue_sha256"] = json!("wrong")) as fn(&mut Value),
            |s| s["row"] = json!(4),
            |s| s["requested"]["mode"] = json!("player"),
            |s| s["arrived"]["tick"] = json!(2000),
            |s| s["arrived"]["engine"] = json!(6000),
            |s| s["arrived"]["pose"] = Value::Null,
            |s| {
                s["arrived"]["pose"] =
                    json!("setpos 2.050000 4.000000 7.000000;setang 1.000000 5.000000 0.000000")
            },
        ] {
            let (plan, q, mut s) = fixture();
            alter(&mut s);
            assert!(recorded_plan(plan, &q, &[s]).is_err());
        }
        let (plan, q, s) = fixture();
        assert!(recorded_plan(plan, &q, &[s.clone(), s]).is_err());
        let (plan, q, _) = fixture();
        assert!(recorded_plan(plan, &q, &[]).is_err());
    }
}
