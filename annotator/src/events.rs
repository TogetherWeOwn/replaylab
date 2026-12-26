//! Review suggestions only. A replay projection is not a visible silhouette.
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
        if self.identity != "orb_window"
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
            && l.open + GUARD <= now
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
            && c.dimensions.is_none_or(|v| v == [2560, 1440])
            && t.mode == "fly"
            && c.view.as_deref().is_none_or(|v| v == "clean")
            && t.center.iter().all(|v| (0.0..1.0).contains(v)),
        "Event metadata does not match the clean free-camera capture"
    );
    Ok(Some((c, bytes)))
}

fn shell(image: &RgbImage, center: [f64; 2]) -> Option<[u32; 4]> {
    let (w, h) = image.dimensions();
    let cx = (center[0] * w as f64).round() as u32;
    let cy = (center[1] * h as f64).round() as u32;
    const R: u32 = 100;
    if cx < R + 6 || cy < R + 6 || cx + R + 6 >= w || cy + R + 6 >= h {
        return None;
    }
    let teal = |x, y| {
        let [r, g, b] = image.get_pixel(x, y).0;
        g > 130 && b > 110 && g.min(b).saturating_sub(r) > 75 && g.saturating_add(30) > b
    };
    let mut bounds = [w, h, 0, 0];
    let mut ink = 0;
    for y in cy - R..cy + R {
        for x in cx - R..cx + R {
            let [r, g, b] = image.get_pixel(x, y).0;
            if r < 45
                && g < 70
                && b < 70
                && (teal(x - 6, y) || teal(x + 6, y) || teal(x, y - 6) || teal(x, y + 6))
            {
                bounds[0] = bounds[0].min(x);
                bounds[1] = bounds[1].min(y);
                bounds[2] = bounds[2].max(x + 1);
                bounds[3] = bounds[3].max(y + 1);
                ink += 1;
            }
        }
    }
    let [l, t, r, b] = bounds;
    if ink < 40
        || l >= cx
        || t >= cy
        || r <= cx
        || b <= cy
        || l == cx - R
        || r == cx + R
        || t == cy - R
        || b == cy + R
    {
        return None;
    }
    let (dx, dy) = (r - l, b - t);
    let area = dx * dy;
    if dx.min(dy) < 20 || dx.max(dy) * 4 > dx.min(dy) * 5 || ink * 10 < area || ink * 2 > area {
        return None;
    }
    let mut bright = 0;
    let mut dark = 0;
    let mut core = 0;
    for y in t..b {
        for x in l..r {
            let [u, v, z] = image.get_pixel(x, y).0;
            dark += u32::from(u < 45 && v < 70 && z < 70);
            if teal(x, y) {
                bright += 1;
                if (l + dx / 4..r - dx / 4).contains(&x) && (t + dy / 4..b - dy / 4).contains(&y) {
                    core += 1;
                }
            }
        }
    }
    (bright * 3 > area && core * 12 > area && dark * 2 < area).then_some(bounds)
}

pub fn suggest(path: &Path) -> Result<Vec<(String, [u32; 4])>> {
    let Some((c, bytes)) = capture(path)? else {
        return Ok(vec![]);
    };
    if !c.requested.open() {
        return Ok(vec![]);
    }
    let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?.into_rgb8();
    ensure!(
        image.dimensions() == (2560, 1440),
        "Expected original 2560 by 1440 event capture"
    );
    Ok(shell(&image, c.requested.center)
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
                && life["entity"] == t.target
                && life["serial"] == t.serial
                && life["launch"].is_null()
                && life["messages"].as_array().is_some_and(|messages| {
                    messages.iter().any(|m| {
                        m["channel"] == "damage"
                            && m["in_stream"] == true
                            && m["attacker_kind"] == "CCitadelPlayerPawn"
                            && m["damage_type"] == 1
                            && matches!(m["attacker_team"].as_u64(), Some(2 | 3))
                            && matches!(m["team"].as_u64(), Some(2 | 3))
                            && m["team"] != m["attacker_team"]
                            && m["skull_state"] == state
                            && m["health_lost"].as_i64().is_some_and(|n| n > 0)
                            && m["server_net"]
                                .as_u64()
                                .zip(m["callback_net"].as_u64())
                                .is_some_and(|(a, b)| a.abs_diff(b) <= 1)
                    })
                })
        })
    })
}

/// The message can come from another tick of this same skull's lifetime.
/// The reviewer still needs to see and trace the skull in this exact frame.
pub fn review_hint(path: &Path) -> Result<Option<String>> {
    let Some((c, _)) = capture(path)? else {
        return Ok(None);
    };
    let t = &c.requested;
    let hint = match t.identity.as_str() {
        "orb_closed" => "Closed launch. Leave this orb unboxed.",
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
