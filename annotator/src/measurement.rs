//! An event rectangle is a claim. Rebuild the actor mask from the retained passes.
use crate::{
    client_depth,
    data::hash,
    library::{read, sha},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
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
    let camera: [f64; 7] = serde_json::from_value(state["camera"].clone())?;
    let position: [f64; 3] = serde_json::from_value(request["position"].clone())?;
    let angles: [f64; 2] = serde_json::from_value(request["angles"].clone())?;
    ensure!(
        pose[..3] == position
            && pose[3..5] == angles
            && pose[5] == 0.
            && position != [0.; 3]
            && state["session_camera"] == state["camera"]
            && state["observer_mode"] == 4
            && camera[6] > 0.
            && camera[6] < 179.
            && (0..3).map(|i| (camera[i] - pose[i]).powi(2)).sum::<f64>() < 0.03f64.powi(2)
            && (3..6).all(|i| ((camera[i] - pose[i] + 180.).rem_euclid(360.) - 180.).abs() < 0.05)
            && state["clocks"].as_array().is_some_and(
                |v| v.len() == 4 && v.iter().all(|n| n.as_f64() == request["engine"].as_f64())
            ),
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
            }
            active.push(id);
        }
    }
    ensure!(
        active.contains(&target)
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
