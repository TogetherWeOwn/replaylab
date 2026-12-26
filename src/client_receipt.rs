use crate::render_filter::{self, Filter, Hits, Item};
use crate::{
    client_depth::{Pass, check_timeline},
    install::{self, sha},
    read,
    replay::{self, rear_camps::Demo},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Clone, Deserialize, Serialize, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Actor {
    pub entity: u16,
    pub serial: u32,
    pub kind: String,
    pub team: u8,
    pub hero: Option<u32>,
    pub token: Option<u32>,
    pub model: Option<String>,
    pub origin: [f32; 3],
    pub drawable: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rendered {
    pub classes: Vec<String>,
    pub excluded: Vec<u16>,
    #[serde(default)]
    pub states: Hits,
    #[serde(default)]
    pub items: Vec<Item>,
}

impl Rendered {
    pub fn check_items(&self, filter: &Filter<'_>, actors: &[u16]) -> Result<()> {
        ensure!(
            self.items.windows(2).all(|p| p[0].entity < p[1].entity)
                && self.items.iter().all(|m| m.entity < 16384
                    && m.serial < 131072
                    && !actors.contains(&m.entity)
                    && render_filter::item_kind(&m.kind)
                    && m.excluded == (m.drawable && !filter.item(m, &self.states))),
            "Changed item selection"
        );
        ensure!(
            self.states.iter().all(|(&id, hit)| id < 16384
                && hit.serial < 131072
                && self.classes.contains(&hit.key)
                && (hit
                    .key
                    .starts_with(&format!("{}__", crate::replay_types::type_key(&hit.class)))
                    || hit.class == "CItemXP"
                        && matches!(
                            hit.key.as_str(),
                            "soul_ready" | "soul_closed" | "soul_expired"
                        ))),
            "Unknown selected state"
        );
        Ok(())
    }
    pub fn check_states(&self, path: &Path, tick: u32) -> Result<()> {
        let expected = render_filter::snapshots(path, &self.classes, [tick])?
            .remove(&tick)
            .unwrap_or_default();
        ensure!(self.states == expected, "Recorded class states changed");
        Ok(())
    }
    pub fn check(&self, actors: &[Actor], units: &crate::npc::Catalog) -> Result<()> {
        let allowed = units.render_units(&self.classes);
        ensure!(!self.classes.is_empty(), "Empty render selection");
        render_filter::check_render_keys(&self.classes)?;
        let filter = Filter::new(&self.classes, &allowed);
        self.check_items(
            &filter,
            &actors.iter().map(|a| a.entity).collect::<Vec<_>>(),
        )?;
        let omitted = actors
            .iter()
            .filter(|a| a.drawable)
            .filter(|a| !filter.actor(a, &self.states))
            .map(|a| a.entity);
        ensure!(
            omitted.eq(self.excluded.iter().copied()),
            "Recorded omissions differ from the selected classes"
        );
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ColorPatch {
    pub entity: u16,
    pub pixels: u32,
    pub bbox: [u32; 4],
}

pub(super) fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Display {
    citadel_player_glow_disabled: bool,
    citadel_trooper_glow_disabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proof {
    pub schema: u32,
    pub actors: Vec<Actor>,
    #[serde(default, deserialize_with = "present")]
    pub selection: Option<Rendered>,
    pub passes: Vec<Pass>,
    #[serde(default, deserialize_with = "present")]
    pub color_patches: Option<Vec<ColorPatch>>,
    #[serde(default, deserialize_with = "present")]
    pub glass: Option<Vec<crate::client_glass::Clip>>,
    #[serde(default, deserialize_with = "present")]
    display: Option<Display>,
}

impl Proof {
    pub(crate) fn check_color_patches(&self, width: u32, height: u32) -> Result<()> {
        ensure!(
            match &self.glass {
                Some(clips) => matches!(self.schema, 6..=9) && !clips.is_empty(),
                None => self.schema != 6,
            },
            "Glass evidence does not match the visibility version"
        );
        let patches = match (self.schema, &self.color_patches, &self.display) {
            (1 | 2, None, None) => return Ok(()),
            (3 | 4 | 6 | 7, Some(patches), None) => patches,
            (5 | 6 | 8 | 9, Some(patches), Some(display))
                if display.citadel_player_glow_disabled
                    && display.citadel_trooper_glow_disabled =>
            {
                patches
            }
            _ => anyhow::bail!("Color or display evidence does not match the visibility version"),
        };
        let mut previous = 0;
        for patch in patches {
            let [l, t, r, b] = patch.bbox;
            ensure!(
                patch.entity > previous
                    && self
                        .selection
                        .as_ref()
                        .is_none_or(|selection| !selection.excluded.contains(&patch.entity))
                    && self
                        .actors
                        .iter()
                        .any(|a| a.entity == patch.entity && a.drawable)
                    && l < r
                    && r <= width
                    && t < b
                    && b <= height
                    && ((width / 320).pow(2)..=(r - l) * (b - t)).contains(&patch.pixels),
                "Invalid color patch for entity {}",
                patch.entity
            );
            previous = patch.entity;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    entity: u16,
    serial: u32,
    origin: [f32; 3],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    #[serde(rename = "match")]
    match_id: Option<u32>,
    view: Option<u32>,
    tick: u32,
    engine_tick: u32,
    pose: [f64; 6],
    hero: Identity,
    unit: Identity,
    original: String,
    recording: String,
    version: u32,
    build: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Subject {
    entity: u16,
    serial: u32,
    #[serde(rename = "type")]
    kind: String,
    scene_origin: [f32; 3],
    packet_origin: [f32; 3],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    tick: u32,
    engine_tick: u32,
    clocks: [f64; 4],
    camera: [f64; 7],
    session_camera: [f64; 7],
    observer_mode: u8,
    entities: usize,
    identity_sha256: String,
    subjects: [Subject; 2],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    schema: u32,
    #[serde(rename = "use")]
    purpose: String,
    labels_produced: bool,
    pipeline: String,
    frame: Frame,
    index: Value,
    source: Source,
    loaded_modules: BTreeMap<String, String>,
    endpoint_checks: usize,
    client_profile: String,
    render_profile: String,
    pub width: u32,
    pub height: u32,
    pub png_sha256: String,
    pub rgba_sha256: String,
    pub visibility_sha256: String,
    pub missing_resources: Vec<String>,
    warnings: BTreeMap<String, usize>,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn valid_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}

#[derive(Deserialize)]
struct Profiles {
    common: BTreeMap<String, String>,
    variants: Vec<Variant>,
}
#[derive(Deserialize)]
struct Variant {
    hashes: BTreeMap<String, String>,
    extended_build: Option<ExtendedBuild>,
    #[serde(default)]
    archived_profiles: BTreeSet<String>,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct ExtendedBuild {
    version: u32,
    build: u64,
}
#[derive(Deserialize)]
struct Core {
    modules: BTreeMap<String, String>,
}

fn warnings_complete(counts: &BTreeMap<String, usize>, missing: &[String]) -> bool {
    if missing.len() >= 1024 || !missing.windows(2).all(|p| p[0] < p[1]) {
        return false;
    }
    let mut left = counts.clone();
    missing.iter().all(|path| {
        let Some((name, ext)) = path.rsplit_once('.') else {
            return false;
        };
        let Some(suffix) = ext.strip_suffix("_c") else {
            return false;
        };
        if name.is_empty()
            || name.len() > 212
            || name.starts_with('/')
            || name.contains('.')
            || !path.bytes().all(|v| {
                v.is_ascii_lowercase()
                    || v.is_ascii_digit()
                    || matches!(v, b'-' | b'/' | b'_' | b'.')
            })
        {
            return false;
        }
        let Some(n) = left.get_mut(&format!("missing_{suffix}")) else {
            return false;
        };
        if *n == 0 {
            return false;
        }
        *n -= 1;
        true
    })
}

const CATALOG: &[u8] = include_bytes!("../native_replay/client_modules.json");

fn bindings(files: &BTreeMap<String, String>, profile: &str) -> Result<Option<ExtendedBuild>> {
    let profiles: Profiles = serde_json::from_slice(CATALOG)?;
    let core: Core = serde_json::from_slice(include_bytes!("../native_replay/profile.json"))?;
    let mut matched = profiles.variants.into_iter().filter(|v| {
        v.hashes
            .iter()
            .all(|(name, hash)| files.get(name) == Some(hash))
    });
    let variant = matched.next().context("Unsupported client layout")?;
    ensure!(matched.next().is_none(), "Ambiguous client layout");
    ensure!(
        profile == digest(CATALOG) || variant.archived_profiles.contains(profile),
        "Wrong profile for these game libraries"
    );
    let mut allowed = variant.hashes;
    allowed.extend(profiles.common);
    allowed.extend(core.modules);
    ensure!(
        [
            "client",
            "server",
            "engine2",
            "scenesystem",
            "animationsystem",
            "particles",
            "tier0",
            "steam_api64",
            "rendersystemdx11",
            "worldrenderer",
            "filesystem_stdio",
            "materialsystem2"
        ]
        .into_iter()
        .all(|name| files.contains_key(name))
            && files
                .iter()
                .all(|(name, val)| allowed.get(name) == Some(val)),
        "Unrecognized playback modules"
    );
    Ok(variant.extended_build)
}

pub(crate) fn recorded_world(groups: &Value, match_id: Option<u32>, build: u64) -> bool {
    let Some(groups) = groups.as_array() else {
        return false;
    };
    match match_id {
        None => {
            let expected = if build == 27678042 { 7 } else { 1 };
            groups.len() == expected
                && groups[0] == "dl_midtown"
                && groups[1..].iter().all(|name| name == "maps/dl_midtown")
        }
        Some(_) => {
            (2..=4096).contains(&groups.len())
                && groups[0] == "start"
                && groups[1] == "dl_midtown"
                && groups[2..].iter().all(|name| name == "maps/dl_midtown")
        }
    }
}

impl Receipt {
    pub fn camera(&self) -> [f64; 7] {
        self.frame.camera
    }
    pub fn tick(&self) -> u32 {
        self.source.tick
    }
    pub fn recording(&self) -> &str {
        &self.source.recording
    }
    pub fn group(&self) -> String {
        self.source.match_id.map_or_else(
            || format!("practice-{}", self.source.recording),
            |id| format!("match-{id}"),
        )
    }
    pub fn check(&self, proof: &Proof, current: &install::Source) -> Result<()> {
        let f = &self.frame;
        let s = &self.source;
        ensure!(
            self.schema == 1
                && self.purpose == "review_only"
                && !self.labels_produced
                && self.pipeline == "Citadel"
                && self.render_profile == crate::engine::profile_digest()
                && s.build == current.build
                && s.version == current.client
                && s.original == s.recording
                && valid_hash(&s.original)
                && valid_hash(&f.identity_sha256)
                && matches!((self.width, self.height), (640, 360) | (1280, 720)),
            "Wrong client, resolution or recording"
        );
        let extended = bindings(&self.loaded_modules, &self.client_profile)?;
        if let Some(expected) = extended {
            ensure!(
                expected.version == s.version && expected.build == s.build,
                "Loaded libraries disagree with recording build"
            );
        }
        ensure!(
            warnings_complete(&self.warnings, &self.missing_resources),
            "Incomplete resource report"
        );
        ensure!(
            self.index["signon_packets"].as_u64().is_some_and(|n| n > 0)
                && self.index["snapshots"].as_u64().is_some_and(|n| n > 0)
                && self.index["resources"].as_u64().is_some_and(|n| n > 0)
                && self.index["abilities"].as_u64().is_some()
                && self.index["ability_sha256"]
                    .as_str()
                    .is_some_and(valid_hash),
            "Incomplete demo index"
        );
        check_timeline(proof.schema, &proof.passes, self.endpoint_checks)?;
        let rear = proof
            .actors
            .iter()
            .any(|a| !a.drawable && a.model.is_some());
        let public = matches!(proof.schema, 7 | 8);
        ensure!(
            (!rear || public) && (!public || s.match_id.is_some()),
            "Off-camera evidence requires a measured public recording"
        );
        if proof.glass.is_some() || public || proof.display.is_some() {
            ensure!(
                extended.is_some(),
                "Unverified client build for extended visibility evidence"
            );
        }
        if proof.display.is_some() {
            ensure!(
                s.match_id.is_some() == (proof.schema == 8),
                "The spectator display check requires a matching recording"
            );
        }
        ensure!(
            s.tick >= 9
                && f.tick == s.tick
                && f.engine_tick == s.engine_tick
                && f.engine_tick >= f.tick
                && f.clocks == [f64::from(f.engine_tick); 4]
                && f.observer_mode == 4
                && f.camera == f.session_camera
                && (0.0..179.0).contains(&f.camera[6])
                && f.camera[6] > 0.0
                && s.pose.iter().all(|v| v.abs() <= 65536.)
                && s.pose[5] == 0.0
                && s.pose[..3] != [0.0; 3]
                && (-89.0..=89.0).contains(&s.pose[3])
                && s.pose[4].abs() <= 360.0
                && (0..3)
                    .map(|i| (f.camera[i] - s.pose[i]).powi(2))
                    .sum::<f64>()
                    < 0.03f64.powi(2)
                && (3..6).all(
                    |i| ((f.camera[i] - s.pose[i] + 180.).rem_euclid(360.) - 180.).abs() < 0.05
                )
                && recorded_world(&self.index["groups"], s.match_id, s.build)
                && self.index["last_tick"]
                    .as_u64()
                    .is_some_and(|t| t >= u64::from(s.tick)),
            "Mismatched recording clock, map or free camera"
        );
        ensure!(
            (12..=1024).contains(&proof.actors.len())
                && (proof.actors.len()..=16384).contains(&f.entities)
                && proof
                    .actors
                    .windows(2)
                    .all(|pair| pair[0].entity < pair[1].entity)
                && proof.actors.iter().filter(|a| a.hero.is_some()).count() == 12,
            "Incomplete or repeated client actors"
        );
        for a in &proof.actors {
            ensure!(
                (1..16384).contains(&a.entity)
                    && a.serial < 131072
                    && (!a.drawable || a.model.is_some())
                    && a.origin.iter().all(|v| v.is_finite() && v.abs() <= 65536.)
                    && if a.kind == "CCitadelPlayerPawn" {
                        a.hero.is_some_and(|id| id > 0)
                            && a.token.is_none()
                            && matches!(a.team, 2 | 3)
                    } else if a.kind == "CNecro_HauntingSkullEntity" {
                        a.hero.is_none()
                            && a.token == Some(0)
                            && matches!(a.team, 2 | 3)
                            && a.model
                                .as_deref()
                                .is_none_or(|m| m == "models/particle/blend/necro_skull.vmdl")
                    } else {
                        a.kind.starts_with("CNPC_") && a.hero.is_none() && a.token.is_some()
                    },
                "Invalid identity for entity {}",
                a.entity
            );
        }
        proof.check_color_patches(self.width, self.height)?;
        ensure!(s.hero.entity != s.unit.entity, "Duplicated subject");
        for (src, shown) in [&s.hero, &s.unit].into_iter().zip(&f.subjects) {
            let actor = proof
                .actors
                .iter()
                .find(|r| r.entity == src.entity)
                .context("Missing recorded subject")?;
            ensure!(
                actor.drawable
                    && actor.serial == src.serial
                    && src.entity == shown.entity
                    && src.serial == shown.serial
                    && shown.packet_origin == src.origin
                    && actor.origin == shown.scene_origin
                    && (shown.kind == "player") == actor.hero.is_some(),
                "Subject identity or position changed"
            );
        }
        Ok(())
    }

    pub fn recording_check(
        &self,
        home: &Path,
        current: &install::Source,
        practice: Option<&Path>,
        actors: &[Actor],
        selected: Option<&Rendered>,
    ) -> Result<BTreeSet<u16>> {
        let demo = if let Some(id) = self.source.match_id {
            ensure!(
                id > 0
                    && self.source.view.is_some()
                    && practice.is_none()
                    && self.index.get("practice").is_none(),
                "Unexpected study provenance"
            );
            let recording = replay::Recording::open(home, id, current.client)?;
            ensure!(
                recording.digest() == self.recording(),
                "Different recording"
            );
            Demo::Public(recording)
        } else {
            self.local_check(
                practice.context("Expected --practice with the original match directory")?,
                current,
                actors,
            )?
        };
        if let Some(set) = selected {
            let path = match &demo {
                Demo::Public(rec) => &rec.path,
                Demo::Practice { path, .. } => path,
            };
            set.check_states(path, self.tick())?;
        }
        replay::rear_camps::verify(
            demo,
            actors,
            self.camera(),
            self.tick(),
            self.frame.engine_tick,
        )
    }

    fn local_check(
        &self,
        dir: &Path,
        current: &install::Source,
        actors: &[Actor],
    ) -> Result<Demo<'_>> {
        let rec = dir.join("match.json");
        let audit = dir.join("audit.json");
        let path = dir.join("practice.dem");
        let meta = &self.index["practice"];
        let m: Value = read(&rec)?;
        ensure!(
            self.source.view.is_none()
                && meta["source"] == "valve_local_practice"
                && m["source"] == meta["source"]
                && m["schema"] == 1
                && m["endpoint_checks"]
                    .as_u64()
                    .zip(m["seconds"].as_u64())
                    .is_some_and(|(c, s)| c >= s)
                && m["recording_options"]
                    == json!({"tv_enable_delta_frames":0, "tv_transmitall":1,"tv_record_immediate":1,"tv_snapshotrate":64})
                && m["settings"]["citadel_spawn_practice_bots_count"] == 6
                && [
                    "sv_matchmaking_enabled",
                    "tv_citadel_auto_record",
                    "tv_enable",
                    "tv_broadcast",
                    "citadel_send_gc_match_info_s",
                    "citadel_upload_replay_enabled",
                    "spec_replay_enable"
                ]
                .into_iter()
                .all(|setting| m["settings"][setting] == 0)
                && self.index["signon_packets"] == 10
                && m["map"] == "dl_midtown"
                && m["labels_produced"] == false
                && m["tick_rate"] == 64
                && m["packets"] == self.index["last_tick"]
                && m["replay_sha256"] == self.recording()
                && meta["receipt_sha256"] == sha(&rec)?
                && meta["audit_sha256"] == m["audit_sha256"]
                && m["audit_sha256"] == sha(&audit)?
                && sha(&path)? == self.recording(),
            "Changed practice recording"
        );
        let engine = &m["engine"];
        ensure!(
            engine["build"] == current.build
                && engine["version"] == current.client
                && engine["profiles"]["client_modules.json"] == self.client_profile
                && engine["profiles"]["profile.json"] == self.render_profile
                && current
                    .hashes
                    .iter()
                    .filter(|(k, _)| *k != "extractor")
                    .all(|(k, v)| engine["packages"][k] == v.as_str()),
            "Practice install changed"
        );
        let loaded: BTreeMap<String, String> = serde_json::from_value(m["loaded_modules"].clone())?;
        bindings(&loaded, &self.client_profile)?;
        ensure!(
            loaded.contains_key("navsystem")
                && self
                    .loaded_modules
                    .iter()
                    .all(|(k, v)| loaded.get(k) == Some(v))
                && meta["verified_players"] == 12
                && meta["checked_before_draw_tick"] == self.tick() - 8
                && meta["checked_server_tick"] == self.frame.engine_tick - 8,
            "Incomplete practice check"
        );
        let record: Audit = read(&audit)?;
        let first = record.tick_zero;
        ensure!(
            self.tick() >= 264
                && first > 0
                && m["packets"]
                    .as_u64()
                    .is_some_and(|t| t > self.tick().into())
                && m["tick_zero"] == first
                && first.checked_add(self.tick()) == Some(self.frame.engine_tick)
                && record.replay_sha256 == self.recording()
                && complete_practice_span(&m, record.samples.len()),
            "Wrong practice sample range"
        );
        let mut matches = BTreeSet::new();
        for t in self.tick() - 8..=self.tick() {
            let row = record
                .samples
                .get((t - 256) as usize)
                .context("No server sample")?;
            ensure!(
                row.tick == t
                    && [2, 3].iter().all(|team| row
                        .players
                        .iter()
                        .filter(|a| a.team == *team)
                        .count()
                        == 6)
                    && row.players.iter().all(|a| a.serial < (1 << 17))
                    && row.server_tick == first + t
                    && row
                        .players
                        .iter()
                        .map(|a| a.entity)
                        .collect::<BTreeSet<_>>()
                        .len()
                        == 12,
                "Invalid server tick"
            );
            let mut shared = true;
            for a in actors.iter().filter(|a| a.hero.is_some()) {
                let player = row
                    .players
                    .iter()
                    .find(|r| r.entity == a.entity)
                    .context("Missing recorded player")?;
                ensure!(
                    a.hero == Some(player.hero_id)
                        && a.team == player.team
                        && a.serial == player.serial & 1023,
                    "Wrong server identity for entity {}",
                    a.entity
                );
                shared &= a.origin == player.origin;
                if t == self.tick() {
                    for sub in self.frame.subjects.iter().filter(|s| s.entity == a.entity) {
                        ensure!(
                            player.origin == sub.packet_origin
                                && player.alive
                                && player.model_loaded,
                            "Wrong recorded subject"
                        );
                    }
                }
            }
            if shared {
                matches.insert(t);
            }
        }
        ensure!(
            !matches.is_empty() && self.frame.subjects.iter().all(|s| s.kind == "player"),
            "The 12 client positions do not share a recorded server tick"
        );
        let checks = meta["scene_position_checks"]
            .as_array()
            .context("No client position evidence")?;
        ensure!(checks.len() == 2, "Missing subject checks");
        for (row, subject) in checks.iter().zip(&self.frame.subjects) {
            let found = record
                .samples
                .iter()
                .filter(|s| {
                    (self.tick() - 8..=self.tick()).contains(&s.tick)
                        && s.players
                            .iter()
                            .any(|r| r.entity == subject.entity && r.origin == subject.scene_origin)
                })
                .map(|s| s.tick)
                .collect::<Vec<_>>();
            ensure!(
                row["entity"] == subject.entity && row["matching_origin_ticks"] == json!(found),
                "Changed scene position evidence"
            );
        }
        Ok(Demo::Practice {
            path,
            digest: self.recording(),
        })
    }
}

fn complete_practice_span(receipt: &Value, samples: usize) -> bool {
    let Some(seconds @ 8..=300) = receipt["seconds"].as_u64() else {
        return false;
    };
    let packets = seconds * 64;
    receipt["packets"] == packets && samples == (packets - 4 * 64 + 1) as usize
}

#[derive(Deserialize, Serialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct Audit {
    pub replay_sha256: String,
    pub tick_zero: u32,
    pub samples: Vec<Row>,
}
#[derive(Deserialize, Serialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct Row {
    pub tick: u32,
    pub server_tick: u32,
    pub players: [Player; 12],
}
#[derive(Deserialize, Serialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct Player {
    pub entity: u16,
    pub serial: u32,
    pub hero_id: u32,
    pub team: u8,
    pub origin: [f32; 3],
    pub alive: bool,
    pub model_loaded: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_and_practice_worlds_cannot_substitute_for_each_other() {
        let local = json!(["dl_midtown"]);
        assert!(recorded_world(&local, None, 27671643));
        assert!(!recorded_world(&local, Some(1), 27671643));
        for extra in [0, 6, 12] {
            let mut groups = vec!["start", "dl_midtown"];
            groups.resize(2 + extra, "maps/dl_midtown");
            assert!(recorded_world(&json!(groups), Some(1), 27671643));
            assert!(!recorded_world(&json!(groups), None, 27671643));
        }
        for groups in [
            json!(null),
            json!([]),
            json!(["start"]),
            json!(["dl_midtown", "start"]),
            json!(["start", "dl_midtown", "start"]),
            json!(["start", "dl_midtown", "maps/other"]),
        ] {
            assert!(!recorded_world(&groups, Some(1), 27671643));
            assert!(!recorded_world(&groups, None, 27671643));
        }
    }

    #[test]
    fn practice_world_matches_the_installed_midtown_build() {
        let mut groups = vec!["dl_midtown"];
        groups.resize(7, "maps/dl_midtown");
        assert!(recorded_world(&json!(groups), None, 27678042));
        assert!(!recorded_world(&json!(groups), Some(1), 27678042));
        assert!(!recorded_world(&json!(groups), None, 27671643));
        for count in [1, 6, 8] {
            let mut changed = groups.clone();
            changed.resize(count, "maps/dl_midtown");
            assert!(!recorded_world(&json!(changed), None, 27678042));
        }
        for i in 0..groups.len() {
            let mut changed = groups.clone();
            changed[i] = "maps/other";
            assert!(!recorded_world(&json!(changed), None, 27678042));
        }
    }

    #[test]
    fn practice_recordings_need_all_packets_and_all_samples_from_tick_256() {
        for (seconds, packets) in [(8, 512), (64, 4096), (180, 11520), (300, 19200)] {
            let mut receipt = json!({"seconds":seconds, "packets":packets});
            let samples = packets - 255;
            assert!(complete_practice_span(&receipt, samples));
            assert!(!complete_practice_span(&receipt, samples - 1));
            assert!(!complete_practice_span(&receipt, samples + 1));
            receipt["packets"] = json!(packets - 1);
            assert!(!complete_practice_span(&receipt, samples));
        }
        for seconds in [7, 301] {
            let packets = seconds * 64;
            let receipt = json!({"seconds":seconds, "packets":packets});
            assert!(!complete_practice_span(&receipt, packets - 255));
        }
    }

    #[test]
    fn only_color_measurements_have_patch_evidence_and_an_empty_check_is_explicit() -> Result<()> {
        let mut input = json!({"schema":1,"actors":[],"passes":[]});
        let check = |value: &Value| -> Result<()> {
            serde_json::from_value::<Proof>(value.clone())?.check_color_patches(1280, 720)
        };
        for version in [1, 2] {
            input["schema"] = json!(version);
            check(&input)?;
            input["color_patches"] = json!([]);
            assert!(check(&input).is_err());
            input.as_object_mut().unwrap().remove("color_patches");
        }
        for version in [3, 4] {
            input["schema"] = json!(version);
            assert!(check(&input).is_err());
            input["color_patches"] = Value::Null;
            assert!(check(&input).is_err());
            input["color_patches"] = json!([]);
            check(&input)?;
            input.as_object_mut().unwrap().remove("color_patches");
        }
        Ok(())
    }

    #[test]
    fn spectator_display_checks_do_not_relax_legacy_color_evidence() -> Result<()> {
        let display = json!({
            "citadel_player_glow_disabled":true,"citadel_trooper_glow_disabled":true
        });
        let mut input =
            json!({"schema":5,"passes":[],"actors":[],"color_patches":[],"display":display});
        let check = |value: &Value| -> Result<()> {
            let proof: Proof = serde_json::from_value(value.clone())?;
            proof.check_color_patches(1280, 720)
        };
        check(&input)?;
        input["schema"] = json!(9);
        check(&input)?;
        input["schema"] = json!(8);
        check(&input)?;
        input["schema"] = json!(7);
        assert!(check(&input).is_err());
        input["schema"] = json!(4);
        assert!(check(&input).is_err());
        input["display"] = Value::Null;
        assert!(check(&input).is_err());
        input["schema"] = json!(5);
        for bad in [
            Value::Null,
            json!({}),
            json!({"citadel_player_glow_disabled":true}),
            json!({"citadel_player_glow_disabled":false,"citadel_trooper_glow_disabled":true}),
            json!({"citadel_player_glow_disabled":true,"citadel_trooper_glow_disabled":1}),
            json!({"citadel_player_glow_disabled":true,"citadel_trooper_glow_disabled":true,"other":true}),
        ] {
            input["display"] = bad;
            assert!(check(&input).is_err());
            input["schema"] = json!(8);
            assert!(check(&input).is_err());
            input["schema"] = json!(9);
            assert!(check(&input).is_err());
            input["schema"] = json!(5);
        }
        input.as_object_mut().unwrap().remove("display");
        assert!(check(&input).is_err());
        input["schema"] = json!(8);
        assert!(check(&input).is_err());
        input["schema"] = json!(5);
        input["display"] = display;
        input.as_object_mut().unwrap().remove("color_patches");
        assert!(check(&input).is_err());
        Ok(())
    }

    #[test]
    fn color_patches_identify_distinct_drawable_actors_in_native_pixels() -> Result<()> {
        let actor = |entity, drawable| {
            json!({
                "entity":entity,"serial":9,"kind":"CNPC_Trooper","team":2,
                "token":42,"origin":[0,0,0],"drawable":drawable
            })
        };
        let check = |patches: Value, width| -> Result<()> {
            let proof: Proof = serde_json::from_value(json!({
                "schema":4,"passes":[],"color_patches":patches,
                "actors":[actor(1,true),actor(2,false),actor(3,true)]
            }))?;
            proof.check_color_patches(width, width * 9 / 16)
        };
        let edge = |entity| json!({"entity":entity,"pixels":16,"bbox":[1276,716,1280,720]});
        check(json!([edge(1), edge(3)]), 1280)?;
        for bad in [
            json!([edge(1), edge(1)]),
            json!([edge(3), edge(1)]),
            json!([edge(2)]),
            json!([edge(4)]),
            json!([{"entity":1,"pixels":15,"bbox":[0,0,4,4]}]),
            json!([{"entity":1,"pixels":17,"bbox":[0,0,4,4]}]),
            json!([{"entity":1,"pixels":16,"bbox":[5,0,4,4]}]),
            json!([{"entity":1,"pixels":16,"bbox":[0,0,1281,4]}]),
            json!([{"entity":1,"pixels":16,"bbox":[0,0,4,721]}]),
        ] {
            assert!(check(bad, 1280).is_err());
        }
        check(
            json!([{"entity":1,"pixels":4,"bbox":[638,358,640,360]}]),
            640,
        )
    }

    #[test]
    fn missing_files_need_distinct_paths_and_an_observed_warning() {
        let mut warnings = BTreeMap::from([("missing_vmdl".to_string(), 1)]);
        let a = "models/npc/b.vmdl_c".to_string();
        let b = "models/npc/c.vmdl_c".to_string();
        assert!(warnings_complete(&warnings, std::slice::from_ref(&a)));
        assert!(!warnings_complete(&warnings, &[a.clone(), b.clone()]));
        warnings.insert("missing_vmdl".to_string(), 2);
        assert!(warnings_complete(&warnings, &[a.clone(), b.clone()]));
        assert!(!warnings_complete(&warnings, &[b.clone(), a.clone()]));
        assert!(!warnings_complete(&warnings, &[b.clone(), b]));
        assert!(!warnings_complete(&warnings, &["../x.vmdl_c".into()]));
        assert!(!warnings_complete(&warnings, &["maps/a.vmat_c".into()]));
    }

    #[test]
    fn client_receipts_require_one_complete_set_of_loaded_libraries() -> Result<()> {
        let profiles: Profiles = serde_json::from_slice(CATALOG)?;
        let current = digest(CATALOG);
        let core: Core = serde_json::from_slice(include_bytes!("../native_replay/profile.json"))?;
        for entry in &profiles.variants {
            let mut ok = entry.hashes.clone();
            ok.extend(profiles.common.clone());
            ok.extend(core.modules.clone());
            assert_eq!(bindings(&ok, &current)?, entry.extended_build);
            assert!(bindings(&ok, &"0".repeat(64)).is_err());
            for archive in profiles.variants.iter().flat_map(|v| &v.archived_profiles) {
                assert!(valid_hash(archive));
                assert_eq!(
                    bindings(&ok, archive).is_ok(),
                    entry.archived_profiles.contains(archive)
                );
            }
            for key in [
                "engine2",
                "client",
                "panoramauiclient",
                "server",
                "scenesystem",
                "animationsystem",
                "particles",
                "worldrenderer",
                "rendersystemdx11",
                "materialsystem2",
                "filesystem_stdio",
                "steam_api64",
            ] {
                let mut missing = ok.clone();
                missing.remove(key);
                assert!(bindings(&missing, &current).is_err(), "{key}");
            }
            ok.insert("unverified".into(), "e".repeat(64));
            assert!(bindings(&ok, &current).is_err());
        }
        Ok(())
    }
}
