use super::document;
use crate::{
    client_receipt::valid_hash,
    install::{PACKAGES, Source, sha},
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub(super) struct Subject {
    pub entity: u16,
    pub serial: u32,
    pub origin: [f64; 3],
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub event: Option<Event>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub(super) struct Event {
    pub identity: String,
    pub tick: u32,
    pub engine_tick: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seek_tick: Option<u32>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub(super) struct Shot {
    #[serde(rename = "match")]
    pub match_id: Option<u32>,
    pub view: Option<u32>,
    pub tick: u32,
    pub engine_tick: u32,
    pub pose: [f64; 6],
    pub hero: Subject,
    pub unit: Subject,
    pub original: String,
    pub recording: String,
    pub version: u32,
    pub build: u64,
}

impl Shot {
    pub fn lead(&self) -> u32 {
        self.unit
            .event
            .as_ref()
            .and_then(|event| event.seek_tick)
            .map_or(super::player::WARMUP, |start| self.tick - start)
    }
}

pub(crate) fn prepare_orbs(plan: &mut Value, diagnostic: bool) -> Result<()> {
    let profile = &plan["source"];
    if profile["build"] != 27678042 || profile["client"] != 6965 {
        ensure!(!diagnostic, "Unverified orb playback profile");
        return Ok(());
    }
    plan["orb_history"] = json!(1);
    plan["orb_diagnostic"] = json!(diagnostic);
    for row in plan["rows"].as_array().context("Missing event rows")? {
        orb_seek(plan, row)?;
    }
    Ok(())
}

pub(crate) fn orb_seek(plan: &Value, row: &Value) -> Result<Option<u32>> {
    let Some(mode) = plan.get("orb_history") else {
        return Ok(None);
    };
    let tick = natural(&row["tick"])?;
    let engine = natural(&row["engine"])?;
    let launch = &row["event"]["launch"];
    let first = natural(&launch["first_net"])?;
    let last = natural(&launch["last_net"])?;
    let latest = natural(&row["pre_roll"])?;
    let start = tick
        .checked_sub(crate::sequence::SEEK_LEAD)
        .context("Short orb recording")?;
    ensure!(
        mode == 1
            && matches!(row["identity"].as_str(), Some("orb_window" | "orb_closed"))
            && launch["entity"] == row["target"]
            && launch["serial"] == row["serial"]
            && engine >= tick
            && last >= engine + 3
            && start > 1
            && start <= latest
            && crate::plan::events::orb_pre_roll(tick, engine, first) == Some(latest),
        "Invalid orb playback history"
    );
    Ok(Some(start))
}

pub(super) fn vector<const N: usize>(v: &Value) -> Result<[f64; N]> {
    let a = v
        .as_array()
        .filter(|a| a.len() == N)
        .context("Bad vector size")?;
    let mut result = [0.; N];
    for (out, x) in result.iter_mut().zip(a) {
        *out = x
            .as_f64()
            .filter(|n| n.is_finite() && n.abs() <= 65536.)
            .context("Bad vector component")?;
    }
    Ok(result)
}
pub(super) fn natural(v: &Value) -> Result<u32> {
    v.as_u64()
        .filter(|n| *n < 1 << 31)
        .map(|n| n as u32)
        .context("Expected a non-negative 31-bit integer")
}
pub(super) fn confirm_pose(camera: &[f64; 7], pose: &[f64; 6]) -> Result<()> {
    let distance = camera[..3]
        .iter()
        .zip(pose)
        .map(|(x, y)| (x - y).powi(2))
        .sum::<f64>();
    ensure!(
        camera.iter().all(|n| n.is_finite())
            && camera[6] > 0.
            && camera[6] < 179.
            && camera[..3].iter().any(|n| *n != 0.)
            && distance < 0.03 * 0.03
            && (3..6).all(|i| ((camera[i] - pose[i] + 180.).rem_euclid(360.) - 180.).abs() < 0.05),
        "Camera {camera:?} differs from requested pose {pose:?}"
    );
    Ok(())
}

pub(super) struct Study {
    source: Value,
    views: Option<Value>,
    recording: String,
    original: String,
    profile: Source,
}
impl Study {
    pub fn open(plan: &Path, game: &Path, demo: &Path, rewrite: Option<&Value>) -> Result<Self> {
        let events = plan.join("event-plan.json");
        let (source, views) = if events.try_exists()? {
            let v = document(&events)?;
            ensure!(
                v["status"] == "studio_event_review" && v["rows"].is_array() && rewrite.is_none(),
                "Invalid event plan"
            );
            (v, None)
        } else {
            let views = document(&plan.join("views.json"))?;
            let motion = document(&plan.join("motion.json"))?;
            ensure!(
                motion["frame"] == "native"
                    && motion["schema"] == 12
                    && views.is_array()
                    && motion["cameras"].is_array()
                    && views.as_array().unwrap().len()
                        == motion["cameras"].as_array().unwrap().len(),
                "Expected a native camera study"
            );
            (motion, Some(views))
        };
        ensure!(
            source["labels_produced"] == 0 && natural(&source["match_id"])? > 0,
            "Unexpected study or match ID"
        );
        let profile: Source = serde_json::from_value(source["source"].clone())?;
        ensure!(
            profile.revision == 1 && profile.client < 1 << 31 && profile.build < 1 << 31,
            "Unknown source profile"
        );
        for name in PACKAGES {
            ensure!(
                profile.hashes.get(name) == Some(&sha(&game.join("citadel").join(name))?),
                "Regenerate the study for {name}"
            );
        }
        let recording = sha(demo)?;
        let original = source["demo"]
            .as_str()
            .filter(|h| valid_hash(h))
            .context("Invalid source recording hash")?
            .to_owned();
        if let Some(audit) = rewrite {
            ensure!(
                audit["source_sha256"] == original && audit["output_sha256"] == recording,
                "Unrelated rewrite receipt"
            );
        } else {
            ensure!(recording == original, "The study belongs to another replay");
        }
        Ok(Self {
            source,
            views,
            recording,
            original,
            profile,
        })
    }

    pub fn shot(&self, view: u32) -> Result<Shot> {
        let i = view as usize;
        let s = &self.source;
        let (row, snapshots, pose, hero, unit) = if let Some(views) = &self.views {
            let row = views.get(i).context("Camera index outside study")?;
            ensure!(
                s["cameras"][i]
                    == json!({"tick":row["tick"],"engine":row["engine"],"pose":row["pose"]}),
                "Camera changed"
            );
            (
                row,
                &s["snapshots"],
                vector(&row["pose"])?,
                row["hero"].clone(),
                row["unit"].clone(),
            )
        } else {
            let row = s["rows"]
                .get(i)
                .context("Camera index outside event plan")?;
            let frames = &row["event"]["snapshots"];
            ensure!(
                frames.as_array().is_some_and(|p| p.len() == 2)
                    && matches!(
                        row["identity"].as_str(),
                        Some("orb_window" | "orb_closed" | "deadhead")
                    )
                    && row["mode"] == "fly"
                    && row["clear"] == 15
                    && ["mask", "foreground", "other_candidates"]
                        .iter()
                        .all(|k| row[k] == 0)
                    && row["target"] == frames[1]["entity"]
                    && row["serial"] == frames[1]["serial"],
                "Invalid event target"
            );
            let [x, y, z] = vector(&row["position"])?;
            let [pitch, yaw] = vector(&row["angles"])?;
            let pair = |j: usize| json!([frames[j]["entity"], frames[j]["serial"]]);
            (row, frames, [x, y, z, pitch, yaw, 0.], pair(0), pair(1))
        };
        let tick = natural(&row["tick"])?;
        let net = natural(&row["engine"])?;
        ensure!(tick > 9 && net >= tick, "Invalid replay clocks");
        ensure!(
            pose[..3].iter().any(|&v| v != 0.)
                && pose[3].abs() <= 89.
                && pose[4].abs() <= 360.
                && pose[5] == 0.,
            "Unsupported free camera"
        );
        let snapshots = snapshots.as_array().context("Missing subjects")?;
        let subject = |pair: Value| -> Result<Subject> {
            let (entity, serial): (u16, u32) = serde_json::from_value(pair)?;
            ensure!(
                (1..16384).contains(&entity) && serial < 131072,
                "Bad entity identity"
            );
            let mut matching = snapshots
                .iter()
                .filter(|v| v["tick"] == tick && v["entity"] == entity);
            let one = matching.next().context("Missing entity at tick")?;
            ensure!(
                matching.next().is_none() && one["net"] == net && one["serial"] == serial,
                "Wrong entity, serial or tick"
            );
            Ok(Subject {
                entity,
                serial,
                origin: vector(&one["origin"])?,
                event: None,
            })
        };
        let hero = subject(hero)?;
        let mut unit = subject(unit)?;
        ensure!(
            hero.entity != unit.entity,
            "Hero and unit share an identity"
        );
        if self.views.is_none() {
            unit.event = Some(Event {
                identity: row["identity"].as_str().unwrap().to_owned(),
                tick,
                engine_tick: net,
                seek_tick: orb_seek(s, row)?,
            });
        }
        Ok(Shot {
            match_id: Some(natural(&s["match_id"])?),
            view: Some(view),
            tick,
            engine_tick: net,
            pose,
            hero,
            unit,
            original: self.original.clone(),
            recording: self.recording.clone(),
            version: self.profile.client,
            build: self.profile.build,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn study() -> Study {
        let subject =
            |entity| json!({"entity":entity,"serial":7,"tick":3000,"net":5000,"origin":[3,4,5]});
        Study {
            source: json!({"match_id":1, "rows":[{
                "mode":"fly","identity":"orb_window","clear":15,"mask":0,"foreground":0,
                "other_candidates":0, "position":[1,2,3], "angles":[1,2], "target":2,"serial":7,
                "tick":3000, "engine":5000, "pre_roll":2872,
                "event":{"launch":{"entity":2,"serial":7,"first_net":4952,"last_net":5005},
                         "snapshots":[subject(1),subject(2)]}
            }]}),
            views: None,
            recording: "a".repeat(64),
            original: "a".repeat(64),
            profile: Source {
                build: 27678042,
                client: 6965,
                hashes: Default::default(),
                revision: 1,
            },
        }
    }

    #[test]
    fn new_orb_batches_replay_both_phases_from_before_launch_without_changing_old_plans()
    -> Result<()> {
        let mut plan = study();
        let short = plan.shot(0)?;
        assert_eq!(short.lead(), 8);
        assert!(json!(short)["unit"].get("seek_tick").is_none());
        plan.source["source"] = json!(plan.profile);
        prepare_orbs(&mut plan.source, false)?;
        assert_eq!(plan.source["orb_diagnostic"], false);
        for id in ["orb_window", "orb_closed"] {
            plan.source["rows"][0]["identity"] = json!(id);
            let long = plan.shot(0)?;
            assert_eq!(long.lead(), 275);
            assert_eq!(json!(long)["unit"]["seek_tick"], 2725);
            assert_eq!(long.pose, short.pose);
            assert_eq!(long.tick, short.tick);
        }
        prepare_orbs(&mut plan.source, true)?;
        assert_eq!(plan.source["orb_diagnostic"], true);
        assert_eq!(plan.shot(0)?.lead(), 275);
        Ok(())
    }

    #[test]
    fn other_builds_keep_the_short_seek_and_cannot_request_the_orb_diagnostic() -> Result<()> {
        for profile in [
            json!({"build":27678042,"client":6964}),
            json!({"build":27678041,"client":6965}),
        ] {
            let mut plan = study();
            plan.source["source"] = profile;
            prepare_orbs(&mut plan.source, false)?;
            assert_eq!(plan.shot(0)?.lead(), 8);
            assert!(prepare_orbs(&mut plan.source, true).is_err());
        }
        Ok(())
    }

    #[test]
    fn orb_history_rejects_reused_slots_stale_clocks_and_non_orbs() {
        for (path, value) in [
            ("/orb_history", json!(true)),
            ("/rows/0/identity", json!("deadhead")),
            ("/rows/0/pre_roll", json!(2871)),
            ("/rows/0/event/launch/serial", json!(8)),
            ("/rows/0/event/launch/entity", json!(3)),
            ("/rows/0/event/launch/first_net", json!(5001)),
            ("/rows/0/event/launch/last_net", json!(5002)),
            ("/rows/0/event/launch/first_net", json!(4700)),
        ] {
            let mut plan = study();
            plan.source["orb_history"] = json!(1);
            *plan.source.pointer_mut(path).unwrap() = value;
            assert!(plan.shot(0).is_err(), "{path}");
        }
    }
}
