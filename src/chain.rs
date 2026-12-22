//! Keep visually reviewed manual imports distinct from replays verified by
//! two console captures. No paths or console text leave the local review area.
use crate::*;
use anyhow::Context;
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Clock {
    match_id: u32,
    demo_sha256: String,
    frame_sha256: String,
    receipt_sha256: String,
    source_sha256: String,
    before_sha256: String,
    arrived_sha256: String,
    from: u32,
    engine_from: u32,
    tick: u32,
    engine: u32,
}

fn digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())
}

/// Match ID, replay digest and the demo clock verified by this receipt.
impl Clock {
    pub(crate) fn recording(&self) -> (u32, &str, u32) {
        (self.match_id, &self.demo_sha256, self.tick)
    }

    pub fn check(&self, group: &str, hash: &str) -> Result<()> {
        ensure!(
            self.match_id != 0
                && group == format!("match-{}", self.match_id)
                && self.frame_sha256 == hash
                && self.from > 0
                && self.tick.saturating_sub(self.from) >= 128
                && self.engine_from.checked_add(self.tick - self.from) == Some(self.engine),
            "Inconsistent replay clock or source"
        );
        let hashes = [
            &self.source_sha256,
            &self.before_sha256,
            &self.arrived_sha256,
        ];
        ensure!(
            hashes.iter().all(|h| digest(h))
                && hashes
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    == 3
                && digest(hash)
                && digest(&self.demo_sha256)
                && digest(&self.receipt_sha256),
            "Malformed or duplicate capture evidence"
        );
        Ok(())
    }
}

fn field(v: &Value, k: &str) -> Result<String> {
    Ok(v[k]
        .as_str()
        .filter(|x| digest(x))
        .with_context(|| format!("Missing hash {k}"))?
        .into())
}

fn alignment(
    data: &Value,
    receipt: &Value,
    hash: &str,
    group: &str,
    receipt_hash: String,
) -> Result<Clock> {
    let c = &data["clock_proof"];
    let mid: u32 = serde_json::from_value(data["match_id"].clone())?;
    let shots = receipt["shots"].as_array().context("No proof shots")?;
    ensure!(
        receipt["state"] == "pending_pixel_review"
            && receipt["match_id"] == mid
            && receipt["demo_sha256"] == data["demo_sha256"]
            && shots
                .iter()
                .filter(|v| v["source_hash"] == c["source_hash"])
                .count()
                == 1
            && shots.contains(c),
        "Capture is absent from the source receipt or was changed"
    );
    field(receipt, "sheet_sha256")?;
    field(c, "queue_sha256")?;
    field(c, "calibration_sha256")?;
    let row = &data["requested"];
    // Older positive captures predate the embedded queue snapshot.
    // Negative examples always require this additional evidence.
    ensure!(
        c.get("requested")
            .map_or_else(|| row["identity"] != "empty_scene", |v| v == row),
        "The camera row differs from the verified receipt"
    );
    let start: readout::Reading = serde_json::from_value(c["before"].clone())?;
    let end: readout::Reading = serde_json::from_value(c["arrived"].clone())?;
    let pose = capture::verify_pose(row, end.pose.as_deref())?.context("Missing verified pose")?;
    ensure!(
        c["numeric_step"] == start.step(row)?
            && data["source_hash"] == c["source_hash"]
            && data["png_hash"] == hash
            && data["view"] == "clean"
            && row["mode"] == "fly"
            && data["dimensions"] == serde_json::json!([2560, 1440])
            && c["row"].is_u64()
            && c["row"] == data["queue_row"]
            && data["reported_pose"] == serde_json::to_value(pose)?
            && data["from"] == start.tick
            && data["reported_demo_tick"] == end.tick
            && data["reported_engine_tick"] == end.engine,
        "Clock evidence does not describe this frame"
    );
    end.verify(row, start.tick)?;
    let margins = c["margin_change"]
        .as_array()
        .context("Missing screen margins")?;
    ensure!(
        margins.len() == 2
            && margins.iter().zip([1_179_900, 604_800]).all(|(m, n)| {
                m["pixels"] == n
                    && m["mean"].as_f64().is_some_and(|x| (0.0..2.5).contains(&x))
                    && m["changed_fraction"]
                        .as_f64()
                        .is_some_and(|x| (0.0..0.035).contains(&x))
            }),
        "Scene continuity is unverified"
    );
    let clock = Clock {
        match_id: mid,
        demo_sha256: field(receipt, "demo_sha256")?,
        frame_sha256: hash.into(),
        receipt_sha256: receipt_hash,
        source_sha256: field(c, "source_hash")?,
        before_sha256: field(c, "before_sha256")?,
        arrived_sha256: field(c, "arrived_sha256")?,
        from: start.tick,
        engine_from: start.engine,
        tick: end.tick,
        engine: end.engine,
    };
    clock.check(group, hash)?;
    Ok(clock)
}

/// Validate a receipt before annotation. This gives proposals evidence of
/// alignment only. Export calls compare() as well and still requires a review.
pub(crate) fn pending(dir: &Path) -> Result<Value> {
    let source = dir.join("pending.json");
    let r = dir
        .parent()
        .context("Missing batch root")?
        .join("receipt.json");
    let d = install::sha(&source)?;
    let rh = install::sha(&r)?;
    let data: Value = read(&source)?;
    let hash = install::sha(&dir.join("frame.png"))?;
    let group = format!("match-{}", data["match_id"]);
    alignment(&data, &read(&r)?, &hash, &group, rh.clone())?;
    ensure!(
        d == install::sha(&source)? && rh == install::sha(&r)?,
        "Capture changed"
    );
    Ok(data)
}
/// Research timing and reference backgrounds do not certify a class or a box.
/// Keep these checks separate from pending(), which also serves diagnostics.
pub(crate) fn check_training_row(row: &Value) -> Result<()> {
    let identity = row["identity"]
        .as_str()
        .context("Missing camera identity")?;
    ensure!(
        matches!(row.get("research_only"), None | Some(Value::Bool(false)))
            && row["event"].is_null()
            && !matches!(
                identity,
                "background_reference"
                    | "deadhead"
                    | "pickup"
                    | "orb_open"
                    | "orb_closed"
                    | "orb_boundary"
                    | "orb_window"
            ),
        "Research frames cannot become training data"
    );
    Ok(())
}

#[test]
fn keep_studies_and_references_out_of_review_and_export() {
    use serde_json::json;
    for identity in [
        "background_reference",
        "deadhead",
        "pickup",
        "orb_open",
        "orb_closed",
        "orb_boundary",
        "orb_window",
    ] {
        assert!(check_training_row(&json!({"identity":identity})).is_err());
    }
    for identity in ["hero_3", "medic_amber", "empty_scene"] {
        assert!(check_training_row(&json!({"identity":identity})).is_ok());
        assert!(check_training_row(&json!({"identity":identity,"research_only":false})).is_ok());
        for v in [json!(true), json!("false"), json!(null), json!(1)] {
            assert!(check_training_row(&json!({"identity":identity,"research_only":v})).is_err());
        }
        // Even when a nested flag is missing, a study is still a study.
        for ev in [
            json!({"research_only":true}),
            json!({}),
            json!({"research_only":false}),
        ] {
            assert!(check_training_row(&json!({"identity":identity,"event":ev})).is_err());
        }
    }
}

fn compare(
    data: &Value,
    receipt: &Value,
    s: &dataset::Sample,
    record: &Value,
    receipt_hash: String,
) -> Result<Clock> {
    let clock = alignment(data, receipt, &s.hash, &s.group, receipt_hash)?;
    ensure!(
        s.view == "fly"
            && record["match_id"] == clock.match_id
            && record["demo_sha256"] == clock.demo_sha256,
        "Review source mismatch"
    );
    let decisions = record["decisions"].as_array().context("Missing review")?;
    check_training_row(&data["requested"])?;
    let empty = data["requested"]["identity"] == "empty_scene";
    ensure!(
        empty == s.objects.is_empty(),
        "An empty example needs an explicit camera and review"
    );
    let status = review::confirmed_status(empty);
    ensure!(
        decisions.iter().any(|d| d["frame_sha256"] == s.hash
            && d["tick"] == clock.tick
            && d["disposition"] == status),
        "Capture and decision ticks differ"
    );
    Ok(clock)
}

pub(crate) fn load(s: &dataset::Sample) -> Result<Option<Clock>> {
    if s.evidence != "reviewed" {
        return Ok(None);
    }
    let dir = s.image.parent().context("Missing capture folder")?;
    let p = dir.join("pending.json");
    let r = dir
        .parent()
        .context("Missing captures")?
        .join("receipt.json");
    if !p.try_exists()? && !r.try_exists()? {
        return Ok(None);
    }
    let data: Value = read(&p)?;
    // Older ingest receipts can contain operator transcriptions. Never promote them.
    if data.get("clock_proof").is_none() {
        if r.try_exists()? {
            let v: Value = read(&r)?;
            ensure!(
                v.get("sheet_sha256").is_none() || v.get("shots").is_none(),
                "Missing clock from verified batch"
            );
        }
        return Ok(None);
    }
    let origin = s.origin.as_ref().context("Missing review decisions")?;
    let hash = install::sha(&r)?;
    let result = compare(&data, &read(&r)?, s, &read(&origin.file)?, hash.clone())?;
    ensure!(
        install::sha(&r)? == hash && install::sha(&origin.file)? == origin.sha256,
        "Evidence changed while reading"
    );
    Ok(Some(result))
}

#[test]
fn stamp_rejects_repeated_screens_clock_drift_and_mislabeled_matches() -> Result<()> {
    let mut stamp = Clock {
        match_id: 103,
        demo_sha256: "1".repeat(64),
        frame_sha256: "2".repeat(64),
        receipt_sha256: "3".repeat(64),
        source_sha256: "4".repeat(64),
        before_sha256: "5".repeat(64),
        arrived_sha256: "6".repeat(64),
        from: 100,
        engine_from: 875,
        tick: 228,
        engine: 1003,
    };
    let hash = stamp.frame_sha256.clone();
    stamp.check("match-103", &hash)?;
    assert!(stamp.check("match-104", &hash).is_err());
    assert!(stamp.check("match-103", &"9".repeat(64)).is_err());
    stamp.engine += 1;
    assert!(stamp.check("match-103", &hash).is_err());
    stamp.engine -= 1;
    stamp.before_sha256 = stamp.source_sha256.clone();
    assert!(stamp.check("match-103", &hash).is_err());
    stamp.tick = 9;
    assert!(stamp.check("match-103", &hash).is_err());
    Ok(())
}
