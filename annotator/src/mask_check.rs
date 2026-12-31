//! Cross-check exported labels against the retained 1280 × 720 renderer evidence.
use crate::{
    client_depth::{self, Mask, Pass},
    data,
    library::{read, sha},
    preview::Label,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Actor {
    entity: u16,
    hero: Option<u32>,
    drawable: bool,
}

#[derive(Deserialize)]
struct Selection {
    classes: Vec<String>,
    excluded: Vec<u16>,
}

#[derive(Deserialize)]
struct Proof {
    schema: u32,
    actors: Vec<Actor>,
    passes: Vec<Pass>,
    selection: Option<Selection>,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Bounds {
    bbox: [u32; 4],
    pixels: u64,
}

fn bounds(mask: &Mask) -> BTreeMap<u16, Bounds> {
    let mut result = BTreeMap::<u16, Bounds>::new();
    for (x, y, p) in mask.enumerate_pixels() {
        if p[0] == 0 {
            continue;
        }
        let b = result.entry(p[0]).or_insert(Bounds {
            bbox: [x, y, x + 1, y + 1],
            pixels: 0,
        });
        b.bbox[0] = b.bbox[0].min(x);
        b.bbox[2] = b.bbox[2].max(x + 1);
        b.bbox[3] = y + 1;
        b.pixels += 1;
    }
    result
}

struct Receipt {
    recording: PathBuf,
    source: PathBuf,
    selection: Option<Value>,
    depth: bool,
}

fn receipt_path(job: &Path, mid: u32, view: u64) -> Result<Receipt> {
    let wave = job.join(format!("waves/{mid}"));
    let recording = if wave.join("work").is_dir() {
        wave
    } else {
        job.to_owned()
    };
    let work = recording.join("work");
    let plan = work.join(format!("cameras-{mid}.json"));
    if !plan.try_exists()? {
        let path = format!("{mid}/view-{view:06}");
        let mut candidate = None;
        for entry in fs::read_dir(work)? {
            let item = entry?;
            let name = item.file_name();
            if name
                .to_str()
                .and_then(|n| n.strip_prefix(&format!("{mid}-")))
                .is_some_and(|s| s.len() == 5 && s.bytes().all(|b| b.is_ascii_digit()))
                && item.file_type()?.is_dir()
                && item.path().join(&path).join("review/client.json").is_file()
            {
                ensure!(candidate.is_none(), "Ambiguous archived view");
                candidate = Some(item.path());
            }
        }
        let batch = candidate.context("No original ID mask for this view")?;
        ensure!(
            !batch.join("batch.json").try_exists()?,
            "Missing original camera plan"
        );
        let source = batch.join(path);
        return Ok(Receipt {
            recording,
            depth: source.join("capture").try_exists()?,
            source,
            selection: None,
        });
    }
    let list = read(&plan)?;
    let ids = list["ids"].as_array().context("Missing recorded views")?;
    let index = ids
        .iter()
        .position(|v| *v == view)
        .context("Unknown recorded view")?;
    ensure!(
        !ids[index + 1..].contains(&json!(view)),
        "Duplicate recorded view"
    );
    let part = index / 32;
    let batch = work.join(format!("{mid}-{part:05}"));
    let config = read(&batch.join("batch.json"))?;
    let settings = &config["client"];
    ensure!(
        settings["views"] == json!(&ids[part * 32..ids.len().min(part * 32 + 32)])
            && settings.get("render_classes") == list.get("render_classes"),
        "Changed batch plan"
    );
    Ok(Receipt {
        recording,
        source: batch.join(format!("{mid}/view-{view:06}")),
        selection: settings.get("render_classes").cloned(),
        depth: true,
    })
}

fn check_pixels(
    evidence: &Value,
    proof: &Proof,
    depth: &Mask,
    final_mask: &Mask,
    required: Option<&str>,
    selection: Option<&Value>,
) -> Result<BTreeSet<String>> {
    ensure!(
        depth.dimensions() == final_mask.dimensions(),
        "Mask size mismatch"
    );
    let mut hidden = BTreeSet::new();
    let mut excluded = BTreeSet::new();
    let active = proof.actors.iter().filter(|a| a.drawable);
    if let Some(draw) = &proof.selection {
        ensure!(
            evidence["color_patches"].is_array(),
            "Missing renderer color checks"
        );
        ensure!(
            !draw.classes.is_empty()
                && selection == Some(&json!(draw.classes))
                && draw.excluded.windows(2).all(|p| p[0] < p[1]),
            "Changed renderer selection"
        );
        excluded.extend(draw.excluded.iter().copied());
        let named = draw.classes.iter().any(|k| k.starts_with("hero_"));
        let mut inventory = BTreeSet::new();
        for a in active {
            ensure!(
                inventory.insert(a.entity) && a.entity > 0,
                "Duplicate or missing actor ID"
            );
            if let Some(hero) = a.hero {
                let key = format!("hero_{hero}");
                let omitted = excluded.contains(&a.entity);
                ensure!(
                    !named || omitted != draw.classes.contains(&key),
                    "Hero {hero} differs from the pre-draw selection"
                );
                if omitted {
                    hidden.insert(key);
                } else {
                    ensure!(
                        required != Some(key.as_str()),
                        "Requested hidden hero remained drawable"
                    );
                }
            }
        }
        ensure!(
            excluded.is_subset(&inventory),
            "Unrecognized excluded actor"
        );
        ensure!(
            evidence["color_patches"]
                .as_array()
                .into_iter()
                .flatten()
                .all(|p| {
                    p["entity"]
                        .as_u64()
                        .and_then(|i| u16::try_from(i).ok())
                        .is_some_and(|id| !excluded.contains(&id))
                }),
            "Excluded actor retained color"
        );
    } else {
        ensure!(
            selection.is_none() && required.is_none(),
            "No matching pre-draw exclusion proof"
        );
    }
    let mut dropped = BTreeSet::new();
    for obj in evidence["exclusions"]
        .as_array()
        .context("Missing exclusion inventory")?
    {
        let entity: u16 = serde_json::from_value(obj["entity"].clone())?;
        ensure!(entity > 0 && dropped.insert(entity), "Invalid exclusion");
    }
    let mut additions = BTreeMap::new();
    for glass in evidence["glass"].as_array().into_iter().flatten() {
        let id: u16 = serde_json::from_value(glass["entity"].clone())?;
        let n = glass["added_pixels"]
            .as_u64()
            .context("Missing glass count")?;
        ensure!(
            n > 0
                && additions.insert(id, n).is_none()
                && evidence["objects"].as_array().is_some_and(|rows| rows
                    .iter()
                    .any(|r| r["id"] == id && r["class"] == "neutral_specimen")),
            "Unverified glass"
        );
    }
    for (&raw, &id) in depth.as_raw().iter().zip(final_mask.as_raw()) {
        ensure!(
            (raw == 0 || !excluded.contains(&raw)) && (id == 0 || !excluded.contains(&id)),
            "Excluded actor produced pixels"
        );
        if raw == id && !dropped.contains(&raw) {
            continue;
        }
        if id == 0 && dropped.contains(&raw) {
            continue;
        }
        let remaining = additions
            .get_mut(&id)
            .context("Instance mask differs from repeated depth")?;
        ensure!(raw == 0 && *remaining > 0, "Invalid glass pixels");
        *remaining -= 1;
    }
    ensure!(
        additions.values().all(|n| *n == 0),
        "Incomplete glass pixels"
    );
    Ok(hidden)
}

fn labels(
    row: &Value,
    keys: &[String],
    mask: &Mask,
    lines: &str,
    size: u32,
    unlabelled: &[&Value],
) -> Result<usize> {
    let objects = row["objects"]
        .as_array()
        .context("Missing recorded objects")?;
    let mut ids = bounds(mask);
    let mut lines = lines.lines();
    let (h, pad) = match size {
        1280 => (720., 0.),
        320 | 640 => (1280., 280.),
        _ => anyhow::bail!("Unknown training size"),
    };
    for obj in objects {
        let id: u16 = serde_json::from_value(obj["id"].clone())?;
        let found = ids.remove(&id).context("Invisible or repeated entity")?;
        let label = Label::parse(lines.next().context("Missing YOLO label")?, keys.len())?;
        ensure!(
            obj["class"] == keys[label.cls]
                && obj["bbox"] == json!(found.bbox)
                && obj["pixels"] == found.pixels,
            "Class, pixel count or recorded bounds differ from the ID mask"
        );
        let [x, y, w, b] = label.box_yolo;
        let native = [
            (x - w / 2.) * 1280.,
            (y - b / 2.) * h - pad,
            (x + w / 2.) * 1280.,
            (y + b / 2.) * h - pad,
        ];
        ensure!(
            native
                .into_iter()
                .zip(found.bbox)
                .all(|(value, edge)| (value - f64::from(edge)).abs() < 0.00001),
            "YOLO box for entity {id} differs from the original mask"
        );
    }
    ensure!(lines.next().is_none(), "Extra YOLO label");
    for obj in row["manual"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|o| o["bbox"].is_array())
    {
        let id: u16 = serde_json::from_value(obj["entity"].clone())?;
        let found = ids.remove(&id).context("Missing recorded state")?;
        ensure!(
            obj["bbox"] == json!(found.bbox) && obj["pixels"] == found.pixels,
            "Changed state proposal"
        );
    }
    for obj in unlabelled {
        let id: u16 = serde_json::from_value(obj["id"].clone())?;
        let found = ids.remove(&id).context("Missing original object")?;
        ensure!(
            obj["bbox"] == json!(found.bbox) && obj["pixels"] == found.pixels,
            "Changed original object"
        );
    }
    ensure!(ids.is_empty(), "Unaccounted pixels remain in the ID mask");
    Ok(objects.len())
}

fn read_capture(capture: &Path, row: &Value, study: &Value) -> Result<(Proof, Vec<u8>)> {
    let frame_file = fs::read(capture.join("frame.json"))?;
    let visibility = fs::read(capture.join("visibility.json"))?;
    let frame: Value = serde_json::from_slice(&frame_file)?;
    data::check_free_camera(&frame)?;
    let source = &frame["source"];
    let receipt: Value = serde_json::from_slice(&visibility)?;
    let png = fs::read(capture.join("frame.png"))?;
    ensure!(
        study["capture"]["sha256"] == data::hash(&frame_file)
            && source["match"] == row["match"]
            && source["view"] == row["view"]
            && source["tick"] == row["tick"]
            && source["recording"] == row["recording"]
            && frame["frame"]["camera"] == row["camera"]
            && frame["visibility_sha256"] == data::hash(&visibility)
            && frame["png_sha256"] == study["image"]
            && study["image"] == data::hash(&png)
            && receipt["color_patches"] == study["color_patches"],
        "Original capture differs from the review"
    );
    let proof: Proof = serde_json::from_value(receipt)?;
    client_depth::check_timeline(
        proof.schema,
        &proof.passes,
        serde_json::from_value(frame["endpoint_checks"].clone())?,
    )?;
    Ok((proof, png))
}

fn depth_check(
    capture: &Path,
    proof: &Proof,
    study: &Value,
    mask: &Mask,
    required: Option<&str>,
    selection: Option<&Value>,
) -> Result<BTreeSet<String>> {
    let active = proof
        .actors
        .iter()
        .filter(|a| a.drawable)
        .map(|a| a.entity)
        .collect::<Vec<_>>();
    let depth = client_depth::restore(&capture.join("depth"), &proof.passes, &active, 1280, 720)?;
    check_pixels(study, proof, &depth, mask, required, selection)
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
enum LabelScope {
    SelectedBeforeDraw,
    Legacy,
    PendingExpansion,
}

#[path = "retained.rs"]
mod retained;

#[derive(Default)]
struct Checked<'a> {
    saved: Option<&'a retained::Retained>,
    frames: usize,
    boxes: usize,
    depth_frames: usize,
    other_frames: usize,
    review_rows: usize,
    hidden: BTreeSet<String>,
    original_keys: BTreeMap<PathBuf, Vec<String>>,
}

impl Checked<'_> {
    fn legacy_classes(
        &mut self,
        job: &Path,
        recording: PathBuf,
        keys: &[String],
    ) -> Result<&[String]> {
        let single_job = recording == job;
        match self.original_keys.entry(recording) {
            Entry::Occupied(entry) => Ok(entry.into_mut()),
            Entry::Vacant(entry) => {
                let base = entry.key();
                let folder = if base.join("for-review/review-classes.json").is_file() {
                    "for-review"
                } else {
                    "dataset"
                };
                let old = crate::ledger::keys(&base.join(folder))?;
                let valid = if single_job {
                    keys.starts_with(&old)
                } else {
                    old.iter().all(|key| keys.contains(key))
                };
                ensure!(
                    valid,
                    "Original class IDs differ from the expanded registry"
                );
                Ok(entry.insert(old))
            }
        }
    }

    fn frame(
        &mut self,
        job: &Path,
        root: &Path,
        keys: &[String],
        row: &Value,
        required: Option<&str>,
        scope: LabelScope,
    ) -> Result<()> {
        if row.get("mask").is_none() {
            ensure!(
                row.get("view").is_none() && row.get("review").is_none(),
                "Missing ID mask reference"
            );
            self.other_frames += 1;
            if row.get("objects").is_none() && row["boxes"].is_array() {
                self.review_rows += 1;
            }
            return Ok(());
        }
        let mid: u32 = serde_json::from_value(row["match"].clone())?;
        let view = row["view"].as_u64().context("Missing view")?;
        let tick = row["tick"].as_u64().context("Missing tick")?;
        let id = format!("m{mid}-t{tick}-v{view}");
        let split = row["split"]
            .as_str()
            .filter(|s| data::split_ok(s))
            .context("Unknown split")?;
        ensure!(row["id"] == id, "Unexpected replay frame name");
        let Receipt {
            recording,
            source,
            selection,
            depth,
        } = receipt_path(job, mid, view)?;
        ensure!(
            scope != LabelScope::SelectedBeforeDraw || selection.is_some(),
            "Missing original pre-draw selection"
        );
        let review = source.join("review");
        let client = fs::read(review.join("client.json"))?;
        let ids = fs::read(review.join("ids.png"))?;
        let doc: Value = serde_json::from_slice(&client)?;
        let study = &doc["study"];
        ensure!(
            data::hash(&client) == row["review"]
                && doc["mask"] == row["mask"]
                && data::hash(&ids) == row["mask"]
                && study["group"] == format!("match-{mid}")
                && study["tick"] == tick
                && study["recording"] == row["recording"]
                && study["camera"] == row["camera"]
                && study["manual"] == row["manual"]
                && study["color_patches"] == row["patches"]
                && study["source"] == json!([1280, 720]),
            "Review or ID mask changed"
        );
        let objects = study["objects"]
            .as_array()
            .context("Missing original objects")?;
        if let Some(chosen) = &selection {
            let classes = chosen.as_array().context("Malformed draw list")?;
            ensure!(
                objects.iter().all(|obj| classes.contains(&obj["class"])),
                "Unselected object in original review"
            );
        }
        let captured = if scope == LabelScope::PendingExpansion && selection.is_none() {
            self.legacy_classes(job, recording, keys)?
        } else {
            keys
        };
        let (wanted, unlabelled): (Vec<_>, Vec<_>) = objects
            .iter()
            .partition(|obj| captured.iter().any(|k| obj["class"] == *k));
        ensure!(
            row["objects"] == json!(wanted),
            "Objects differ from the original review"
        );
        let image = fs::read(root.join("images").join(split).join(format!("{id}.png")))?;
        let (w, h) = crate::dataset::png_size(&image)?;
        let digest = match (w, h) {
            (320, 320) => &doc["views"][0],
            (640, 640) => &doc["views"][1],
            (1280, 720) => &study["image"],
            _ => anyhow::bail!("Unrecognized image dimensions"),
        };
        ensure!(
            *digest == row["image"] && row["image"] == data::hash(&image),
            "Training image differs from the review"
        );
        ensure!(
            crate::dataset::png_size(&ids)? == (1280, 720),
            "Expected a 1280 by 720 ID mask"
        );
        let capture = source.join("capture");
        let evidence = if depth || required.is_some() {
            Some(read_capture(&capture, row, study)?)
        } else {
            None
        };
        let text = fs::read_to_string(root.join("labels").join(split).join(format!("{id}.txt")))?;
        let entry = if let (Some(saved), Some((proof, _))) = (self.saved, &evidence) {
            let inputs = serde_json::to_vec(&(row, keys, &text, &selection, scope, required))?;
            let entry = saved.entry(&source, mid, &id, &inputs).ok();
            if let Some(record) = &entry
                && record.matches(&capture.join("depth"), &proof.passes)?
            {
                return Ok(());
            }
            entry
        } else {
            None
        };
        let original = image::load_from_memory_with_format(&ids, image::ImageFormat::Png)?;
        let mask = original
            .as_luma16()
            .context("Expected single-channel 16-bit pixel IDs")?;
        if let Some((proof, png)) = evidence {
            let hidden = std::thread::scope(|scope| -> Result<_> {
                let pixels = std::thread::Builder::new()
                    .spawn_scoped(scope, || crate::dataset::pixels_match(&png, &image, w))?;
                let depth =
                    depth_check(&capture, &proof, study, mask, required, selection.as_ref());
                let matched = pixels
                    .join()
                    .map_err(|_| anyhow::anyhow!("Training pixel check stopped"))??;
                ensure!(matched, crate::dataset::WRONG_PIXELS);
                depth
            })?;
            self.hidden.extend(hidden);
            self.depth_frames += 1;
        }
        self.boxes += labels(row, keys, mask, &text, w, &unlabelled)?;
        if let Some(entry) = entry {
            let _ = entry.save();
        }
        self.frames += 1;
        Ok(())
    }

    fn check_delivery(&self, root: &Path, job: &Path) -> Result<()> {
        ensure!(
            self.other_frames == 0
                || (self.other_frames == self.review_rows
                    && root.parent() == Some(job.join("revisions").as_path())
                    && root.join("revision.json").is_file()
                    && !root.join("report.json").try_exists()?),
            "Missing original free camera evidence"
        );
        Ok(())
    }
}

// A selected slide trap needs a human rectangle if it was in the scene.
// Neither a missing manual row nor an empty legacy inventory proves absence.
fn no_trap(capture: &Path, classes: &Value, expected: &Value) -> Result<bool> {
    let file = capture.join("visibility.json");
    let bytes = fs::read(file)?;
    if *expected != data::hash(&bytes) {
        return Ok(false);
    }
    let proof: Value = serde_json::from_slice(&bytes)?;
    let draw = &proof["selection"];
    let Ok(items) = serde_json::from_value::<Vec<crate::replay_types::Item>>(draw["items"].clone())
    else {
        return Ok(false);
    };
    let Some(actors) = proof["actors"].as_array() else {
        return Ok(false);
    };
    let ids: BTreeSet<_> = actors.iter().filter_map(|a| a["entity"].as_u64()).collect();
    Ok(draw["classes"] == *classes
        && ids.len() == actors.len()
        && actors
            .iter()
            .all(|a| a["kind"] != "CCitadel_Priest_SlideTrap")
        && draw["states"] == json!({})
        && !items.is_empty()
        && items.windows(2).all(|pair| pair[0].entity < pair[1].entity)
        && items.iter().all(|item| {
            (1..16384).contains(&item.entity)
                && !ids.contains(&u64::from(item.entity))
                && item.serial < 131072
                && item.drawable == item.excluded
                && item.kind != "CCitadel_Priest_SlideTrap"
                && crate::replay_types::item_kind(&item.kind)
        }))
}

pub(crate) fn trap_absent(root: &Path, report: &Value) -> Result<bool> {
    let job = root.parent().context("Missing recording job")?;
    let classes = &report["render_classes"];
    if report["source"]["client"] != 6965
        || report["source"]["build"] != 27678042
        || !classes.is_array()
        || !job.join("job.json").is_file()
    {
        return Ok(false);
    }
    let keys: Vec<String> = serde_json::from_value(read(&root.join("classes.json"))?)?;
    let mut checked = Checked::default();
    for line in BufReader::new(fs::File::open(root.join("audit.jsonl"))?).lines() {
        let row: Value = serde_json::from_str(&line?)?;
        if row.get("manual").is_some() || !row["review"].is_string() {
            return Ok(false);
        }
        let mid = serde_json::from_value(row["match"].clone())?;
        let view = row["view"].as_u64().context("Missing original view")?;
        let Receipt {
            source, selection, ..
        } = receipt_path(job, mid, view)?;
        if selection.as_ref() != Some(classes) {
            return Ok(false);
        }
        let cap = source.join("capture");
        let frame = read(&cap.join("frame.json"))?;
        if frame["source"]["version"] != 6965
            || frame["source"]["build"] != 27678042
            || !no_trap(&cap, classes, &frame["visibility_sha256"])?
        {
            return Ok(false);
        }
        checked.frame(job, root, &keys, &row, None, LabelScope::SelectedBeforeDraw)?;
    }
    let Some(events) = crate::events::inventory(root, report)? else {
        return Ok(false);
    };
    for event in &events {
        let mid: u32 = serde_json::from_value(event["match"].clone())?;
        let view = event["view"].as_u64().context("Missing event index")?;
        if event["class"] != "deadhead" {
            return Ok(false);
        }
        let dir = job.join(format!("work/{mid}-deadhead/view-{view:06}"));
        let receipt = &read(&dir.join("result.json"))?["receipt"];
        let shot = root
            .join("events")
            .join(event["split"].as_str().context("Missing event split")?)
            .join(format!("m{mid}-deadhead-{view}.json"));
        if *receipt != read(&shot)?
            || sha(&shot)? != event["receipt"]
            || !no_trap(
                &dir.join("capture"),
                classes,
                &receipt["measurement"]["visibility_sha256"],
            )?
        {
            return Ok(false);
        }
    }
    Ok(checked.depth_frames > 0 || !events.is_empty())
}

fn owner(root: &Path) -> &Path {
    if root.ends_with("dataset") || root.ends_with("for-review") {
        root.parent().unwrap_or(root)
    } else if root.parent().is_some_and(|p| p.ends_with("revisions")) {
        root.parent().and_then(Path::parent).unwrap_or(root)
    } else {
        root
    }
}

/// Run a read or a private staging write. Publish only after both checks pass.
pub(crate) fn alongside<T>(
    verify: impl FnOnce() -> Result<()> + Send,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    std::thread::scope(|scope| {
        let task = std::thread::Builder::new().spawn_scoped(scope, verify)?;
        let result = operation();
        task.join()
            .map_err(|_| anyhow::anyhow!("Retained mask check stopped"))??;
        result
    })
}

pub fn verify_stage(root: &Path, job: &Path) -> Result<()> {
    let count = if let Ok(saved) = retained::Retained::open(root, job) {
        check_retained_rows(root, job, &saved)?
    } else {
        let checked = check_rows(root, job, None)?;
        checked.check_delivery(root, job)?;
        checked.frames + checked.other_frames
    };
    crate::dataset::check_pair_inventory(root, count)
}

fn check_retained_rows(root: &Path, job: &Path, saved: &retained::Retained) -> Result<usize> {
    let (keys, label_scope) = settings(root)?;
    let rows = std::sync::Mutex::new(crate::dataset::rows(root)?);
    std::thread::scope(|scope| -> Result<usize> {
        std::thread::Builder::new()
            .spawn_scoped(scope, || std::sync::LazyLock::force(&retained::PROGRAM))?;
        let work = || -> Result<usize> {
            let mut count = 0;
            let mut checked = Checked {
                saved: Some(saved),
                ..Checked::default()
            };
            loop {
                let Some(row) = rows
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Mask check stopped"))?
                    .next()
                else {
                    break;
                };
                let row = row?;
                checked
                    .frame(job, root, &keys, &row, None, label_scope)
                    .with_context(|| format!("Mask check failed for {}", row["id"]))?;
                count += 1;
            }
            checked.check_delivery(root, job)?;
            Ok(count)
        };
        let threads = (0..3)
            .map(|_| std::thread::Builder::new().spawn_scoped(scope, work))
            .collect::<std::io::Result<Vec<_>>>()?;
        let mut count = work()?;
        for t in threads {
            count += t
                .join()
                .map_err(|_| anyhow::anyhow!("Mask check stopped"))??;
        }
        Ok(count)
    })
}

pub fn verify_retained(root: &Path) -> Result<()> {
    let resolved = root.canonicalize()?;
    let root = resolved.as_path();
    let base = owner(root);
    if base != root
        && (base.join("job.json").try_exists()?
            || base.join("work").try_exists()?
            || base.join("collection.json").try_exists()?
            || base.join("waves").try_exists()?)
    {
        verify_stage(root, base)?;
    }
    Ok(())
}

fn settings(root: &Path) -> Result<(Vec<String>, LabelScope)> {
    let keys: Vec<String> = serde_json::from_value(read(&root.join("classes.json"))?)?;
    let report = root.join("report.json");
    let map = root.join("id-map.json");
    let map = if map.try_exists()? {
        read(&map)?
    } else {
        Value::Null
    };
    let targeted = if report.try_exists()? {
        read(&report)?.get("render_classes").is_some()
    } else {
        map["capture"]["filtered"] == true
    };
    let scope = if targeted {
        LabelScope::SelectedBeforeDraw
    } else if map["review_required"] == true {
        LabelScope::PendingExpansion
    } else {
        LabelScope::Legacy
    };
    Ok((keys, scope))
}

fn check_rows(root: &Path, base: &Path, required: Option<&str>) -> Result<Checked<'static>> {
    let (keys, label_scope) = settings(root)?;
    let mut checked = Checked::default();
    for row in crate::dataset::rows(root)? {
        let row = row?;
        checked
            .frame(base, root, &keys, &row, required, label_scope)
            .with_context(|| format!("Mask check failed for {}", row["id"]))?;
    }
    Ok(checked)
}

pub fn verify(job: &Path, required: Option<&str>) -> Result<Value> {
    let root = data::dataset(job);
    let base = if job == root { owner(job) } else { job };
    let checked = check_rows(&root, base, required)?;
    ensure!(
        checked.frames > 0,
        "Choose a Studio job with retained free camera ID masks"
    );
    if let Some(key) = required {
        ensure!(
            checked.hidden.contains(key),
            "No draw proved exclusion of {key}"
        );
    }
    Ok(
        json!({"frames":checked.frames,"boxes":checked.boxes,"depth_frames":checked.depth_frames,"other_frames":checked.other_frames,"hidden_heroes":checked.hidden}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_matching_before_draw_omission_can_satisfy_require_hidden() -> Result<()> {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let data = root.join("dataset");
        let labels = data.join("labels/train");
        let images = data.join("images/train");
        let work = root.join("work");
        let batch = work.join("123-00000");
        let view = batch.join("123/view-000036");
        let review = view.join("review");
        let cap = view.join("capture");
        let depth = cap.join("depth");
        for dir in [&labels, &images, &review, &depth] {
            fs::create_dir_all(dir)?
        }
        let write =
            |path: PathBuf, value: &Value| fs::write(path, serde_json::to_vec(value).unwrap());
        let keys = json!(["hero_1", "net_ccitadel_priest_slidetrap"]);
        write(data.join("classes.json"), &json!(["hero_1"]))?;
        let draw = json!({"ids":[36],"render_classes":keys});
        write(work.join("cameras-123.json"), &draw)?;
        let settings = json!({"client":{"views":[36],"render_classes":keys}});
        write(batch.join("batch.json"), &settings)?;
        let mut mask = Mask::new(1280, 720);
        let mut foreground = vec![0u8; 1280 * 720 * 4];
        for y in 348..372 {
            for x in 630..650 {
                mask.put_pixel(x, y, image::Luma([14]));
                foreground[((y * 1280 + x) * 4) as usize] = 63;
            }
        }
        let mut passes = vec![];
        let clear = vec![0u8; foreground.len()];
        for (i, removed) in [
            vec![],
            vec![1, 2],
            vec![1],
            vec![2],
            vec![2],
            vec![1],
            vec![1, 2],
            vec![],
        ]
        .into_iter()
        .enumerate()
        {
            let omitted = removed.contains(&1);
            let pixels = if omitted { &clear } else { &foreground };
            let delta = if i == 0 || omitted {
                &foreground
            } else {
                &clear
            };
            let mut encoder = ZlibEncoder::new(vec![], Compression::fast());
            encoder.write_all(delta)?;
            let z = encoder.finish()?;
            fs::write(depth.join(format!("{i}.z")), &z)?;
            passes.push(json!({"step":72+8*i,"removed":removed,"z_sha256":data::hash(&z),"d24s8_sha256":data::hash(pixels)}));
        }
        let mut proof = json!({"schema":9,"passes":passes,"display":{"citadel_player_glow_disabled":true,"citadel_trooper_glow_disabled":true},"color_patches":[],"actors":[
        {"entity":14,"hero":1,"drawable":true},{"entity":95,"hero":6,"drawable":true}],
        "selection":{"classes":keys,"excluded":[95],"states":{},"items":[
            {"entity":54,"serial":7,"team":0,"kind":"CPhysicsProp","drawable":true,"excluded":true}
        ]}});
        write(cap.join("visibility.json"), &proof)?;
        let training = images.join("m123-t40-v36.png");
        image::RgbaImage::new(1280, 720).save(&training)?;
        fs::copy(&training, cap.join("frame.png"))?;
        let camera = json!([1, 0, 0, 0, 0, 0, 100]);
        let recording = "a".repeat(64);
        let mut frame = json!({"source":{"match":123,"view":36,"tick":40,"engine_tick":140,"pose":[1.01,0,0,0,360,0],"recording":recording,"version":6965,"build":27678042},
            "frame":{"camera":camera,"session_camera":camera,"observer_mode":4,"tick":40,"engine_tick":140,"clocks":[140,140.0,140,140]},"png_sha256":sha(&training)?,
            "visibility_sha256":sha(&cap.join("visibility.json"))?,"endpoint_checks":262});
        write(cap.join("frame.json"), &frame)?;
        mask.save(review.join("ids.png"))?;
        let objects = json!([{"id":14,"class":"hero_1","pixels":480,"bbox":[630,348,650,372]}]);
        let mut doc = json!({"mask":sha(&review.join("ids.png"))?,"study":{"source":[1280,720],
            "recording":recording,"tick":40,"camera":camera,"group":"match-123","practice":null,"ivy":[],"color_patches":[],"exclusions":[],
            "capture":{"sha256":sha(&cap.join("frame.json"))?},"image":sha(&training)?,"objects":objects}});
        write(review.join("client.json"), &doc)?;
        let mut row = json!({"id":"m123-t40-v36","match":123,"view":36,"tick":40,"recording":recording,"camera":camera,
            "patches":[],"objects":objects,"review":sha(&review.join("client.json"))?,"mask":doc["mask"],
            "image":sha(&training)?,"split":"train"});
        let label = labels.join("m123-t40-v36.txt");
        fs::write(
            &label,
            "0 0.500000000 0.500000000 0.015625000 0.033333333\n",
        )?;
        row["labels"] = json!(sha(&label)?);
        write(data.join("audit.jsonl"), &row)?;
        let checked = verify(root, Some("hero_6"))?;
        assert_eq!(checked["depth_frames"], 1);
        assert_eq!(checked["hidden_heroes"], json!(["hero_6"]));
        assert!(verify(root, Some("hero_1")).is_err());
        let mut bind = |receipt: &Value| -> Result<()> {
            write(cap.join("frame.json"), receipt)?;
            doc["study"]["capture"]["sha256"] = json!(sha(&cap.join("frame.json"))?);
            write(review.join("client.json"), &doc)?;
            row["review"] = json!(sha(&review.join("client.json"))?);
            write(data.join("audit.jsonl"), &row)?;
            let result = json!({"match":123,"view":36,"tick":40,"status":"awaiting_visual_review",
                "capture_sha256":doc["study"]["capture"]["sha256"],"sha256":row["review"]});
            write(view.join("result.json"), &result)?;
            Ok(())
        };
        fs::copy(&training, review.join("frame.png"))?;
        let export = || -> Result<bool> {
            let folder = tempfile::tempdir()?;
            let result = read(&view.join("result.json"))?;
            let profile = json!({"build":27678042,"client":6965});
            let mut out = crate::dataset::Export::new(folder.path(), vec!["hero_1".into()], 1280)?;
            out.measured(&batch, &result, &profile, &recording, "train")?;
            drop(out);
            let image = folder
                .path()
                .join("images/train/m123-t40-v36.png")
                .is_file();
            let label = folder
                .path()
                .join("labels/train/m123-t40-v36.txt")
                .is_file();
            assert_eq!(image, label);
            if !image {
                let held = read(&folder.path().join("held.jsonl"))?;
                assert_eq!(held["view"], 36);
                assert!(held["reason"].as_str().unwrap().starts_with("Frame held:"));
            }
            Ok(image)
        };
        bind(&frame)?;
        assert!(export()?);
        let mut accepted = Vec::new();
        for (field, value) in [
            ("/frame/tick", json!(39)),
            ("/frame/engine_tick", json!(139)),
            ("/frame/clocks", json!([140, 140, 140, 139.5])),
            ("/frame/clocks", Value::Null),
            ("/frame/clocks", json!([140, 140, 140])),
            ("/source/engine_tick", json!(139)),
            ("/frame/observer_mode", json!(2)),
            ("/frame/session_camera/1", json!(3)),
            ("/source/pose/0", json!(1.04)),
            ("/source/pose/4", json!(359.9)),
            ("/source/pose", Value::Null),
        ] {
            let mut bad = frame.clone();
            *bad.pointer_mut(field).unwrap() = value;
            bind(&bad)?;
            if verify(root, Some("hero_6")).is_ok() {
                accepted.push(("review", field));
            }
            if export()? {
                accepted.push(("export", field));
            }
        }
        assert!(
            accepted.is_empty(),
            "accepted invalid frames in {accepted:?}"
        );
        bind(&frame)?;
        assert!(export()?);
        verify(root, Some("hero_6"))?;
        let measured = vec!["hero_1".to_string()];
        crate::ledger::write(&data, &measured, false, None)?;
        fs::write(
            data.join("data.yaml"),
            data::source_yaml(&measured, &BTreeSet::from(["train"])),
        )?;
        write(root.join("job.json"), &json!({"classes":keys}))?;
        write(data.join("review-classes.json"), &keys)?;
        write(data.join("events.json"), &json!([]))?;
        write(
            data.join("report.json"),
            &json!({"source":{"build":27678042,"client":6965},"mode":"automatic_free_camera","size":1280,
            "images":{"train":1},"boxes":{"hero_1":1},"render_classes":keys,"event_schema":2,"proposals":0,"reviewed_by_person":false}),
        )?;
        let out = root.join("accepted");
        assert_eq!(
            data::Project::collect_wave(&data, &out)?,
            data::Decision::Confirmed
        );
        assert_eq!(
            fs::read(out.join("labels/train/m123-t40-v36.txt"))?,
            fs::read(&label)?
        );
        for inventory in [
            Value::Null,
            json!([]),
            json!([{"entity":54,"serial":7,"team":2,"kind":"CCitadel_Priest_SlideTrap","drawable":false,"excluded":false}]),
            json!([{"entity":54,"serial":7,"team":2,"kind":"CCitadel_Priest_SlideTrap","drawable":true,"excluded":false}]),
            json!([{"entity":54,"serial":7,"team":2,"kind":"Unknown","drawable":false,"excluded":false}]),
        ] {
            proof["selection"]["items"] = inventory;
            write(cap.join("visibility.json"), &proof)?;
            frame["visibility_sha256"] = json!(sha(&cap.join("visibility.json"))?);
            bind(&frame)?;
            assert!(crate::ledger::check(&data, &measured).is_err());
            fs::remove_file(data.join("id-map.json"))?;
            crate::ledger::write(&data, &measured, false, None)?;
            assert_eq!(
                data::Project::collect_wave(&data, &root.join("held"))?,
                data::Decision::Pending
            );
            assert!(!root.join("held").exists());
        }
        fs::write(depth.join("7.z"), b"corrupt")?;
        assert!(verify(root, None).is_err());
        Ok(())
    }

    #[test]
    fn an_erased_label_is_not_proof_of_a_hidden_hero() -> Result<()> {
        let mut proof = Proof {
            schema: 2,
            actors: vec![
                Actor {
                    entity: 14,
                    hero: Some(1),
                    drawable: true,
                },
                Actor {
                    entity: 95,
                    hero: Some(6),
                    drawable: true,
                },
            ],
            passes: vec![],
            selection: Some(Selection {
                classes: vec!["hero_1".into()],
                excluded: vec![95],
            }),
        };
        let selection = json!(["hero_1"]);
        let saved = Some(&selection);
        let mut evidence = json!({"color_patches":[],"exclusions":[]});
        let empty = Mask::new(4, 4);
        let hidden = Some("hero_6");
        assert!(check_pixels(&evidence, &proof, &empty, &empty, hidden, saved)?.contains("hero_6"));
        let mut depth = empty.clone();
        depth.put_pixel(1, 1, image::Luma([95]));
        assert!(check_pixels(&evidence, &proof, &depth, &empty, hidden, saved).is_err());
        assert!(check_pixels(&evidence, &proof, &depth, &depth, hidden, saved).is_err());
        evidence["color_patches"] = json!([{"entity":95}]);
        assert!(check_pixels(&evidence, &proof, &empty, &empty, hidden, saved).is_err());
        evidence["color_patches"] = json!([]);
        proof.selection.as_mut().unwrap().excluded.clear();
        assert!(check_pixels(&evidence, &proof, &empty, &empty, hidden, saved).is_err());
        proof.selection = None;
        assert!(check_pixels(&evidence, &proof, &empty, &empty, hidden, None).is_err());
        Ok(())
    }

    #[test]
    fn catch_one_pixel_errors_with_or_without_padding() -> Result<()> {
        let mut ids = Mask::new(1280, 720);
        ids.put_pixel(610, 348, image::Luma([42]));
        ids.put_pixel(669, 371, image::Luma([42]));
        let row =
            json!({"objects":[{"id":42,"class":"hero_1","pixels":2,"bbox":[610,348,670,372]}]});
        let keys = vec!["hero_1".into(), "hero_6".into()];
        for (size, height) in [(320, 1280.), (640, 1280.), (1280, 720.)] {
            let line = format!("0 0.5 0.5 0.046875 {:.9}", 24. / height);
            assert_eq!(labels(&row, &keys, &ids, &line, size, &[])?, 1);
            let shifted = line.replacen("0.5", "0.50078125", 1);
            assert!(labels(&row, &keys, &ids, &shifted, size, &[]).is_err());
            assert!(labels(&row, &keys, &ids, &line.replacen('0', "1", 1), size, &[]).is_err());
            assert!(labels(&row, &keys, &ids, "", size, &[]).is_err());
        }
        Ok(())
    }
}
