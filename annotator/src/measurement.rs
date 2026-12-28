//! An event rectangle is a claim. Rebuild the actor mask from the retained passes.
use crate::{
    client_depth,
    data::{check_free_camera, hash},
    library::{read, sha},
};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::path::Path;

pub fn verify(dir: &Path, key: &str) -> Result<[u32; 4]> {
    let capture = dir.join("capture");
    let result = read(&dir.join("result.json"))?;
    let receipt = &result["receipt"];
    let measure = &receipt["measurement"];
    let request = &receipt["requested"];
    let frame = read(&capture.join("frame.json"))?;
    let source = &frame["source"];
    let state = &frame["frame"];
    let proof = read(&capture.join("visibility.json"))?;
    let visibility = sha(&capture.join("visibility.json"))?;
    let png = capture.join("frame.png");
    ensure!(
        crate::events::validate_original(receipt, &png)?.key() == key,
        "Invalid measured state"
    );
    let target: u16 = serde_json::from_value(request["target"].clone())?;
    let serial: u32 = serde_json::from_value(request["serial"].clone())?;
    let subject = &state["subjects"][1];
    let original = &source["unit"];
    let class = subject["event_class"]
        .as_str()
        .context("Missing runtime type")?;
    let identity = match key {
        "deadhead" => {
            ensure!(
                matches!(
                    class,
                    "CNecro_HauntingSkullEntity@@" | "C_Necro_HauntingSkullEntity@@"
                ),
                "Wrong skull type"
            );
            "deadhead"
        }
        "soul_closed" | "soul_ready" => {
            ensure!(
                matches!(class, "CItemXP@@" | "C_ItemXP@@"),
                "Wrong orb type"
            );
            if key == "soul_ready" {
                "orb_window"
            } else {
                "orb_closed"
            }
        }
        _ => anyhow::bail!("Unknown measured state"),
    };
    let pose: [f64; 6] = serde_json::from_value(source["pose"].clone())?;
    let position: [f64; 3] = serde_json::from_value(request["position"].clone())?;
    let angles: [f64; 2] = serde_json::from_value(request["angles"].clone())?;
    check_free_camera(&frame)?;
    ensure!(
        pose[..3] == position
            && pose[3..5] == angles
            && source["tick"] == request["tick"]
            && source["engine_tick"] == request["engine"]
            && result["tick"] == request["tick"],
        "Event camera or time changed"
    );
    ensure!(
        result["class"] == key
            && request["identity"] == identity
            && receipt["runtime"] == *subject
            && [subject, original, measure]
                .iter()
                .all(|v| v["entity"] == target && v["serial"] == serial)
            && original["identity"] == identity
            && subject["identity"] == identity
            && original["tick"] == request["tick"]
            && original["engine_tick"] == request["engine"]
            && frame["width"] == 1280
            && frame["height"] == 720
            && frame["png_sha256"] == sha(&png)?
            && frame["png_sha256"] == receipt["png_hash"]
            && receipt["evidence"]["capture"] == sha(&capture.join("frame.json"))?
            && frame["visibility_sha256"] == visibility
            && measure["visibility_sha256"] == visibility,
        "Measurement does not match the retained capture"
    );
    let image = image::open(&png)?;
    ensure!(
        image.as_rgba8().is_some()
            && image.width() == 1280
            && image.height() == 720
            && frame["rgba_sha256"] == hash(image.as_bytes()),
        "Original event pixels changed"
    );
    ensure!(
        proof["schema"] == 8
            && proof["display"]["citadel_player_glow_disabled"] == true
            && proof["display"]["citadel_trooper_glow_disabled"] == true
            && proof["color_patches"] == json!([])
            && proof.get("glass").is_none()
            && proof.get("effects").is_none_or(|v| *v == json!([])),
        "Effects or missing display evidence"
    );
    let plan_bytes = std::fs::read(
        dir.parent()
            .context("Missing event batch")?
            .join("event-plan.json"),
    )?;
    let plan: serde_json::Value = serde_json::from_slice(&plan_bytes)?;
    let view: usize = serde_json::from_value(result["view"].clone())?;
    ensure!(
        result["queue"] == hash(&plan_bytes)
            && receipt["evidence"]["queue"] == result["queue"]
            && plan["rows"].get(view) == Some(request)
            && source["view"] == view
            && source["original"] == receipt["demo_sha256"]
            && source["recording"] == receipt["demo_sha256"]
            && plan["demo"] == receipt["demo_sha256"]
            && result["match"] == receipt["match_id"]
            && source["match"] == receipt["match_id"]
            && plan["match_id"] == receipt["match_id"]
            && source["version"].is_u64()
            && source["version"] == plan["source"]["client"]
            && source["build"].is_u64()
            && source["build"] == plan["source"]["build"],
        "Event recording, view or plan changed"
    );
    let selection = &proof["selection"];
    let keys: Vec<String> = serde_json::from_value(selection["classes"].clone())?;
    let excluded: Vec<u16> = serde_json::from_value(selection["excluded"].clone())?;
    ensure!(
        selection["classes"] == plan["render_classes"]
            && keys.iter().any(|k| k == key)
            && crate::batch::selection(&keys)?.requested == keys
            && !excluded.contains(&target)
            && excluded
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == excluded.len(),
        "Visibility selection changed or target excluded"
    );
    let actors = proof["actors"]
        .as_array()
        .context("Missing original actors")?;
    let mut active = vec![];
    let mut seen = std::collections::BTreeSet::new();
    for actor in actors {
        let id: u16 = serde_json::from_value(actor["entity"].clone())?;
        ensure!(id > 0 && seen.insert(id), "Ambiguous actor");
        if actor["drawable"]
            .as_bool()
            .context("Missing drawable state")?
        {
            if id == target {
                ensure!(actor["serial"] == serial, "Wrong actor serial");
                if key == "deadhead" {
                    let origin: [f32; 3] = serde_json::from_value(actor["origin"].clone())?;
                    ensure!(
                        actor["kind"] == "CNecro_HauntingSkullEntity"
                            && actor["model"] == "models/particle/blend/necro_skull.vmdl"
                            && actor["token"] == 0
                            && actor["hero"].is_null()
                            && matches!(actor["team"].as_u64(), Some(2 | 3))
                            && subject["scene_origin"] == json!(origin)
                            && request["event"]["lifetime"]["messages"]
                                .as_array()
                                .is_some_and(|messages| messages
                                    .iter()
                                    .filter(|m| m["channel"] == "damage"
                                        && m["in_stream"] == true
                                        && m["skull_state"] == request["event"]["state"]
                                        && m["health_lost"].as_i64().is_some_and(|n| n > 0))
                                    .all(|m| m["team"] == actor["team"])),
                        "Deadhead actor identity disagrees with the original capture"
                    );
                }
            }
            active.push(id);
        }
    }
    ensure!(
        excluded.iter().all(|id| active.contains(id))
            && active.contains(&target)
            && (measure["visible_actors"] == 1 || measure["visible_actors"] == json!([target])),
        "Ambiguous visible actors"
    );
    let passes: Vec<client_depth::Pass> = serde_json::from_value(proof["passes"].clone())?;
    client_depth::check_timeline(
        8,
        &passes,
        serde_json::from_value(frame["endpoint_checks"].clone())?,
    )?;
    let mask = client_depth::restore(&capture.join("depth"), &passes, &active, 1280, 720)?;
    let mut bbox = [1280, 720, 0, 0];
    let mut count = 0u32;
    for (x, y, p) in mask.enumerate_pixels() {
        if p[0] == 0 {
            continue;
        }
        ensure!(p[0] == target, "Another actor has visible pixels");
        count += 1;
        bbox = [
            bbox[0].min(x),
            bbox[1].min(y),
            bbox[2].max(x + 1),
            bbox[3].max(y + 1),
        ];
    }
    ensure!(
        count > 0 && measure["pixels"] == count && measure["bbox"] == json!(bbox),
        "Repeated depth mask disagrees with event rectangle"
    );
    Ok(bbox)
}

/// A measured export is local evidence, not a way to detach a claim from its source.
/// The source pointer stays in the audit. Only pixels, labels and YAML enter the ZIP.
pub fn verify_export(
    root: &Path,
    row: &crate::data::AuditRow,
    labels: &str,
    keys: &[String],
) -> Result<()> {
    let Some(origin) = &row.event_original else {
        ensure!(!row.depth_box(), "Missing original event evidence");
        return Ok(());
    };
    let folder = Path::new(origin["folder"].as_str().context("Missing event job")?);
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        ensure!(
            matches!(folder.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)|Prefix::VerbatimDisk(_))),
            "Expected a local event job"
        );
    }
    ensure!(
        folder.is_absolute()
            && folder.ends_with("for-review")
            && row.depth_box()
            && crate::data::split_ok(&row.split)
            && !row.id.is_empty()
            && row
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
        "Invalid event export ancestry"
    );
    let report = read(&folder.join("report.json"))?;
    let inventory = crate::events::inventory(folder, &report)?.context("Missing source events")?;
    let mut matching = inventory.iter().filter(|v| v["id"] == row.id);
    let source = matching.next().context("Missing measured source")?;
    let (replay, group) = row.identity()?;
    ensure!(
        matching.next().is_none()
            && source["split"] == row.split
            && source["match"] == json!(replay.match_id)
            && source["recording"] == json!(replay.demo_sha256)
            && source["image"] == origin["image"]
            && source["receipt"] == origin["receipt"],
        "Event source changed"
    );
    let path = folder
        .join("events")
        .join(&row.split)
        .join(format!("{}.png", row.id));
    let digest = source["receipt"]
        .as_str()
        .context("Missing source digest")?;
    let key = crate::events::proposal(&path, &group, digest)?.key();
    let receipt = read(&path.with_extension("json"))?;
    ensure!(
        ["requested", "evidence", "measurement"]
            .iter()
            .all(|k| origin[*k] == receipt[*k])
            && row.measured_mask() == receipt["measurement"]["visibility_sha256"].as_str(),
        "Event receipt changed"
    );
    let [l, t, r, b] = crate::events::verify_job(
        folder.parent().context("Missing job")?,
        folder,
        source,
        &path,
        key,
    )?
    .context("Proposal cannot supply an export")?;
    crate::library::verify_recording(
        &mut Default::default(),
        replay.match_id.context("Missing match")?,
        replay.demo_sha256.as_deref().context("Missing replay")?,
    )?;
    let size: u32 = serde_json::from_value(report["size"].clone())?;
    ensure!(matches!(size, 320 | 640 | 1280), "Unknown measured width");
    let idx = keys
        .iter()
        .position(|k| k == key)
        .context("Missing event class")?;
    let (pad, height) = if size == 1280 {
        (0, 720.)
    } else {
        (560, 1280.)
    };
    let expected = format!(
        "{idx} {:.10} {:.10} {:.10} {:.10}\n",
        (l + r) as f64 / 2560.,
        (t + b + pad) as f64 / (2. * height),
        (r - l) as f64 / 1280.,
        (b - t) as f64 / height
    );
    ensure!(
        labels == expected,
        "Event labels differ from the original mask"
    );
    let image = root
        .join("images")
        .join(&row.split)
        .join(format!("{}.png", row.id));
    if size == 1280 {
        ensure!(sha(&image)? == origin["image"], "Event pixels changed");
    } else {
        let original = image::open(path)?.into_rgb8();
        let mut padded = image::RgbImage::new(1280, 1280);
        image::imageops::replace(&mut padded, &original, 0, 280);
        ensure!(
            image::open(image)?.into_rgb8()
                == image::imageops::resize(
                    &padded,
                    size,
                    size,
                    image::imageops::FilterType::Lanczos3
                ),
            "Event scaling changed"
        );
    }
    Ok(())
}
