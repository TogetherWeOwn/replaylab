//! Dataset IDs are an ordered prefix. Publish complete revisions before switching the pointer.
use crate::{batch, data, dataset, library::*};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub fn active(root: &Path) -> Option<PathBuf> {
    let file = root.join("active.json");
    if !file.exists() {
        return None;
    }
    let id = read(&file)
        .ok()
        .and_then(|v| v["revision"].as_str().map(str::to_owned))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or_else(|| "invalid-revision".into());
    Some(root.join("revisions").join(id))
}
pub fn append(keys: &mut Vec<String>, more: impl IntoIterator<Item = String>) {
    let mut seen: BTreeSet<_> = keys.iter().cloned().collect();
    keys.extend(more.into_iter().filter(|k| seen.insert(k.clone())));
}

pub fn reservations(current: &[String], state: &Value) -> Result<Vec<String>> {
    let Some(value) = state.get("class_ids") else {
        return Ok(current.to_owned());
    };
    let saved: Vec<String> = serde_json::from_value(value.clone())?;
    ensure!(
        (saved.starts_with(current) || current.starts_with(&saved))
            && saved.iter().all(|key| data::valid(key))
            && saved.iter().collect::<BTreeSet<_>>().len() == saved.len(),
        "Reserved class IDs conflict with the published map"
    );
    if let Some(extra) = saved.get(current.len()..)
        && !extra.is_empty()
    {
        ensure!(
            batch::selection(extra)?.requested == extra,
            "Invalid reserved class IDs"
        );
    }
    Ok(if saved.len() > current.len() {
        saved
    } else {
        current.to_owned()
    })
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Capture {
    source: Value,
    size: u32,
    filtered: bool,
}

impl Capture {
    pub fn from_report(report: &Value) -> Result<Self> {
        let size = serde_json::from_value(report["size"].clone())?;
        ensure!(
            matches!(size, 320 | 640 | 1280) && !report["source"].is_null(),
            "Missing capture build or image size"
        );
        Ok(Self {
            source: report["source"].clone(),
            size,
            filtered: report["render_classes"]
                .as_array()
                .is_some_and(|v| !v.is_empty()),
        })
    }

    fn load(root: &Path) -> Result<Option<Self>> {
        let file = root.join("report.json");
        if file.try_exists()? {
            return Ok(Some(Self::from_report(&read(&file)?)?));
        }
        let map = root.join("id-map.json");
        if map.try_exists()? {
            return Ok(serde_json::from_value(read(&map)?["capture"].clone())?);
        }
        Ok(None)
    }
}

pub fn write(root: &Path, keys: &[String], review: bool, capture: Option<Capture>) -> Result<()> {
    let mut map = json!({"version":1,"keys":keys,"audit":sha(&root.join("audit.jsonl"))?,"review_required":review});
    if let Some(capture) = capture {
        map["capture"] = json!(capture);
    }
    save(&root.join("id-map.json"), &map)
}
pub fn check(root: &Path, keys: &[String]) -> Result<bool> {
    let file = root.join("id-map.json");
    let marker = root.join("revision.json");
    let hash_length = root
        .file_name()
        .is_some_and(|name| name.to_string_lossy().len() == 64);
    let published = hash_length && root.parent().is_some_and(|p| p.ends_with("revisions"));
    let versioned = published || marker.try_exists()?;
    if !file.try_exists()? {
        ensure!(!versioned, "Lost permanent map");
        return Ok(false);
    }
    if versioned {
        let revision = sha(&file)?;
        ensure!(
            read(&marker)? == revision && (!hash_length || root.ends_with(&revision)),
            "Dataset revision changed"
        );
    }
    let map = read(&file)?;
    if let Some(capture) = map.get("capture") {
        let _: Capture = serde_json::from_value(capture.clone())?;
        ensure!(
            !root.join("report.json").try_exists()?,
            "Conflicting capture records"
        );
    }
    ensure!(
        map["version"] == 1
            && map["keys"] == json!(keys)
            && map["audit"] == sha(&root.join("audit.jsonl"))?,
        "Dataset map or audit changed"
    );
    map["review_required"]
        .as_bool()
        .context("Missing review state")
}
pub fn replace(file: &Path, v: &Value) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(file.parent().context("Missing directory")?)?;
    serde_json::to_writer_pretty(&mut tmp, v)?;
    writeln!(tmp)?;
    tmp.as_file().sync_all()?;
    tmp.persist(file)?;
    Ok(())
}
pub fn keys(root: &Path) -> Result<Vec<String>> {
    let keys: Vec<String> = serde_json::from_value(read(&root.join("classes.json"))?)?;
    ensure!(
        !keys.is_empty()
            && keys.iter().all(|k| data::valid(k))
            && keys.iter().collect::<BTreeSet<_>>().len() == keys.len(),
        "Invalid dataset keys"
    );
    check(root, &keys)?;
    Ok(keys)
}
fn verify(root: &Path) -> Result<Vec<String>> {
    ensure!(
        !root.join("review-classes.json").exists() && !root.join("events.json").exists(),
        "Finish event review in Annotate before extending a dataset"
    );
    let keys = keys(root)?;
    // Reconcile legacy YAML, audited labels, saved imports and replay identities.
    let project = data::Project::open(root)?;
    let mut splits = BTreeMap::new();
    for frame in &project.frames {
        ensure!(
            splits
                .insert(frame.group_id(), &frame.split)
                .is_none_or(|old| old == &frame.split),
            "Conflicting saved match splits"
        );
    }
    if root.join("report.json").is_file() {
        dataset::verify(root, false)?;
    }
    Ok(keys)
}

pub fn inspect(job: &Path, draw: bool) -> Result<Value> {
    let root = data::dataset(job);
    let mut result = if root.join("report.json").try_exists()? {
        dataset::verify(&root, draw)?
    } else {
        ensure!(
            root.join("id-map.json").is_file(),
            "No confirmed export in this folder"
        );
        let keys = verify(&root)?;
        let mut images = BTreeMap::<String, usize>::new();
        let mut boxes = BTreeMap::<String, usize>::new();
        let mut seen = BTreeSet::new();
        for line in fs::read_to_string(root.join("audit.jsonl"))?.lines() {
            let row: data::AuditRow = serde_json::from_str(line)?;
            ensure!(seen.insert(row.id.to_ascii_lowercase()), "Duplicate frame");
            let text =
                fs::read_to_string(root.join(format!("labels/{}/{}.txt", row.split, row.id)))?;
            let marks = text
                .lines()
                .map(|line| crate::preview::Label::parse(line, keys.len()))
                .collect::<Result<Vec<_>>>()?;
            for label in &marks {
                *boxes.entry(keys[label.cls].clone()).or_default() += 1;
            }
            if draw {
                dataset::draw_preview(&root, &row.split, &row.id, &marks, &keys)?;
            }
            *images.entry(row.split).or_default() += 1;
        }
        ensure!(!seen.is_empty(), "No confirmed frames");
        dataset::check_pair_inventory(&root, seen.len())?;
        json!({"images":images,"boxes":boxes,"review_required":check(&root,&keys)?})
    };
    if crate::coverage::has_pending(job)? {
        result["review_required"] = json!(true);
    }
    Ok(result)
}

fn carry_png(src: &Path, dst: &Path, frozen: bool) -> Result<()> {
    fs::create_dir_all(dst.parent().context("Missing destination")?)?;
    ensure!(!dst.exists(), "Duplicate frame in wave");
    ensure!(
        src.symlink_metadata()?.file_type().is_file(),
        "Expected an ordinary PNG"
    );
    if !frozen || fs::hard_link(src, dst).is_err() {
        fs::copy(src, dst)?;
    }
    Ok(())
}

pub(crate) fn filter_confirmed(root: &Path, out: &Path, names: &[String]) -> Result<()> {
    let old = keys(root)?;
    let requested = match names {
        [k] if matches!(k.as_str(), "*" | "all" | "everything") => {
            batch::selection(names)?.requested
        }
        _ => names.to_vec(),
    };
    let chosen: BTreeSet<_> = requested.iter().collect();
    let keys: Vec<_> = old.iter().filter(|k| chosen.contains(k)).cloned().collect();
    ensure!(
        !keys.is_empty() && keys.len() == requested.len(),
        "Unknown or repeated filter class"
    );
    let ids: BTreeMap<_, _> = keys
        .iter()
        .enumerate()
        .map(|(i, k)| (k.as_str(), i))
        .collect();
    let mut capture = Capture::load(root)?;
    if keys.len() < old.len()
        && let Some(info) = &mut capture
    {
        info.filtered = false;
    }
    let mut audit = fs::File::create_new(out.join("audit.jsonl"))?;
    let mut splits = BTreeSet::new();
    for row in dataset::rows(root)? {
        let mut row = row?;
        let id = row["id"].as_str().context("Missing frame ID")?;
        let split = row["split"].as_str().context("Missing split")?.to_owned();
        let label = format!("labels/{split}/{id}.txt");
        let image = format!("images/{split}/{id}.png");
        let text = fs::read_to_string(root.join(&label))?;
        ensure!(
            row["labels"] == data::hash(text.as_bytes()),
            "Changed labels"
        );
        let mut encoded = String::new();
        for line in text.split_inclusive('\n') {
            let pos = line.find(char::is_whitespace).context("Malformed label")?;
            let key = old
                .get(line[..pos].parse::<usize>()?)
                .context("Unknown class ID")?;
            if let Some(n) = ids.get(key.as_str()) {
                encoded.push_str(&format!("{n}{}", &line[pos..]));
            }
        }
        ensure!(
            (row["boxes"].is_array()
                && (row["reviewed"] == true || row["event_original"].is_object()))
                || (capture.is_some() && row["objects"].is_array()),
            "Missing confirmed boxes or capture information"
        );
        if encoded.is_empty() {
            continue;
        }
        for (field, key) in [("objects", "class"), ("boxes", "key")] {
            if let Some(items) = row.get_mut(field).and_then(Value::as_array_mut) {
                items.retain(|v| v[key].as_str().is_some_and(|k| ids.contains_key(k)));
            }
        }
        carry_png(&root.join(&image), &out.join(image), false)?;
        fs::create_dir_all(out.join("labels").join(&split))?;
        fs::write(out.join(label), &encoded)?;
        row["labels"] = json!(data::hash(encoded.as_bytes()));
        writeln!(audit, "{row}")?;
        splits.insert(split);
    }
    drop(audit);
    ensure!(!splits.is_empty(), "No frames contain a selected class");
    if root.join("held.jsonl").try_exists()? {
        fs::copy(root.join("held.jsonl"), out.join("held.jsonl"))?;
    }
    save(&out.join("classes.json"), &json!(keys))?;
    fs::write(
        out.join("data.yaml"),
        data::yaml(&keys, &splits.iter().map(String::as_str).collect()),
    )?;
    write(out, &keys, false, capture)
}

pub fn expand(profile: &Path, job: &Path) -> Result<PathBuf> {
    let raw = read(profile)?;
    let names: Vec<String> = serde_json::from_value(raw["classes"].clone())?;
    let selected = batch::selection(&names)?.requested;
    let _capture = batch::lock(&job.join("collection"))?;
    let _lock = batch::lock(job)?;
    let dir = data::dataset(job);
    let current = verify(&dir)?;
    let checkpoint = job.join("collection.json");
    let state = if checkpoint.try_exists()? {
        read(&checkpoint)?
    } else {
        Value::Null
    };
    let mut keys = reservations(&current, &state)?;
    append(&mut keys, selected.clone());
    if let Some(matches) = raw["matches"].as_array() {
        for line in fs::read_to_string(dir.join("audit.jsonl"))?.lines() {
            let row: Value = serde_json::from_str(line)?;
            if matches.contains(&row["match"]) {
                let contains = |profile: &Value, key: &str| {
                    profile[key]
                        .as_array()
                        .is_some_and(|ids| ids.contains(&row["match"]))
                };
                let saved = &state["splits"][row["match"].to_string()];
                let explicit = |profile: &Value| -> Result<Option<&'static str>> {
                    match (contains(profile, "validation"), contains(profile, "test")) {
                        (true, true) => anyhow::bail!("Overlapping holdouts"),
                        (true, false) => Ok(Some("val")),
                        (false, true) => Ok(Some("test")),
                        _ => Ok(None),
                    }
                };
                let requested = explicit(&raw)?;
                let original = explicit(&state["config"])?;
                ensure!(
                    original.is_none() || original == requested,
                    "Expansion cannot move an existing match"
                );
                let split = requested.or_else(|| saved.as_str()).unwrap_or("train");
                ensure!(
                    row["split"] == split && (saved.is_null() || saved == split),
                    "Expansion cannot move an existing match"
                );
            }
        }
    }
    let dest = if keys == current {
        crate::mask_check::verify_retained(&dir)?;
        dir
    } else {
        publish(job, Some(&dir), None, &keys)?
    };
    replace(&job.join("active-classes.json"), &json!(selected))?;
    Ok(dest)
}

pub fn add_wave(job: &Path, wave: &Path, selection: &[String]) -> Result<PathBuf> {
    let _lock = batch::lock(job)?;
    let dir = data::dataset(job);
    let previous = dir.join("classes.json").exists().then_some(dir.as_path());
    let mut keys = if let Some(root) = previous {
        verify(root)?
    } else {
        vec![]
    };
    append(&mut keys, selection.to_vec());
    append(&mut keys, verify(wave)?);
    publish(job, previous, Some(wave), &keys)
}

fn publish(
    job: &Path,
    previous: Option<&Path>,
    wave: Option<&Path>,
    keys: &[String],
) -> Result<PathBuf> {
    let roots = previous.into_iter().chain(wave).collect::<Vec<_>>();
    let first = roots[0];
    let mut capture = Capture::load(first)?;
    let mut report = if roots.iter().all(|r| r.join("report.json").is_file()) {
        Some(read(&first.join("report.json"))?)
    } else {
        None
    };
    let mut needs_review = false;
    let mut images = BTreeMap::<String, usize>::new();
    let mut boxes = BTreeMap::<String, usize>::new();
    let mut seen = BTreeMap::new();
    let mut groups = BTreeMap::new();
    let versions = job.join("revisions");
    fs::create_dir_all(&versions)?;
    let tmp = tempfile::tempdir_in(&versions)?;
    let out = tmp.path();
    let mut audit = fs::File::create_new(out.join("audit.jsonl"))?;
    let mut held = fs::File::create_new(out.join("held.jsonl"))?;
    let all: BTreeSet<_> = keys.iter().collect();
    let by_name: BTreeMap<_, _> = keys.iter().enumerate().map(|(i, k)| (k, i)).collect();
    for root in roots {
        let old = self::keys(root)?;
        let frozen = previous == Some(root)
            && root.parent() == Some(versions.as_path())
            && root.join("revision.json").is_file();
        needs_review |= check(root, &old)?;
        let origin = Capture::load(root)?;
        let expands = !all.is_subset(&old.iter().collect());
        needs_review |= expands && !origin.as_ref().is_some_and(|c| c.filtered);
        match (&mut capture, origin) {
            (Some(known), Some(info)) => {
                ensure!(
                    info.source == known.source && info.size == known.size,
                    "Mixed game builds or sizes"
                );
                known.filtered &= info.filtered;
            }
            (None, None) => {}
            _ => anyhow::bail!("Cannot verify recording build and size for this combination"),
        }
        let holds = root.join("held.jsonl");
        if holds.is_file() {
            held.write_all(&fs::read(holds)?)?;
        }
        for line in fs::read_to_string(root.join("audit.jsonl"))?.lines() {
            let mut row: Value = serde_json::from_str(line)?;
            let id = row["id"].as_str().context("Missing frame ID")?.to_owned();
            let split = row["split"].as_str().context("Missing split")?.to_owned();
            let group = row
                .get("match")
                .filter(|v| !v.is_null())
                .unwrap_or(&row["group"])
                .to_string();
            ensure!(
                groups
                    .insert(group, split.clone())
                    .is_none_or(|s| s == split),
                "A recording crossed holdouts"
            );
            let image = PathBuf::from(format!("images/{split}/{id}.png"));
            let label = PathBuf::from(format!("labels/{split}/{id}.txt"));
            let text = fs::read_to_string(root.join(&label))?;
            let mut encoded = String::new();
            if previous == Some(root) {
                encoded.push_str(&text);
            }
            for entry in text
                .split_inclusive('\n')
                .filter(|_| previous != Some(root))
            {
                let pos = entry.find(char::is_whitespace).context("Malformed label")?;
                let key = old
                    .get(entry[..pos].parse::<usize>()?)
                    .context("Unknown class ID")?;
                let n = by_name.get(key).context("Would discard an existing ID")?;
                encoded.push_str(&format!("{n}{}", &entry[pos..]));
            }
            row["labels"] = json!(data::hash(encoded.as_bytes()));
            let identity = (row["image"].clone(), row["labels"].clone(), split.clone());
            if let Some(prior) = seen.insert(id.clone(), identity.clone()) {
                ensure!(prior == identity, "Existing frame changed");
                continue;
            }
            carry_png(&root.join(&image), &out.join(&image), frozen)?;
            fs::create_dir_all(out.join(&label).parent().unwrap())?;
            fs::write(out.join(label), encoded)?;
            let preview = PathBuf::from(format!("previews/{split}-{id}.png"));
            if root.join(&preview).is_file() {
                carry_png(&root.join(&preview), &out.join(preview), frozen)?;
            }
            *images.entry(split).or_default() += 1;
            for obj in row["objects"].as_array().into_iter().flatten() {
                *boxes
                    .entry(obj["class"].as_str().context("Missing class")?.into())
                    .or_default() += 1;
            }
            if previous == Some(root) {
                writeln!(audit, "{line}")?
            } else {
                writeln!(audit, "{row}")?
            }
        }
    }
    drop(audit);
    drop(held);
    save(&out.join("classes.json"), &json!(keys))?;
    let splits = images.keys().map(String::as_str).collect();
    let yaml = if let Some(r) = &mut report {
        if !capture.as_ref().is_some_and(|c| c.filtered) {
            r.as_object_mut()
                .context("Malformed report")?
                .remove("render_classes");
        }
        r["images"] = json!(images);
        r["boxes"] = json!(boxes);
        r["review_required"] = json!(needs_review);
        save(&out.join("report.json"), r)?;
        data::source_yaml(keys, &splits)
    } else {
        data::yaml(keys, &splits)
    };
    fs::write(out.join("data.yaml"), yaml)?;
    write(
        out,
        keys,
        needs_review,
        capture.filter(|_| report.is_none()),
    )?;
    let revision = sha(&out.join("id-map.json"))?;
    save(&out.join("revision.json"), &json!(revision))?;
    verify(out)?;
    let dest = versions.join(&revision);
    if dest.try_exists()? {
        ensure!(
            sha(&dest.join("id-map.json"))? == revision && verify(&dest)? == keys,
            "Revision changed"
        );
        crate::mask_check::verify_retained(&dest)?;
    } else {
        crate::mask_check::verify_retained(out)?;
        fs::rename(out, &dest)?;
    }
    replace(&job.join("active.json"), &json!({"revision":revision}))?;
    Ok(dest)
}
