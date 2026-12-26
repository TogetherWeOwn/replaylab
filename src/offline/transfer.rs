//! Transfer spectator angles to verified local matches without publishing labels.
use super::{
    angles::turn,
    capture::save,
    document,
    plan::{confirm_pose, vector},
    player::WARMUP,
    practice::{destination, game_path},
    practice_plan::{BEGIN, Practice, RATE, distance},
    tracks::Hero,
};
use crate::{client_receipt::Player, install::sha, replay::hero_tracks::practice_aim};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    num::NonZeroU32,
    path::{Path, PathBuf},
};
#[derive(clap::Args)]
pub(crate) struct PracticeCameras {
    /// Local practice folder with a server audit and recording.
    practice: PathBuf,
    /// Map folder generated with hero-heatmap --captures.
    map: PathBuf,
    /// New review directory outside the game and input folders.
    out: PathBuf,
    /// Capture this one-based rank twice and compare visibility.
    #[arg(long)]
    render: Option<NonZeroU32>,
}

#[derive(Deserialize, Clone)]
struct Measured {
    #[serde(rename = "match")]
    mid: u32,
    client: u32,
    hero: u32,
    tick: u32,
    entity: u16,
    origin: [f64; 3],
    eye: [f64; 2],
    camera: [f64; 7],
}
struct Sample {
    data: Measured,
    raw: Value,
}
#[derive(Serialize)]
struct Candidate<'a> {
    tick: u32,
    players: [u16; 2],
    eye: [f64; 2],
    pose: [f64; 5],
    reference: &'a Value,
    score: f64,
}
fn references(dist: Value, version: u32) -> Result<BTreeMap<u32, Vec<Sample>>> {
    let matches = dist["matches"]
        .as_object()
        .context("Missing recorded matches")?;
    let rows = dist["examples"]
        .as_array()
        .context("No measured examples")?;
    ensure!(
        dist["schema"] == 1 && dist["source"] == "camera" && (1..=10000).contains(&rows.len()),
        "Use a measured hero-heatmap --captures distribution"
    );
    let mut groups = BTreeMap::<u32, Vec<Sample>>::new();
    for row in rows {
        let r: Measured = serde_json::from_value(row.clone())?;
        ensure!(
            r.mid > 0
                && matches.contains_key(&r.mid.to_string())
                && r.client > 0
                && r.hero > 0
                && r.tick > 0
                && (1..16384).contains(&r.entity)
                && r.origin
                    .into_iter()
                    .chain(r.camera)
                    .all(|x| x.abs() <= 65536.)
                && r.eye.into_iter().all(|x| x.abs() <= 360.),
            "Invalid measured camera"
        );
        let [x, y, z, pitch, yaw, roll, fov] = r.camera;
        let d = distance([x, y, z], r.origin);
        if r.client == version
            && roll.abs() < 0.05
            && (fov - 106.2602).abs() < 0.05
            && pitch.abs() <= 89.
            && yaw.abs() <= 360.
            && d > 0.
            && d <= 512.
        {
            groups.entry(r.hero).or_default().push(Sample {
                data: r,
                raw: row.clone(),
            });
        }
    }
    ensure!(
        !groups.is_empty(),
        "No measured cameras with compatible client, roll and field of view"
    );
    Ok(groups)
}
fn transform(r: &Measured, origin: [f64; 3], eye: [f64; 2]) -> [f64; 5] {
    let [x, y, z, pitch, yaw, _, _] = r.camera;
    let [dx, dy] = [x - r.origin[0], y - r.origin[1]];
    let a = turn(eye[1] - r.eye[1], 360.);
    let (s, c) = a.to_radians().sin_cos();
    [
        origin[0] + dx * c - dy * s,
        origin[1] + dx * s + dy * c,
        origin[2] + (z - r.origin[2]),
        turn(pitch + turn(eye[0] - r.eye[0], 360.), 360.),
        (yaw + a).rem_euclid(360.),
    ]
}

#[derive(Deserialize)]
struct Aim {
    recording: String,
    frames: Vec<Frame>,
}
#[derive(Deserialize)]
struct Frame {
    tick: u32,
    engine_tick: u32,
    heroes: Vec<Hero>,
}
fn choose<'a>(
    p: &Practice,
    aim: Aim,
    refs: &'a BTreeMap<u32, Vec<Sample>>,
) -> Result<Vec<Candidate<'a>>> {
    ensure!(
        aim.recording == p.audit.replay_sha256,
        "Aim belongs to a different match"
    );
    let mut best = BTreeMap::<u32, Candidate>::new();
    for frame in aim.frames {
        let tick = frame.tick;
        if !(BEGIN + WARMUP..p.last).contains(&tick) {
            continue;
        }
        let row = p.sample(tick)?;
        ensure!(
            row.server_tick == frame.engine_tick,
            "Mismatched practice clock"
        );
        for actor in frame.heroes {
            let Some(samples) = refs.get(&actor.hero) else {
                continue;
            };
            let pawn = row
                .players
                .iter()
                .find(|p| p.entity == actor.entity)
                .context("No practice player with this slot")?;
            ensure!(
                pawn.hero_id == actor.hero
                    && pawn.team == actor.team
                    && pawn.subject().serial == actor.serial
                    && actor.eye.iter().all(|a| a.abs() <= 360.),
                "Practice aim and server identity disagree"
            );
            if !pawn.standing() {
                continue;
            }
            for sample in samples {
                let Some(candidate) = closest(p, tick, pawn, actor.eye, sample, &row.players)
                else {
                    continue;
                };
                let second = tick / RATE;
                if best
                    .get(&second)
                    .is_none_or(|old| candidate.score < old.score)
                {
                    best.insert(second, candidate);
                }
            }
        }
    }
    let mut list = best.into_values().collect::<Vec<_>>();
    list.sort_by(|a, b| a.score.total_cmp(&b.score).then(a.tick.cmp(&b.tick)));
    Ok(list)
}
fn closest<'a>(
    p: &Practice,
    tick: u32,
    pawn: &Player,
    eye: [f64; 2],
    sample: &'a Sample,
    players: &[Player],
) -> Option<Candidate<'a>> {
    let r = &sample.data;
    let pos = pawn.xyz();
    let dist = distance(pos, r.origin);
    let dp = turn(eye[0] - r.eye[0], 360.).abs();
    let dy = turn(eye[1] - r.eye[1], 360.).abs();
    if dist > 2400. || (pos[2] - r.origin[2]).abs() > 200. || dp > 18. {
        return None;
    }
    let pose = transform(r, pos, eye);
    if pose[3].abs() > 89. {
        return None;
    }
    let mut best: Option<Candidate> = None;
    for other in players {
        if !other.alive || other.team == pawn.team {
            continue;
        }
        let [x, y, z]: [f64; 3] = std::array::from_fn(|i| other.xyz()[i] - pose[i]);
        let gap = x.hypot(y);
        let pan = turn(y.atan2(x).to_degrees() - pose[4], 360.).abs();
        let tilt = ((-z - 44.).atan2(gap).to_degrees() - pose[3]).abs();
        if pan > 40. || tilt > 24. || gap <= 180. || gap >= 1350. {
            continue;
        }
        let pair = [pawn.entity, other.entity];
        let score = dist / 512. + dp / 10. + dy / 180. + pan / 30. + tilt / 20.;
        if best.as_ref().is_none_or(|b| score < b.score)
            && p.request(tick, Some(pair), Some(pose)).is_ok()
        {
            best = Some(Candidate {
                tick,
                players: pair,
                eye,
                pose,
                reference: &sample.raw,
                score,
            });
        }
    }
    best
}

fn verify_pair(root: &Path, view: &Candidate<'_>) -> Result<Value> {
    let [x, y, z, tilt, pan] = view.pose;
    let mut digest = None;
    for k in 0..2 {
        let report = document(&root.join(format!("view-{k:03}/frame.json")))?;
        let frame = &report["frame"];
        let cam = vector::<7>(&frame["camera"])?;
        confirm_pose(&cam, &[x, y, z, tilt, pan, 0.])?;
        ensure!(
            report["labels_produced"] == false
                && frame["tick"] == view.tick
                && (cam[6]
                    - view.reference["camera"][6]
                        .as_f64()
                        .context("No measured field of view")?)
                .abs()
                    < 0.05,
            "Unexpected practice clock, labels or field of view"
        );
        let value = report["visibility_sha256"]
            .as_str()
            .context("No visibility proof")?
            .to_owned();
        ensure!(
            digest.as_ref().is_none_or(|old| old == &value),
            "Visibility evidence did not repeat"
        );
        digest = Some(value);
    }
    Ok(json!(digest))
}
impl PracticeCameras {
    pub(crate) fn run(self) -> Result<()> {
        let out = std::path::absolute(self.out)?;
        let game = game_path(None)?;
        let parent = destination(&out, &[&game, &self.practice, &self.map])?;
        let source = self.map.join("distribution.json");
        let digest = sha(&source)?;
        let p = Practice::load(&self.practice, &game, None)?;
        let refs = references(
            document(&source)?,
            serde_json::from_value(p.engine["version"].clone())?,
        )?;
        let tmp = tempfile::tempdir_in(parent)?;
        let aim = tmp.path().join("aim.json");
        practice_aim(&self.practice, &aim)?;
        let views = choose(&p, serde_json::from_reader(fs::File::open(aim)?)?, &refs)?;
        let mut record = json!({"schema":1,"source":"measured_spectator_transfer","practice_sha256":p.audit.replay_sha256,"distribution_sha256":digest,"views":views,"labels_produced":0,"use":"review_only"});
        let stage = tmp.path().join("result");
        fs::create_dir(&stage)?;
        if let Some(rank) = self.render {
            let view = views
                .get(rank.get() as usize - 1)
                .with_context(|| format!("Choose a rank from 1 to {}", views.len()))?;
            let shot = p.request(view.tick, Some(view.players), Some(view.pose))?;
            let root = stage.join("capture");
            p.job(
                game.clone(),
                self.practice.clone(),
                root.clone(),
                &[shot.clone(), shot],
            )?
            .run()?;
            record["rank"] = json!(rank);
            record["visibility_sha256"] = verify_pair(&root, view)?;
        }
        ensure!(
            sha(&source)? == digest
                && Practice::load(&self.practice, &game, None)?.receipt_hash == p.receipt_hash,
            "Practice or camera evidence changed"
        );
        save(&stage.join("plan.json"), &record)?;
        ensure!(!out.try_exists()?, "Output already exists");
        fs::rename(&stage, &out)?;
        println!(
            "{}",
            json!({"candidates":views.len(),"rendered_rank":self.render,"plan":out.join("plan.json")})
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn map() -> Value {
        json!({"schema":1,"source":"camera","matches":{"19":5},"examples":[{"match":19,"client":3,"tick":40,"hero":5,"entity":20,"origin":[5,7,9],"eye":[0,357],"camera":[-95,7,69,2,357,0,106.2602]}]})
    }
    #[test]
    fn moving_a_measured_camera_respects_wrapping_and_height() -> Result<()> {
        let r = references(map(), 3)?;
        let p = transform(&r[&5][0].data, [100., 50., 20.], [4., 87.]);
        for (v, t) in p.into_iter().zip([100., -50., 80., 6., 87.]) {
            assert!((v - t).abs() < 0.00001)
        }
        Ok(())
    }
    #[test]
    fn incompatible_inputs_cannot_supply_a_camera() {
        assert!(references(map(), 2).is_err());
        let mut data = map();
        data["source"] = json!("eye");
        assert!(references(data, 3).is_err());
        let mut data = map();
        data["examples"][0]["camera"][6] = json!(90.);
        assert!(references(data, 3).is_err());
        let mut data = map();
        data["examples"][0]["match"] = json!(7);
        assert!(references(data, 3).is_err());
    }
}
