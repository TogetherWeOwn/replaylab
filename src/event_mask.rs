use crate::{client_depth, client_receipt::Proof, dataset, npc, transient::bullet};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

fn clear_subject(proof: &Proof, id: u16, bounds: [u32; 4]) -> bool {
    let [x, y, r, b] = bounds;
    proof.glass.is_none()
        && proof.color_patches.iter().flatten().all(|patch| {
            let [l, t, u, v] = patch.bbox;
            patch.entity == id && x <= l && y <= t && u <= r && v <= b
        })
}

pub(crate) fn deadhead(
    dir: &Path,
    frame: &Value,
    proof: &Proof,
    requested: &Value,
    units: &npc::Catalog,
) -> Result<Option<Value>> {
    let event = &requested["event"];
    let id = serde_json::from_value::<u16>(requested["target"].clone())?;
    let serial = serde_json::from_value::<u32>(requested["serial"].clone())?;
    let state = event["state"].as_u64().context("Missing Deadhead state")?;
    ensure!(
        requested["identity"] == "deadhead"
            && event["hp"].as_i64().is_some_and(|v| v > 0)
            && bullet(&event["lifetime"], u32::from(id), serial, state),
        "Missing bullet damage in this Deadhead state"
    );
    proof.check_color_patches(1280, 720)?;
    if let Some(selection) = &proof.selection {
        selection.check(&proof.actors, units)?;
        ensure!(
            !selection.excluded.contains(&id),
            "Selected Deadhead was hidden"
        );
    }
    let actor = proof
        .actors
        .iter()
        .find(|a| a.entity == id)
        .context("Missing measured Deadhead")?;
    ensure!(
        actor.serial == serial
            && actor.kind == "CNecro_HauntingSkullEntity"
            && matches!(actor.team, 2 | 3)
            && event["lifetime"]["messages"]
                .as_array()
                .is_some_and(|messages| messages
                    .iter()
                    .filter(|m| m["channel"] == "damage"
                        && m["in_stream"] == true
                        && m["skull_state"] == state
                        && m["health_lost"].as_i64().is_some_and(|n| n > 0))
                    .all(|m| m["team"] == actor.team))
            && actor.token == Some(0)
            && actor.hero.is_none()
            && frame["frame"]["subjects"][1]["scene_origin"] == json!(actor.origin),
        "Deadhead identity changed before measurement"
    );
    if !actor.drawable {
        return Ok(None);
    }
    ensure!(
        actor.model.as_deref() == Some("models/particle/blend/necro_skull.vmdl"),
        "Unexpected Deadhead model"
    );
    let image = image::open(dir.join("frame.png"))?;
    ensure!(
        image.as_rgba8().is_some()
            && (image.width(), image.height()) == (1280, 720)
            && frame["rgba_sha256"] == format!("{:x}", Sha256::digest(image.as_bytes())),
        "Event pixels do not match the capture"
    );
    let active = proof
        .actors
        .iter()
        .filter(|a| a.drawable)
        .map(|a| a.entity)
        .collect::<Vec<_>>();
    client_depth::check_timeline(
        proof.schema,
        &proof.passes,
        serde_json::from_value(frame["endpoint_checks"].clone())?,
    )?;
    let mask = client_depth::restore(&dir.join("depth"), &proof.passes, &active, 1280, 720)?;
    let bounds = dataset::bounds(&mask);
    if let Some(selection) = &proof.selection {
        ensure!(
            selection
                .excluded
                .iter()
                .all(|actor| !bounds.contains_key(actor))
                && proof
                    .color_patches
                    .iter()
                    .flatten()
                    .all(|p| !selection.excluded.contains(&p.entity)),
            "Unselected actor left visible pixels in an event"
        );
    }
    let Some(&(bbox, pixels)) = bounds.get(&id) else {
        return Ok(None);
    };
    if bounds.len() != 1 || !clear_subject(proof, id, bbox) {
        return Ok(None);
    }
    Ok(Some(
        json!({"entity":id,"serial":serial,"bbox":bbox,"pixels":pixels,
        "visibility_sha256":frame["visibility_sha256"],"visible_actors":bounds.len()}),
    ))
}

#[test]
#[ignore = "requires REPLAYLAB_DEADHEAD_BATCH with the two recorded 160831926 Deadhead controls"]
fn recorded_deadheads_have_their_original_body_and_no_walker() -> Result<()> {
    use crate::{install::sha, read};
    use std::{env, path::PathBuf};
    let root =
        PathBuf::from(env::var_os("REPLAYLAB_DEADHEAD_BATCH").context("Missing event study")?);
    let home = PathBuf::from(env::var_os("REPLAYLAB_HOME").context("Missing ReplayLab home")?);
    let units = npc::Catalog::current(&home)?;
    let study: Value = read(&root.join("event-plan.json"))?;
    assert_eq!(study["match_id"], 160831926);
    assert_eq!(study["render_classes"], json!(["deadhead"]));
    for (view, tick, id, serial, bbox, pixels) in [
        (0, 3296, 3267, 13, [653, 348, 701, 403], 1790),
        (1, 41480, 3615, 289, [668, 318, 700, 358], 883),
    ] {
        let row = &study["rows"][view as usize];
        assert_eq!(row["tick"], tick);
        let dir = root.join(format!("view-{view:06}/capture"));
        let frame: Value = read(&dir.join("frame.json"))?;
        let file = dir.join("visibility.json");
        let proof: Proof = read(&file)?;
        let measured = deadhead(&dir, &frame, &proof, row, &units)?.context("No measured skull")?;
        assert_eq!(
            measured,
            json!({"entity":id,"serial":serial,"bbox":bbox,"pixels":pixels,
            "visibility_sha256":sha(&file)?,"visible_actors":1})
        );
        for (field, value) in [
            ("/serial", json!(serial + 1)),
            ("/event/state", json!(73)),
            ("/event/hp", json!(0)),
            ("/event/lifetime/messages", json!([])),
        ] {
            let mut changed = row.clone();
            *changed.pointer_mut(field).unwrap() = value;
            assert!(deadhead(&dir, &frame, &proof, &changed, &units).is_err());
        }
    }
    Ok(())
}
