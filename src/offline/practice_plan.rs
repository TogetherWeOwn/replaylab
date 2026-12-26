//! Match a local practice recording against the server's 64 Hz player audit before drawing.
use super::{
    capture::{check_entries, digest},
    document,
    ffi::*,
    files,
    plan::{Shot, Subject, vector},
    player::{Player, WARMUP},
    recording::Recording,
};
use crate::{
    client_receipt::{Audit, Player as Pawn, Row},
    install::{identity, sha},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
pub(super) const RATE: u32 = 64;
pub(super) const BEGIN: u32 = 4 * RATE;
pub(super) const SOURCE: &str = "valve_local_practice";
const PROFILES: [(&str, &str); 2] = [
    (
        "citadel_local_botmatch",
        "0389f09fbeb1c152a34f1c2875017a4c690d144c66e41d8d2c189aed90d9aa3c",
    ),
    (
        "citadel_botmatch_6v6_spectator",
        "7118d7b4a8e0181f2d73a26a40503dc3921769306943510a9e4c91d8b75cd082",
    ),
];
pub(super) const UNAVAILABLE: [&str; 2] = ["citadel_bot_attack_enemies", "citadel_pre_match_wait"];
pub(super) const LOCAL: [&str; 7] = [
    "sv_matchmaking_enabled",
    "tv_citadel_auto_record",
    "tv_enable",
    "tv_broadcast",
    "citadel_send_gc_match_info_s",
    "citadel_upload_replay_enabled",
    "spec_replay_enable",
];
pub(super) const CAPTURE: [(&str, i32); 4] = [
    ("tv_enable_delta_frames", 0),
    ("tv_transmitall", 1),
    ("tv_record_immediate", 1),
    ("tv_snapshotrate", 64),
];

pub(super) fn profile(game: &Path) -> Result<BTreeMap<String, i32>> {
    let mut settings = BTreeMap::new();
    for (name, hash) in PROFILES {
        let text = fs::read_to_string(game.join("citadel/cfg").join(format!("{name}.cfg")))?;
        ensure!(
            text.is_ascii() && digest(text.as_bytes()) == hash,
            "Review changed practice profile {name}"
        );
        for row in text.lines() {
            let mut fields = row.split("//").next().unwrap().split_whitespace();
            let Some(key) = fields.next() else { continue };
            let value = fields.next().context("Missing practice setting")?.parse()?;
            ensure!(
                fields.next().is_none()
                    && settings
                        .insert(key.to_owned(), value)
                        .is_none_or(|v| v == value),
                "Conflicting practice setting"
            );
        }
    }
    ensure!(
        LOCAL.iter().all(|k| settings.get(*k) == Some(&0))
            && settings.get("citadel_spawn_practice_bots_count") == Some(&6),
        "Expected a local six-on-six profile"
    );
    Ok(settings)
}
pub(super) fn build_identity(game: &Path) -> Result<Value> {
    let (active, mut source) = identity()?;
    ensure!(
        active.canonicalize()? == game.join("citadel").canonicalize()?,
        "Use the installed Steam game"
    );
    let info = fs::read_to_string(active.join("steam.inf"))?;
    let fields = info
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect::<BTreeMap<_, _>>();
    let ver = source.client.to_string();
    ensure!(
        source.client > 0
            && fields.get("ServerVersion") == Some(&ver.as_str())
            && fields.get("ClientVersion") == Some(&ver.as_str())
            && fields.get("appID") == Some(&"1422450"),
        "Mismatched server and client"
    );
    source.hashes.remove("extractor");
    Ok(
        json!({"build":source.build,"version":source.client,"packages":source.hashes,"profiles":{"client_modules.json":digest(files::PROFILES),"profile.json":digest(files::CORE)}}),
    )
}
pub(super) fn profiles() -> Value {
    json!(BTreeMap::from(PROFILES))
}
pub(super) fn capture_options() -> Value {
    json!(BTreeMap::from(CAPTURE))
}

pub(super) struct Practice {
    pub engine: Value,
    pub audit: Audit,
    pub audit_hash: String,
    pub receipt_hash: String,
    pub last: u32,
}
impl Pawn {
    pub(super) fn xyz(&self) -> [f64; 3] {
        self.origin.map(f64::from)
    }
    pub(super) fn standing(&self) -> bool {
        self.alive && self.model_loaded
    }
    pub(super) fn matches(&self, other: &Self) -> bool {
        (self.entity, self.serial, self.hero_id, self.team)
            == (other.entity, other.serial, other.hero_id, other.team)
    }
    pub(super) fn subject(&self) -> Subject {
        Subject {
            entity: self.entity,
            serial: self.serial & 1023,
            origin: self.xyz(),
            event: None,
        }
    }
}
pub(super) fn validate(audit: &Audit, seconds: u32) -> Result<u32> {
    ensure!(
        (8..=300).contains(&seconds),
        "Practice must be between 8 and 300 seconds"
    );
    let last = seconds * RATE;
    ensure!(
        audit.tick_zero > 0
            && audit.tick_zero.checked_add(last).is_some()
            && audit.samples.len() == (last - BEGIN + 1) as usize,
        "Missing practice ticks"
    );
    for (tick, row) in (BEGIN..=last).zip(&audit.samples) {
        ensure!(
            row.tick == tick && row.server_tick == tick + audit.tick_zero,
            "Out-of-order player sample"
        );
        let mut ids = BTreeSet::new();
        let mut amber = 0;
        for a in &row.players {
            ensure!(
                (1..16384).contains(&a.entity)
                    && ids.insert(a.entity)
                    && a.serial < 1 << 17
                    && a.hero_id > 0
                    && a.origin.iter().all(|v| v.abs() <= 65536.)
                    && matches!(a.team, 2 | 3),
                "Invalid practice player on tick {tick}"
            );
            amber += usize::from(a.team == 2);
        }
        ensure!(amber == 6, "Unexpected team sizes");
    }
    Ok(last)
}
impl Practice {
    pub fn load(dir: &Path, game: &Path, expected: Option<u32>) -> Result<Self> {
        let names = ["match.json", "practice.dem", "audit.json"];
        check_entries(dir, names.map(str::to_owned))?;
        for file in names {
            let info = dir.join(file).metadata()?;
            ensure!(
                info.is_file() && (1..1 << 29).contains(&info.len()),
                "Unexpected practice file"
            );
        }
        let receipt = dir.join("match.json");
        let audit_path = dir.join("audit.json");
        let doc = document(&receipt)?;
        let seconds = serde_json::from_value::<u32>(doc["seconds"].clone())?;
        let installed = files::Installed::verify(game, true)?;
        let engine = build_identity(game)?;
        ensure!(
            expected.is_none_or(|s| s == seconds)
                && doc["schema"] == 1
                && doc["source"] == SOURCE
                && doc["labels_produced"] == false
                && doc["map"] == "dl_midtown"
                && doc["tick_rate"] == RATE
                && doc["profiles"] == profiles()
                && doc["recording_options"] == capture_options()
                && doc["unavailable"] == json!(UNAVAILABLE)
                && doc["endpoint_checks"]
                    .as_u64()
                    .is_some_and(|n| n >= seconds.into())
                && doc["loaded_modules"] == json!(installed.hashes)
                && doc["engine"] == engine
                && doc["settings"] == json!(profile(game)?),
            "Invalid source or changed game files"
        );
        let audit_hash = sha(&audit_path)?;
        let recording = sha(&dir.join("practice.dem"))?;
        ensure!(
            doc["replay_sha256"] == recording && doc["audit_sha256"] == audit_hash,
            "Practice recording or audit has changed"
        );
        let audit: Audit = serde_json::from_value(document(&audit_path)?)?;
        let last = validate(&audit, seconds)?;
        ensure!(
            audit.replay_sha256 == recording
                && doc["tick_zero"] == audit.tick_zero
                && doc["packets"] == last,
            "Practice clocks or files disagree"
        );
        Ok(Self {
            engine,
            audit,
            audit_hash,
            receipt_hash: sha(&receipt)?,
            last,
        })
    }
    pub fn sample(&self, tick: u32) -> Result<&Row> {
        ensure!(
            (BEGIN..=self.last).contains(&tick),
            "Missing playback reference tick"
        );
        Ok(&self.audit.samples[(tick - BEGIN) as usize])
    }
    pub fn ready(&self, tick: u32) -> Result<BTreeMap<u16, &Pawn>> {
        ensure!(
            (BEGIN + WARMUP..self.last).contains(&tick),
            "Use a recorded tick with lead-in and a following packet"
        );
        let previous = &self.sample(tick - WARMUP)?.players;
        Ok(self
            .sample(tick)?
            .players
            .iter()
            .filter(|p| p.standing() && previous.iter().any(|a| a.standing() && p.matches(a)))
            .map(|p| (p.entity, p))
            .collect())
    }
    pub fn request(
        &self,
        tick: u32,
        players: Option<[u16; 2]>,
        pose: Option<[f64; 5]>,
    ) -> Result<Shot> {
        let choices = self.ready(tick)?;
        let ids = match players {
            Some(pair) => pair,
            None => {
                let mut best = None;
                let mut gap = f64::INFINITY;
                for (&i, a) in &choices {
                    for (&j, b) in choices.range((i + 1)..) {
                        let current = distance(a.xyz(), b.xyz());
                        if current >= 64. && current < gap {
                            gap = current;
                            best = Some([i, j]);
                        }
                    }
                }
                best.context("No distinct pair of standing players")?
            }
        };
        ensure!(
            ids[0] != ids[1] && ids.iter().all(|id| choices.contains_key(id)),
            "Unavailable practice subjects"
        );
        let [a, b] = ids.map(|id| choices[&id].subject());
        let [x, y, z, pitch, yaw] = pose.unwrap_or_else(|| pair_camera(a.origin, b.origin));
        ensure!(
            [x, y, z].iter().all(|n| n.abs() <= 65536.)
                && [x, y, z] != [0.; 3]
                && pitch.abs() <= 89.
                && yaw.abs() <= 360.,
            "Unsupported practice camera"
        );
        let recording = &self.audit.replay_sha256;
        Ok(Shot {
            match_id: None,
            view: None,
            tick,
            engine_tick: self.audit.tick_zero + tick,
            pose: [x, y, z, pitch, yaw, 0.],
            hero: a,
            unit: b,
            original: recording.clone(),
            recording: recording.clone(),
            version: serde_json::from_value(self.engine["version"].clone())?,
            build: serde_json::from_value(self.engine["build"].clone())?,
        })
    }
    pub fn recording(&self, path: &Path, shot: &Shot) -> Result<Recording> {
        let r = Recording::inspect(path, shot, None, Some(self.audit.tick_zero))?;
        ensure!(
            r.last_tick == self.last && r.level == "dl_midtown",
            "Incomplete local match"
        );
        Ok(r)
    }
    pub fn verify_players(&self, p: &Player) -> Result<()> {
        let row = self.sample(p.relative())?;
        ensure!(p.tick() == row.server_tick, "Wrong server tick");
        let mut seen = BTreeSet::new();
        for i in p.members()?.indices() {
            let e = p.entity(i)?;
            if e.label != b"player" {
                continue;
            }
            let pawn = row
                .players
                .iter()
                .find(|pawn| pawn.entity == i)
                .context("Unexpected player")?;
            let sub = pawn.subject();
            let actor = p.actor(&sub, false)?.1;
            ensure!(
                seen.insert(i)
                    && e.serial == sub.serial
                    && read::<u32>(e.obj + 0x1640) == pawn.hero_id
                    && byte(e.obj + 0x3ef) == pawn.team
                    && vector::<3>(&actor["scene_origin"])? == sub.origin,
                "Recorded server and player disagree"
            );
        }
        ensure!(seen.len() == 12, "Missing player on playback");
        Ok(())
    }
    pub fn summary(&self, shot: &Shot, frame: &Value) -> Result<Value> {
        let views = frame["subjects"]
            .as_array()
            .filter(|v| v.len() == 2)
            .context("Expected two players")?;
        let mut matches = Vec::new();
        for (v, s) in views.iter().zip([&shot.hero, &shot.unit]) {
            let xyz = vector::<3>(&v["scene_origin"])?;
            let mut ticks = vec![];
            for t in shot.tick - WARMUP..=shot.tick {
                if self.sample(t)?.players.iter().any(|p| {
                    p.entity == s.entity && (p.serial & 1023) == s.serial && p.xyz() == xyz
                }) {
                    ticks.push(t);
                }
            }
            matches.push(json!({"entity":s.entity,"matching_origin_ticks":ticks}));
        }
        Ok(
            json!({"scene_position_checks":matches,"source":SOURCE,"receipt_sha256":self.receipt_hash,"audit_sha256":self.audit_hash,"checked_before_draw_tick":shot.tick-WARMUP,"checked_server_tick":shot.engine_tick-WARMUP,"verified_players":12}),
        )
    }
}
pub(super) fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2])
}
pub(super) fn pair_camera(a: [f64; 3], b: [f64; 3]) -> [f64; 5] {
    let mid: [f64; 3] = std::array::from_fn(|i| (a[i] + b[i]) * 0.5);
    let yaw = (b[1] - a[1]).atan2(b[0] - a[0]) + std::f64::consts::FRAC_PI_2;
    let length = 230f64.max(distance(a, b) * 0.93);
    [
        mid[0] - length * yaw.cos(),
        mid[1] - length * yaw.sin(),
        mid[2] + 108.,
        64f64.atan2(length).to_degrees(),
        yaw.to_degrees(),
    ]
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct CameraSet {
    pub tick: u32,
    pub(super) views: Vec<ManualView>,
    pub receipt: String,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct ManualView {
    pub pair: [u16; 2],
    pub pose: [f64; 5],
}
impl From<&Shot> for ManualView {
    fn from(shot: &Shot) -> Self {
        Self {
            pair: [shot.hero.entity, shot.unit.entity],
            pose: std::array::from_fn(|i| shot.pose[i]),
        }
    }
}
impl CameraSet {
    pub(super) fn load(
        &self,
        req: &super::Request,
        measure: bool,
    ) -> Result<(Practice, Vec<Shot>)> {
        ensure!(
            self.tick == req.view
                && !self.views.is_empty()
                && (self.views.len() == 1 || measure)
                && req.also.is_empty()
                && req.rewrite.is_none()
                && req.demo == req.plan.join("practice.dem"),
            "Expected local cameras for one original practice match"
        );
        let p = Practice::load(&req.plan, &req.game, None)?;
        ensure!(p.receipt_hash == self.receipt, "Practice source changed");
        let shots = self
            .views
            .iter()
            .map(|view| p.request(self.tick, Some(view.pair), Some(view.pose)))
            .collect::<Result<Vec<_>>>()?;
        Ok((p, shots))
    }
}
#[cfg(test)]
mod tests {
    use super::super::angles::{Side, ranked, select, turn};
    use super::*;
    fn match_data() -> Practice {
        let last = 8 * RATE;
        let players = std::array::from_fn(|i| Pawn {
            entity: 201 + i as u16,
            serial: 4 + i as u32,
            hero_id: i as u32 + 1,
            team: 2 + (i % 2) as u8,
            origin: [100. + i as f32 * 310., -480., 88.],
            alive: true,
            model_loaded: true,
        });
        let samples = (BEGIN..=last)
            .map(|tick| Row {
                tick,
                server_tick: tick + 100,
                players: players.clone(),
            })
            .collect();
        Practice {
            engine: json!({"version":6965,"build":27678042}),
            audit: Audit {
                tick_zero: 100,
                samples,
                replay_sha256: "6".repeat(64),
            },
            audit_hash: "5".repeat(64),
            receipt_hash: "4".repeat(64),
            last,
        }
    }
    #[test]
    fn a_complete_second_requires_every_server_sample_and_both_teams() -> Result<()> {
        let p = match_data();
        assert_eq!(validate(&p.audit, 8)?, 512);
        assert!(validate(&p.audit, 9).is_err());
        let mut a = p.audit.clone();
        a.samples.remove(10);
        assert!(validate(&a, 8).is_err());
        let mut a = p.audit.clone();
        a.samples[0].players[1].team = 2;
        assert!(validate(&a, 8).is_err());
        let mut a = p.audit.clone();
        a.samples[0].server_tick += 1;
        assert!(validate(&a, 8).is_err());
        let mut a = p.audit;
        a.samples[40].players[4].entity = 201;
        assert!(validate(&a, 8).is_err());
        Ok(())
    }
    #[test]
    fn a_reused_slot_with_matching_low_serial_bits_is_ineligible() {
        let mut p = match_data();
        let pair = Some([201, 202]);
        assert!(p.request(264, pair, None).is_ok());
        p.audit.samples[8].players[1].serial += 1024;
        assert!(p.request(264, pair, None).is_err());
        p.audit.samples[8].players[1].serial -= 1024;
        p.audit.samples[0].players[1].alive = false;
        assert!(p.request(264, pair, None).is_err());
        p.audit.samples[0].players[1].alive = true;
        p.audit.samples[8].players[1].model_loaded = false;
        assert!(p.request(264, pair, None).is_err());
    }
    #[test]
    fn manual_cameras_cannot_snap_to_a_different_pair_or_tick() {
        let p = match_data();
        for ids in [[201, 201], [202, 999]] {
            assert!(p.request(320, Some(ids), None).is_err())
        }
        for tick in [263, 512, 513] {
            assert!(p.request(tick, None, None).is_err())
        }
        for cam in [
            [0.; 5],
            [1., 2., 3., 91., 0.],
            [1., 2., 3., 0., 361.],
            [1., 2., f64::NAN, 0., 0.],
        ] {
            assert!(p.request(320, None, Some(cam)).is_err());
        }
    }
    #[test]
    fn fixed_and_moving_players_keep_distinct_tick_evidence() -> Result<()> {
        let mut p = match_data();
        p.audit.samples[8].players[1].origin[2] = 89.;
        let shot = p.request(264, Some([201, 202]), None)?;
        let frame = json!({"subjects":[{"scene_origin":shot.hero.origin},{"scene_origin":shot.unit.origin}]});
        let checks = p.summary(&shot, &frame)?;
        assert_eq!(
            checks["scene_position_checks"][0]["matching_origin_ticks"],
            json!((256..=264).collect::<Vec<_>>())
        );
        assert_eq!(
            checks["scene_position_checks"][1]["matching_origin_ticks"],
            json!([264])
        );
        Ok(())
    }
    #[test]
    fn deterministic_rank_keeps_the_pair_and_tick_on_reverse() -> Result<()> {
        let p = match_data();
        let list = select(&p, 3)?;
        assert_eq!(list.len(), 3);
        assert_eq!(select(&p, 3)?, list);
        let both = ranked(&p, 2, Side::Both, 0.)?;
        assert_eq!(list[1], both[0]);
        assert_eq!(both[0].hero, both[1].hero);
        assert_eq!(both[0].unit, both[1].unit);
        assert_eq!(both[0].tick, both[1].tick);
        assert!((turn(both[0].pose[4] - both[1].pose[4], 360.).abs() - 180.).abs() < 1e-8);
        assert_eq!(ranked(&p, 2, Side::Reverse, 0.)?, both[1..]);
        assert!(ranked(&p, 0, Side::Both, 0.).is_err());
        Ok(())
    }
}
