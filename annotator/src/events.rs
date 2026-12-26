//! Review proposals and validate original event captures before accepting depth measurements.
use crate::transient::{Evidence, bullet};
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    OrbWindow,
    OrbClosed,
    Deadhead,
}
impl Kind {
    pub fn key(self) -> &'static str {
        match self {
            Self::OrbWindow => crate::transient::Target::OrbWindow.key(),
            Self::OrbClosed => "soul_closed",
            Self::Deadhead => crate::transient::Target::Deadhead.key(),
        }
    }
}

use anyhow::{Context, Result, ensure};
use image::RgbImage;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

#[derive(Deserialize)]
struct Capture {
    png_hash: String,
    reported_demo_tick: u32,
    reported_engine_tick: Option<u32>,
    match_id: Option<u32>,
    demo_sha256: Option<String>,
    dimensions: Option<[u32; 2]>,
    view: Option<String>,
    requested: Target,
    evidence: Option<Evidence>,
}

#[derive(Deserialize)]
struct Target {
    identity: String,
    mode: String,
    tick: u32,
    engine: u32,
    target: u32,
    serial: u32,
    center: [f64; 2],
    event: Value,
    other_candidates: u32,
    clear: u32,
    foreground: u32,
    mask: u32,
}

#[derive(Deserialize)]
struct Launch {
    entity: u32,
    serial: u32,
    launch: i32,
    start: f64,
    open: f64,
    close: f64,
    first_net: u32,
    last_net: u32,
}

impl Target {
    fn open(&self) -> bool {
        if !matches!(self.identity.as_str(), "orb_window" | "orb_closed")
            || self.other_candidates != 0
            || self.clear != 15
            || self.foreground != 0
            || self.mask != 0
        {
            return false;
        }
        let Some(now) = self.event["clock_seconds"].as_f64() else {
            return false;
        };
        let Ok(l) = serde_json::from_value::<Launch>(self.event["launch"].clone()) else {
            return false;
        };
        // Match ReplayLab's launch study guard around transitions and early ends.
        const GUARD: f64 = 5.0 / 64.0;
        l.entity == self.target
            && l.serial == self.serial
            && l.launch >= 0
            && l.start > 0.0
            && l.start < l.open
            && l.open < l.close
            && now >= l.start + GUARD
            && if self.identity == "orb_closed" {
                now <= l.open - GUARD
            } else {
                l.open + GUARD <= now
            }
            && now < l.close - GUARD
            && self.engine >= l.first_net
            && self.engine.checked_add(3).is_some_and(|t| t <= l.last_net)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Replay {
    pub match_id: Option<u64>,
    pub demo_sha256: Option<String>,
}

impl Replay {
    pub fn merge(&mut self, other: Self) -> Result<()> {
        if let Some(id) = other.match_id {
            ensure!(
                self.match_id.replace(id).is_none_or(|old| old == id),
                "Conflicting match IDs"
            );
        }
        if let Some(demo) = other.demo_sha256 {
            ensure!(
                !demo.is_empty() && self.demo_sha256.as_ref().is_none_or(|old| old == &demo),
                "Conflicting recordings"
            );
            self.demo_sha256 = Some(demo);
        }
        Ok(())
    }
}

pub fn metadata(path: &Path, hash: &str) -> Result<(Replay, Option<Value>)> {
    let mut replay = Replay::default();
    let mut event = None;
    let single = path.with_extension("json");
    let pending = path.with_file_name("pending.json");
    let shots = path.with_file_name("orb-shots.json");
    for file in [&single, &pending, &shots]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
    {
        if !file.is_file() {
            continue;
        }
        let data: Value = serde_json::from_slice(&fs::read(file)?)?;
        let rows = data
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(std::slice::from_ref(&data));
        let mut matched = false;
        for row in rows {
            let digest = row.get("png_hash").or_else(|| row.get("png_sha256"));
            if digest.is_none()
                && row["requested"]["identity"].is_null()
                && row.get("match_id").is_none()
                && row.get("demo_sha256").is_none()
            {
                continue;
            }
            if digest.is_none_or(|d| d != hash) {
                ensure!(
                    data.is_array()
                        || (file != &single && !(file == &pending && path.ends_with("frame.png"))),
                    "Capture hash mismatch"
                );
                continue;
            }
            ensure!(
                row.get("png_sha256").is_none_or(|d| d == hash),
                "Conflicting image hashes"
            );
            ensure!(!matched, "Multiple events claim this capture");
            matched = true;
            replay.merge(Replay::deserialize(row)?)?;
            if row["source"].is_object() {
                replay.merge(Replay {
                    match_id: serde_json::from_value(row["source"]["match"].clone())?,
                    demo_sha256: serde_json::from_value(row["source"]["recording"].clone())?,
                })?;
            }
            if row["requested"]["identity"].is_string() {
                ensure!(
                    event.as_ref().is_none_or(|old| old == row),
                    "Conflicting capture events"
                );
                event = Some(row.clone());
            }
        }
    }
    Ok((replay, event))
}

fn capture(path: &Path) -> Result<Option<(Capture, Vec<u8>)>> {
    let bytes = fs::read(path)?;
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let Some(entry) = metadata(path, &hash)?.1 else {
        return Ok(None);
    };
    if !matches!(
        entry["requested"]["identity"].as_str(),
        Some("orb_window" | "orb_closed" | "deadhead")
    ) {
        return Ok(None);
    }
    let c: Capture = serde_json::from_value(entry)?;
    let t = &c.requested;
    ensure!(
        c.png_hash == hash
            && t.tick == c.reported_demo_tick
            && c.reported_engine_tick.is_none_or(|v| v == t.engine)
            && c.dimensions
                .is_none_or(|v| v == [2560, 1440] || (v == [1280, 720] && c.evidence.is_some()))
            && t.mode == "fly"
            && c.view.as_deref().is_none_or(|v| v == "clean")
            && t.center.iter().all(|v| (0.0..1.0).contains(v)),
        "Event metadata does not match the clean free-camera capture"
    );
    Ok(Some((c, bytes)))
}

#[path = "../../src/orb_shell.rs"]
mod orb_shell;

pub fn suggest(path: &Path) -> Result<Vec<(String, [u32; 4])>> {
    let Some((c, bytes)) = capture(path)? else {
        return Ok(vec![]);
    };
    if c.requested.identity != "orb_window" || !c.requested.open() {
        return Ok(vec![]);
    }
    let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?.into_rgb8();
    let expected = if c.dimensions == Some([1280, 720]) {
        (1280, 720)
    } else {
        (2560, 1440)
    };
    ensure!(image.dimensions() == expected, "Event dimensions changed");
    Ok(orb_shell::bounds(&image, c.requested.center)
        .map(|b| ("soul_ready".to_owned(), b))
        .into_iter()
        .collect())
}

fn bullet_hit(c: &Capture, report: &Value, state: u64) -> bool {
    let t = &c.requested;
    if c.match_id.is_none()
        || c.demo_sha256.is_none()
        || report["match_id"].as_u64() != c.match_id.map(u64::from)
        || report["demo_sha256"].as_str() != c.demo_sha256.as_deref()
    {
        return false;
    }
    report["frames"].as_array().is_some_and(|frames| {
        frames.iter().any(|frame| {
            let life = &frame["lifetime"];
            frame["frame_sha256"] == c.png_hash
                && frame["identity"] == "deadhead"
                && frame["actor"] == t.target
                && frame["serial"] == t.serial
                && frame["tick"] == t.tick
                && frame["engine"] == t.engine
                && frame["event"]["state"] == state
                && frame["event"]["hp"] == t.event["hp"]
                && bullet(life, t.target, t.serial, state)
        })
    })
}

fn document(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// Check both directions before consuming any proposals, even on legacy jobs.
pub fn inventory(root: &Path, report: &Value) -> Result<Option<Vec<Value>>> {
    let manifest = root.join("events.json");
    let dir = root.join("events");
    let present = manifest.try_exists()?;
    ensure!(
        present == report.get("proposals").is_some()
            && (present
                || (!dir.try_exists()?
                    && report.get("event_holds").is_none()
                    && report.get("event_schema").is_none())),
        "Event inventory changed"
    );
    if !present {
        return Ok(None);
    }
    let rows: Vec<Value> = serde_json::from_slice(&fs::read(manifest)?)?;
    ensure!(report["proposals"] == rows.len(), "Event count changed");
    let mut count = 0;
    if dir.try_exists()? {
        ensure!(dir.symlink_metadata()?.is_dir(), "Invalid events directory");
        for split in fs::read_dir(dir)? {
            let split = split?;
            ensure!(
                split.file_type()?.is_dir()
                    && crate::data::split_ok(&split.file_name().to_string_lossy()),
                "Invalid event folder"
            );
            for file in fs::read_dir(split.path())? {
                ensure!(file?.file_type()?.is_file(), "Invalid event file");
                count += 1;
            }
        }
    }
    ensure!(count == rows.len() * 2, "Untracked event file");
    Ok(Some(rows))
}

fn verify_history(plan: &Value, result: &Value, frame: &Value, capture: &Path) -> Result<()> {
    const LEAD: u64 = 275;
    let source = &frame["source"];
    let state = &frame["frame"];
    let unit = &source["unit"];
    if plan.get("orb_history").is_none() {
        ensure!(
            plan.get("orb_diagnostic").is_none()
                && unit.get("seek_tick").is_none()
                && frame.get("arrival_sha256").is_none()
                && state.get("orb_first_seen_engine_tick").is_none()
                && result.get("history").is_none(),
            "Orb playback plan missing"
        );
        return Ok(());
    }
    let history = &result["history"];
    let request = &result["receipt"]["requested"];
    let first = state["orb_first_seen_engine_tick"]
        .as_u64()
        .context("Missing orb launch")?;
    let indexed = request["event"]["launch"]["first_net"]
        .as_u64()
        .context("Missing indexed launch")?;
    let engine = request["engine"].as_u64().context("Missing engine tick")?;
    let tick = request["tick"].as_u64().context("Missing demo tick")?;
    let arrival = capture.join("arrival.png");
    ensure!(
        plan["orb_history"] == 1
            && plan["orb_diagnostic"] == false
            && plan["options"]["kind"] == "orb"
            && (plan.get("render_classes").is_none() || plan["orb_evidence"] == 1)
            && source["build"] == 27678042
            && source["version"] == 6965
            && engine >= tick
            && tick > LEAD + 1
            && unit["seek_tick"] == tick - LEAD
            && history["seek_tick"] == unit["seek_tick"]
            && history["client_first_net"] == first
            && history["index_first_net"] == indexed
            && (engine - LEAD..=engine).contains(&indexed)
            && (engine - LEAD..=indexed).contains(&first)
            && arrival.symlink_metadata()?.is_file()
            && frame["arrival_sha256"] == crate::data::hash(&fs::read(&arrival)?)
            && image::image_dimensions(arrival)? == (1280, 720),
        "Orb playback or arrival image changed"
    );
    Ok(())
}

/// Tie a Studio proposal to the original batch, not just its adjacent JSON copy.
pub fn verify_job(
    job: &Path,
    root: &Path,
    row: &Value,
    path: &Path,
    key: &str,
) -> Result<Option<[u32; 4]>> {
    let receipt = document(&path.with_extension("json"))?;
    let request = &receipt["requested"];
    let mid = row["match"].as_u64().context("Missing event match")?;
    let tick = request["tick"].as_u64().context("Missing event tick")?;
    ensure!(
        mid > 0
            && tick > 0
            && row["class"] == key
            && receipt["match_id"] == mid
            && receipt["png_hash"] == row["image"]
            && receipt["reported_demo_tick"] == tick
            && receipt["reported_engine_tick"] == request["engine"],
        "Event manifest disagrees with receipt"
    );
    let work = job.join("work");
    let inputs = document(&work.join("inputs.json"))?;
    let config = document(&job.join("job.json"))?;
    let selection = document(&root.join("review-classes.json"))?;
    if let Some(keys) = inputs.get("render_classes") {
        ensure!(
            *keys == selection && *keys == document(&work.join("render-classes.json"))?,
            "Renderer inputs changed"
        );
    }
    let split = if config["test"]
        .as_array()
        .is_some_and(|v| v.contains(&row["match"]))
    {
        "test"
    } else if config["validation"]
        .as_array()
        .is_some_and(|v| v.contains(&row["match"]))
    {
        "val"
    } else {
        "train"
    };
    let prefix = format!("m{mid}-{key}-");
    let id = row["id"].as_str().context("Missing event id")?;
    let index = id
        .strip_prefix(&prefix)
        .context("Wrong event name")?
        .parse::<usize>()?;
    let batch = work.join(format!("{mid}-{key}"));
    let plan_bytes = fs::read(batch.join("event-plan.json"))?;
    let plan: Value = serde_json::from_slice(&plan_bytes)?;
    ensure!(
        plan.get("render_classes")
            .or_else(|| plan["options"].get("render_classes"))
            == inputs.get("render_classes"),
        "Renderer selection differs from event plan"
    );
    let dir = batch.join(format!("view-{index:06}"));
    let result = document(&dir.join("result.json"))?;
    let capture = dir.join("capture");
    let bytes = fs::read(capture.join("frame.json"))?;
    let frame: Value = serde_json::from_slice(&bytes)?;
    let source = &frame["source"];
    let digest = &inputs["recordings"][mid.to_string()];
    let evidence = &receipt["evidence"];
    ensure!(
        selection == document(&work.join("review-targets.json"))?
            && (config["classes"] == serde_json::json!(["everything"])
                || selection == config["classes"])
            && selection
                .as_array()
                .is_some_and(|v| v.contains(&row["class"]))
            && row["split"] == split
            && id == format!("{prefix}{index}")
            && tick >= config["start"].as_u64().context("Missing start")?
            && tick < config["stop"].as_u64().context("Missing stop")?
            && plan["source"] == inputs["source"]
            && plan["demo"] == *digest
            && plan["match_id"] == mid
            && plan["rows"][index] == *request
            && (result["status"] == "proposal"
                || (result["status"] == "measured" && receipt["measurement"].is_object()))
            && plan["options"]
                .get("before")
                .map_or(Some(false), Value::as_bool)
                == Some(key == "soul_closed")
            && result["match"] == mid
            && result["class"] == key
            && result["tick"] == tick
            && result["view"] == index
            && result["receipt"] == receipt
            && result["queue"] == evidence["queue"]
            && evidence["queue"] == crate::data::hash(&plan_bytes)
            && evidence["capture"] == crate::data::hash(&bytes)
            && receipt["demo_sha256"] == *digest,
        "Event differs from Studio recording, selection, split or plan"
    );
    if ["view", "tick", "recording", "engine", "target", "serial"]
        .iter()
        .any(|k| row.get(*k).is_some())
        || inputs.get("render_classes").is_some()
        || document(&root.join("report.json"))?
            .get("event_schema")
            .is_some()
    {
        ensure!(
            row["view"] == index
                && row["tick"] == tick
                && row["recording"] == *digest
                && row["engine"] == request["engine"]
                && row["target"] == request["target"]
                && row["serial"] == request["serial"],
            "Event manifest identity changed"
        );
    }
    ensure!(
        source["match"] == mid
            && source["original"] == *digest
            && source["recording"] == *digest
            && source["view"] == index
            && source["tick"] == tick
            && source["engine_tick"] == request["engine"]
            && source["unit"]["entity"] == request["target"]
            && source["unit"]["serial"] == request["serial"]
            && source["version"] == inputs["source"]["client"]
            && source["build"] == inputs["source"]["build"]
            && frame["frame"]["tick"] == tick
            && frame["frame"]["engine_tick"] == request["engine"]
            && frame["frame"]["subjects"][1]["entity"] == request["target"]
            && frame["frame"]["subjects"][1]["serial"] == request["serial"]
            && frame["png_sha256"] == row["image"]
            && row["image"] == crate::data::hash(&fs::read(capture.join("frame.png"))?),
        "Original event capture changed"
    );
    verify_history(&plan, &result, &frame, &capture)?;
    if let Some(version) = plan.get("orb_evidence") {
        let bytes = fs::read(capture.join("visibility.json"))?;
        let proof: Value = serde_json::from_slice(&bytes)?;
        ensure!(
            version == 1
                && plan["options"]["kind"] == "orb"
                && plan["render_classes"] == selection
                && frame["visibility_sha256"] == crate::data::hash(&bytes)
                && proof["selection"]["classes"] == selection,
            "Original orb selection changed"
        );
        if let Some(reason) = orb_shell::hold_reason(
            &proof["selection"],
            request,
            key,
            &capture.join("frame.png"),
        )? {
            anyhow::bail!(reason);
        }
    }
    if receipt.get("measurement").is_some_and(|m| !m.is_null()) {
        ensure!(
            inputs.get("render_classes") == Some(&selection)
                && plan["options"]["kind"] == if key == "deadhead" { "deadhead" } else { "orb" }
                && inputs["source"]["client"] == 6965
                && inputs["source"]["build"] == 27678042,
            "Missing measurement selection or build"
        );
        return Ok(Some(crate::measurement::verify(&dir, key)?));
    }
    Ok(None)
}

fn sha256(v: &str) -> bool {
    v.len() == 64
        && v.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn proposal(path: &Path, group: &str, digest: &str) -> Result<Kind> {
    ensure!(
        crate::data::hash(&fs::read(path.with_extension("json"))?) == digest,
        "Event receipt changed"
    );
    let (c, _) = capture(path)?.context("Missing event receipt")?;
    validate(c, path, group)
}
pub fn validate_original(receipt: &Value, path: &Path) -> Result<Kind> {
    let c: Capture = serde_json::from_value(receipt.clone())?;
    let group = c.match_id.context("Missing match")?.to_string();
    validate(c, path, &group)
}
fn validate(c: Capture, path: &Path, group: &str) -> Result<Kind> {
    let t = &c.requested;
    let kind: Kind = serde_json::from_value(Value::String(t.identity.clone()))?;
    ensure!(
        matches!(c.evidence,Some(Evidence::Proposal{queue,capture}) if sha256(&queue) && sha256(&capture))
            && c.match_id.is_some_and(|m| m.to_string() == group)
            && c.demo_sha256.as_deref().is_some_and(sha256)
            && c.reported_demo_tick == t.tick
            && t.mode == "fly"
            && t.center.iter().all(|v| (0.0..1.0).contains(v))
            && c.reported_engine_tick == Some(t.engine)
            && c.view.as_deref() == Some("clean")
            && c.dimensions == Some([1280, 720])
            && image::image_dimensions(path)? == (1280, 720)
            && t.other_candidates == 0
            && t.clear == 15
            && t.foreground == 0
            && t.mask == 0
            && match kind {
                Kind::OrbWindow | Kind::OrbClosed => t.open(),
                Kind::Deadhead =>
                    t.event["hp"].as_i64().is_some_and(|hp| hp > 0)
                        && t.event["state"].as_u64().is_some_and(|state| bullet(
                            &t.event["lifetime"],
                            t.target,
                            t.serial,
                            state
                        )),
            },
        "Unverified event identity, visibility or lifetime"
    );
    Ok(kind)
}

pub fn validate_box(path: &Path, kind: Kind, bbox: [u32; 4], im: &RgbImage) -> Result<()> {
    let [l, t, r, b] = bbox;
    match kind {
        Kind::OrbClosed => {
            let crop = image::imageops::crop_imm(im, l, t, r - l, b - t).to_image();
            ensure!(
                crop.pixels().any(|p| p != crop.get_pixel(0, 0)),
                "No visible closed shell detail"
            );
        }
        Kind::OrbWindow => {
            let proposals = suggest(path)?;
            let (_, [x, y, u, v]) = proposals
                .first()
                .context("No visible open shell. Exclude this frame.")?;
            ensure!(
                l.abs_diff(*x) <= 4
                    && t.abs_diff(*y) <= 4
                    && r.abs_diff(*u) <= 4
                    && b.abs_diff(*v) <= 4,
                "Trace the shell only, without glow or trail"
            );
        }
        Kind::Deadhead => {
            // Reject misplaced manual traces. A projection cannot prove visibility.
            let (receipt, _) = capture(path)?.context("Missing skull capture")?;
            let [x, y] = receipt.requested.center;
            let x = x * f64::from(im.width());
            let y = y * f64::from(im.height());
            ensure!(
                receipt.requested.identity == "deadhead"
                    && (f64::from(l)..f64::from(r)).contains(&x)
                    && (f64::from(t)..f64::from(b)).contains(&y),
                "Manual skull trace misses the planned subject. Exclude uncertain frames."
            );
            // Uniform pixels can reject an empty crop. Texture never confirms a skull.
            let crop = image::imageops::crop_imm(im, l, t, r - l, b - t).to_image();
            ensure!(
                crop.pixels().any(|p| p != crop.get_pixel(0, 0)),
                "No visible skull detail"
            );
        }
    }
    Ok(())
}

/// The message can come from another tick of this same skull's lifetime.
/// The reviewer still needs to see and trace the skull in this exact frame.
pub fn review_hint(path: &Path) -> Result<Option<String>> {
    let Some((c, _)) = capture(path)? else {
        return Ok(None);
    };
    let t = &c.requested;
    if document(&path.with_extension("json")).is_ok_and(|r| r["measurement"].is_object()) {
        return Ok(Some("Depth measurement supplied. Only verified original masks are accepted. Exclude uncertain captures.".into()));
    }
    let hint = match t.identity.as_str() {
        "orb_closed" if t.open() => {
            "Closed shell only. Never assign the open soul class. Exclude glow and trails."
        }
        "orb_closed" => "Unverified closed phase. Skip this frame.",
        "orb_window" if t.open() => {
            "Check the open shell. Adjust or remove any suggestion before confirming. Exclude glow and trail."
        }
        "orb_window" => "Uncertain opening or nearby effects. Skip if the open shell is unclear.",
        "deadhead" => {
            let Some(state) = t.event["state"].as_u64() else {
                return Ok(Some("Unknown Deadhead state. Skip this frame.".into()));
            };
            if !t.event["hp"].as_i64().is_some_and(|n| n > 0) {
                return Ok(Some("No living Deadhead verified. Skip this frame.".into()));
            }
            if bullet(&t.event["lifetime"], t.target, t.serial, state) {
                return Ok(Some(format!(
                    "Bullet damage verified for skull #{} in state {state}. Trace only visible body pixels. Exclude hidden or uncertain frames.",
                    t.target
                )));
            }
            let dir = path.parent().context("Missing image directory")?;
            for folder in [Some(dir), dir.parent()].into_iter().flatten() {
                let file = folder.join("motion.json");
                if file.is_file()
                    && bullet_hit(&c, &serde_json::from_slice(&fs::read(file)?)?, state)
                {
                    let [x, y] = t.center;
                    return Ok(Some(format!(
                        "Deadhead #{} near {:.0}%, {:.0}%. A bullet damaged this skull in state {state}. Trace only its visible body.",
                        t.target,
                        x * 100.,
                        y * 100.
                    )));
                }
            }
            "Deadhead lacks matching bullet evidence. Hold this frame for review."
        }
        _ => return Ok(None),
    };
    Ok(Some(hint.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn orb_arrival_must_match_the_seek_and_reach_the_client_by_the_indexed_launch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("arrival.png");
        RgbImage::new(1280, 720).save(&path)?;
        let plan = json!({"orb_history":1,"orb_diagnostic":false,"options":{"kind":"orb"},
            "render_classes":["soul_ready"],"orb_evidence":1});
        let mut result = json!({"history":{"seek_tick":5173,"client_first_net":9188,"index_first_net":9189},
            "receipt":{"requested":{"tick":5448,"engine":9237,"event":{"launch":{"first_net":9189}}}}});
        let mut frame = json!({"source":{"build":27678042,"version":6965,"unit":{"seek_tick":5173}},
            "frame":{"orb_first_seen_engine_tick":9188},"arrival_sha256":crate::data::hash(&fs::read(&path)?)});
        let check = |p: &Value, r: &Value, f: &Value| verify_history(p, r, f, dir.path());
        check(&plan, &result, &frame)?;
        check(&json!({}), &json!({}), &json!({}))?;
        assert!(check(&json!({}), &result, &frame).is_err());
        for (field, value) in [
            ("orb_history", json!(2)),
            ("orb_diagnostic", json!(true)),
            ("orb_evidence", json!(null)),
        ] {
            let mut changed = plan.clone();
            changed[field] = value;
            assert!(check(&changed, &result, &frame).is_err());
        }
        for first in [8961, 9190, 9238, 9189] {
            result["history"]["client_first_net"] = json!(first);
            frame["frame"]["orb_first_seen_engine_tick"] = json!(first);
            assert_eq!(check(&plan, &result, &frame).is_ok(), first == 9189);
        }
        let mut changed = frame.clone();
        changed["source"]["unit"]["seek_tick"] = json!(5440);
        assert!(check(&plan, &result, &changed).is_err());
        fs::write(&path, b"changed")?;
        assert!(check(&plan, &result, &frame).is_err());
        fs::remove_file(path)?;
        assert!(check(&plan, &result, &frame).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "Set REPLAYLAB_ORB_PAIRS to the extracted two-launch study"]
    fn saved_pairs() -> Result<()> {
        let dir = std::env::var_os("REPLAYLAB_ORB_PAIRS").context("Missing sample directory")?;
        let root = Path::new(&dir);
        let shots: Vec<Value> = serde_json::from_slice(&fs::read(root.join("orb-shots.json"))?)?;
        let scratch = tempfile::tempdir()?;
        let input = scratch.path().join("frame.png");
        for (tick, expected) in [
            (16620, None),
            (16640, Some([1220, 676, 1340, 795])),
            (24933, None),
            (24960, Some([1240, 690, 1321, 769])),
        ] {
            let file = fs::read_dir(root)?
                .flatten()
                .map(|f| f.path())
                .find(|p| {
                    p.extension().is_some_and(|v| v == "png")
                        && p.file_name()
                            .unwrap()
                            .to_string_lossy()
                            .contains(&tick.to_string())
                })
                .context("Missing sample frame")?;
            let suggestions = suggest(&file)?;
            let shot = shots
                .iter()
                .find(|r| r["reported_demo_tick"] == tick)
                .unwrap();
            let center = serde_json::from_value(shot["requested"]["center"].clone())?;
            let frame = image::open(&file)?.into_rgb8();
            let small =
                image::imageops::resize(&frame, 1280, 720, image::imageops::FilterType::Nearest);
            let scaled = orb_shell::bounds(&small, center);
            assert_eq!(scaled.is_some(), expected.is_some(), "720p tick {tick}");
            println!("{tick} {suggestions:?}");
            if let Some(bounds) = expected {
                assert_eq!(suggestions.len(), 1);
                assert_eq!(suggestions[0].0, "soul_ready");
                assert!(
                    suggestions[0]
                        .1
                        .into_iter()
                        .zip(bounds)
                        .all(|(a, b)| a.abs_diff(b) <= 2)
                );
            } else {
                assert!(suggestions.is_empty());
                fs::copy(&file, &input)?;
                let mut fake = shots
                    .iter()
                    .find(|r| r["reported_demo_tick"] == 16640)
                    .unwrap()
                    .clone();
                let original = shots
                    .iter()
                    .find(|r| r["reported_demo_tick"] == tick)
                    .unwrap();
                fake["png_hash"] = original["png_hash"].clone();
                fake["requested"]["center"] = original["requested"]["center"].clone();
                fs::write(input.with_extension("json"), serde_json::to_vec(&fake)?)?;
                assert!(
                    suggest(&input)?.is_empty(),
                    "Timing alone cannot open a dark shell"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn skull_needs_same_lifetime_and_bullet_loss() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("frame.png");
        image::RgbImage::new(32, 32).save(&path)?;
        let hash = format!("{:x}", Sha256::digest(fs::read(&path)?));
        let event = json!({"state":2,"hp":8});
        let data = json!({"png_hash":hash,"match_id":12,"demo_sha256":"demo","reported_demo_tick":100,
           "requested":{"center":[0.5,0.5],"mode":"fly","identity":"deadhead","tick":100,"engine":130,
           "clear":15,"mask":0,"foreground":0,"other_candidates":0,"target":99,"serial":34,"event":event}});
        fs::write(dir.path().join("pending.json"), serde_json::to_vec(&data)?)?;
        assert!(suggest(&path)?.is_empty());
        let approved = || {
            review_hint(&path)
                .unwrap()
                .unwrap()
                .contains("A bullet damaged")
        };
        assert!(!approved());
        let report = json!({"match_id":12,"demo_sha256":"demo","frames":[{"frame_sha256":hash,"identity":"deadhead",
         "tick":100,"engine":130,"event":event,"actor":99,"serial":34,"lifetime":{"entity":99,"serial":34,
         "launch":null,"messages":[{"channel":"damage","in_stream":true,"attacker_kind":"CCitadelPlayerPawn",
         "damage_type":1,"attacker_team":2,"team":3,"skull_state":2,"health_lost":3,"server_net":142,"callback_net":143}]}}]});
        let write = |v: &Value| {
            fs::write(
                dir.path().join("motion.json"),
                serde_json::to_vec(v).unwrap(),
            )
            .unwrap()
        };
        write(&report);
        assert!(approved());
        assert!(suggest(&path)?.is_empty());
        for field in [
            "serial",
            "entity",
            "messages/0/skull_state",
            "messages/0/health_lost",
            "messages/0/damage_type",
            "messages/0/attacker_team",
            "messages/0/server_net",
        ] {
            let mut other = report.clone();
            *other
                .pointer_mut(&format!("/frames/0/lifetime/{field}"))
                .unwrap() = json!(0);
            write(&other);
            assert!(!approved(), "{field}");
        }
        fs::write(&path, b"changed")?;
        assert!(suggest(&path).is_err());
        Ok(())
    }
}
