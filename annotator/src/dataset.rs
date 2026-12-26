use crate::{data, library::*, preview};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
};

fn labels(keys: &[String], objects: &[Value], size: u32) -> Result<String> {
    ensure!(matches!(size, 320 | 640 | 1280), "Unsupported width");
    let (pad, h) = if size == 1280 {
        (0, 720.)
    } else {
        (560, 1280.)
    };
    let mut text = String::new();
    for obj in objects {
        let i = keys
            .iter()
            .position(|k| obj["class"] == *k)
            .context("Class outside selection")?;
        let [l, t, r, b]: [u32; 4] = serde_json::from_value(obj["bbox"].clone())?;
        ensure!(l < r && r <= 1280 && t < b && b <= 720, "Box outside image");
        text.push_str(&format!(
            "{i} {:.9} {:.9} {:.9} {:.9}\n",
            f64::from(l + r) / 2560.,
            f64::from(t + b + pad) / (2. * h),
            f64::from(r - l) / 1280.,
            f64::from(b - t) / h
        ));
    }
    Ok(text)
}

#[derive(Debug)]
pub struct NoEligibleFrames(std::path::PathBuf);
impl std::fmt::Display for NoEligibleFrames {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "No eligible frames. Inspect {}", self.0.display())
    }
}
impl std::error::Error for NoEligibleFrames {}

pub struct Export<'a> {
    root: &'a Path,
    keys: Vec<String>,
    size: u32,
    audit: fs::File,
    held: fs::File,
    images: BTreeMap<String, usize>,
    boxes: BTreeMap<String, usize>,
    skipped: BTreeMap<String, usize>,
    seen: BTreeSet<String>,
    pub events: Vec<Value>,
}
impl<'a> Export<'a> {
    pub fn new(root: &'a Path, keys: Vec<String>, size: u32) -> Result<Self> {
        save(&root.join("classes.json"), &json!(keys))?;
        Ok(Self {
            root,
            keys,
            size,
            audit: fs::File::create_new(root.join("audit.jsonl"))?,
            held: fs::File::create_new(root.join("held.jsonl"))?,
            images: BTreeMap::new(),
            boxes: BTreeMap::new(),
            skipped: BTreeMap::new(),
            seen: BTreeSet::new(),
            events: vec![],
        })
    }
    fn hold(&mut self, row: &Value, reason: &str) -> Result<()> {
        *self.skipped.entry(reason.into()).or_default() += 1;
        writeln!(
            self.held,
            "{}",
            json!({"match":row["match"],"tick":row["tick"],"view":row["view"],"reason":reason})
        )?;
        Ok(())
    }
    pub fn event(
        &mut self,
        folder: &Path,
        row: &Value,
        requested: &Value,
        key: &str,
        mid: u32,
        split: &str,
    ) -> Result<()> {
        let i = row["view"].as_u64().context("Missing view")?;
        let dir = folder.join(format!("view-{i:06}"));
        ensure!(
            read(&dir.join("result.json"))? == *row
                && row["queue"] == sha(&folder.join("event-plan.json"))?
                && row["match"] == mid,
            "Changed event row"
        );
        if row["status"] == "held" {
            return self.hold(row, row["reason"].as_str().context("Missing reason")?);
        }
        let receipt = &row["receipt"];
        let id = format!("m{mid}-{key}-{i}");
        let target = self
            .root
            .join("events")
            .join(split)
            .join(format!("{id}.png"));
        fs::create_dir_all(target.parent().unwrap())?;
        ensure!(
            (row["status"] == "proposal"
                || (row["status"] == "measured" && receipt["measurement"].is_object()))
                && row["class"] == key
                && receipt["requested"] == *requested
                && receipt["evidence"]["queue"] == row["queue"]
                && receipt["evidence"]["capture"] == sha(&dir.join("capture/frame.json"))?,
            "Changed event"
        );
        if receipt["measurement"].is_object()
            && let Err(e) = crate::measurement::verify(&dir, key)
        {
            return self.hold(row, &format!("{key} measurement held: {e:#}"));
        }
        fs::copy(dir.join("capture/frame.png"), &target)?;
        let file = target.with_extension("json");
        save(&file, receipt)?;
        let digest = sha(&file)?;
        ensure!(
            crate::events::proposal(&target, &mid.to_string(), &digest)?.key() == key,
            "Wrong event"
        );
        self.events.push(json!({
            "id":id,"match":mid,"split":split,"class":key,"image":receipt["png_hash"],"receipt":digest,
            "view":i,"recording":receipt["demo_sha256"],"tick":requested["tick"],"engine":requested["engine"],
            "target":requested["target"],"serial":requested["serial"]
        }));
        Ok(())
    }
    pub fn measured(
        &mut self,
        batch: &Path,
        row: &Value,
        source: &Value,
        recording: &str,
        split: &str,
    ) -> Result<()> {
        let mid = row["match"].as_u64().context("Missing match")?;
        let view = row["view"].as_u64().context("Missing view")?;
        let dir = batch.join(mid.to_string()).join(format!("view-{view:06}"));
        ensure!(read(&dir.join("result.json"))? == *row, "Changed result");
        if !matches!(
            row["status"].as_str(),
            Some("awaiting_visual_review" | "review_color_effects")
        ) {
            return self.hold(
                row,
                row["reason"]
                    .as_str()
                    .or(row["status"].as_str())
                    .context("Missing status")?,
            );
        }
        let review = dir.join("review");
        let capture = dir.join("capture");
        let client = review.join("client.json");
        ensure!(sha(&client)? == row["sha256"], "Changed review");
        let doc = read(&client)?;
        let study = &doc["study"];
        let frame = read(&capture.join("frame.json"))?;
        let origin = &frame["source"];
        let proof = read(&capture.join("visibility.json"))?;
        ensure!(
            sha(&capture.join("frame.json"))? == row["capture_sha256"]
                && row["capture_sha256"] == study["capture"]["sha256"]
                && sha(&review.join("ids.png"))? == doc["mask"]
                && study["source"] == json!([1280, 720])
                && study["group"] == format!("match-{mid}")
                && study["recording"] == recording
                && origin["recording"] == recording
                && origin["match"] == mid
                && origin["view"] == view
                && origin["build"] == source["build"]
                && origin["version"] == source["client"]
                && origin["tick"] == row["tick"]
                && row["tick"] == study["tick"]
                && study["camera"].is_array()
                && study["camera"] == frame["frame"]["camera"]
                && study.get("practice") == Some(&Value::Null)
                && sha(&capture.join("frame.png"))? == study["image"]
                && study["image"] == frame["png_sha256"]
                && sha(&capture.join("visibility.json"))? == frame["visibility_sha256"]
                && proof["display"]["citadel_player_glow_disabled"] == true
                && proof["display"]["citadel_trooper_glow_disabled"] == true,
            "Frame or mask changed"
        );
        let objects = study["objects"].as_array().context("Missing objects")?;
        let catalog = crate::studio::entities();
        if let Some(keys) = read(&batch.join("batch.json"))?["client"].get("render_classes") {
            ensure!(
                proof["selection"]["classes"] == *keys && proof["selection"]["excluded"].is_array(),
                "Changed renderer selection"
            );
            ensure!(
                proof["color_patches"].is_array()
                    && proof["color_patches"] == study["color_patches"],
                "Missing or changed renderer effects"
            );
            ensure!(
                objects
                    .iter()
                    .all(|obj| self.keys.iter().any(|key| obj["class"] == *key)),
                "Renderer returned a deselected measured actor"
            );
        }
        ensure!(
            !objects.is_empty()
                && objects
                    .iter()
                    .all(|o| o["pixels"].as_u64().is_some_and(|n| n > 0)
                        && catalog.iter().any(|(k, _, auto)| *auto && o["class"] == *k)),
            "Unknown or invisible object"
        );
        if !study["ivy"]
            .as_array()
            .context("Missing Ivy state")?
            .is_empty()
        {
            return self.hold(row, "Ivy form needs visual review");
        }
        ensure!(
            study["color_patches"].is_null() || study["color_patches"].is_array(),
            "Invalid color patches"
        );
        for patch in study["color_patches"].as_array().into_iter().flatten() {
            let Some(obj) = objects.iter().find(|o| o["id"] == patch["entity"]) else {
                return self.hold(row, "Color only, no confirmed body");
            };
            let [l, t, r, b]: [u32; 4] = serde_json::from_value(obj["bbox"].clone())?;
            let [x, y, u, v]: [u32; 4] = serde_json::from_value(patch["bbox"].clone())?;
            if !(l <= x && x < u && u <= r && t <= y && y < v && v <= b) {
                return self.hold(row, "Effect outside the body box");
            }
        }
        let (image, digest) = match self.size {
            1280 => (review.join("frame.png"), &study["image"]),
            size => (
                review.join(format!("frame.{size}.png")),
                &doc["views"][usize::from(size == 640)],
            ),
        };
        let tick = row["tick"].as_u64().context("Missing tick")?;
        let item = json!({"id":format!("m{mid}-t{tick}-v{view}"),"match":mid,"split":split,"tick":tick,"view":view,"camera":study["camera"],"objects":objects,"recording":recording,"image":digest,"mask":doc["mask"],"review":row["sha256"],"patches":study["color_patches"]});
        self.add(&image, item)
    }
    fn add(&mut self, image: &Path, mut item: Value) -> Result<()> {
        let digest = sha(image)?;
        ensure!(item["image"] == digest, "Changed training image");
        let objects = item["objects"].as_array_mut().context("Missing objects")?;
        objects.retain(|o| self.keys.iter().any(|k| o["class"] == *k));
        if objects.is_empty() {
            return self.hold(&item, "No selected class");
        }
        let identity = json!([item["camera"], item["mask"]]).to_string();
        if self.seen.contains(&identity) || self.seen.contains(&digest) {
            return self.hold(&item, "Repeated frame or mask");
        }
        self.seen.extend([identity, digest]);
        let id = item["id"].as_str().context("Missing ID")?;
        let split = item["split"].as_str().context("Missing split")?;
        let png = self
            .root
            .join("images")
            .join(split)
            .join(format!("{id}.png"));
        let txt = self
            .root
            .join("labels")
            .join(split)
            .join(format!("{id}.txt"));
        for file in [&png, &txt] {
            fs::create_dir_all(file.parent().unwrap())?;
            ensure!(!file.exists(), "Repeated frame")
        }
        fs::copy(image, &png)?;
        let objects = item["objects"].as_array().unwrap();
        fs::write(&txt, labels(&self.keys, objects, self.size)?)?;
        *self.images.entry(split.into()).or_default() += 1;
        for obj in objects {
            *self
                .boxes
                .entry(obj["class"].as_str().unwrap().into())
                .or_default() += 1;
        }
        item["labels"] = json!(sha(&txt)?);
        writeln!(self.audit, "{item}")?;
        Ok(())
    }
    pub fn retain_empty_holds(&self, out: &Path) -> Result<()> {
        if self.images.is_empty() && self.events.is_empty() {
            let path = out.join("held.jsonl");
            let mut file = tempfile::NamedTempFile::new_in(out)?;
            std::io::copy(
                &mut fs::File::open(self.root.join("held.jsonl"))?,
                &mut file,
            )?;
            file.persist(&path)?;
            return Err(NoEligibleFrames(path).into());
        }
        Ok(())
    }
    pub fn finish(
        self,
        source: &Value,
        review: Option<&[String]>,
        render: Option<&[String]>,
    ) -> Result<Value> {
        ensure!(
            !self.images.is_empty() || !self.events.is_empty(),
            "No eligible frames"
        );
        let splits = self.images.keys().map(String::as_str).collect();
        fs::write(
            self.root.join("data.yaml"),
            data::source_yaml(&self.keys, &splits),
        )?;
        let mut report = json!({"source":source,"mode":"automatic_free_camera","size":self.size,"images":self.images,"boxes":self.boxes,"skipped":self.skipped,"reviewed_by_person":false});
        if let Some(keys) = render {
            report["render_classes"] = json!(keys);
        }
        if let Some(keys) = review {
            save(&self.root.join("review-classes.json"), &json!(keys))?;
            save(&self.root.join("events.json"), &json!(self.events))?;
            report["event_schema"] = json!(2);
            report["proposals"] = json!(self.events.len());
        }
        self.audit.sync_all()?;
        crate::ledger::write(
            self.root,
            &self.keys,
            false,
            Some(crate::ledger::Capture::from_report(&report)?),
        )?;
        save(&self.root.join("report.json"), &report)?;
        drop(self);
        Ok(report)
    }
}

fn rows(root: &Path) -> Result<impl Iterator<Item = Result<Value>>> {
    Ok(BufReader::new(fs::File::open(root.join("audit.jsonl"))?)
        .lines()
        .map(|line| Ok(serde_json::from_str(&line?)?)))
}

pub(crate) fn draw_preview(
    root: &Path,
    split: &str,
    id: &str,
    marks: &[preview::Label],
    keys: &[String],
) -> Result<()> {
    let image = root.join(format!("images/{split}/{id}.png"));
    let dir = root.join("previews");
    fs::create_dir_all(&dir)?;
    ensure!(
        dir.canonicalize()? == root.canonicalize()?.join("previews"),
        "Invalid previews folder"
    );
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    preview::draw(image::open(image)?.to_rgb8(), marks, keys, keys)
        .write_to(&mut tmp, image::ImageFormat::Png)?;
    tmp.persist(dir.join(format!("{split}-{id}.png")))?;
    Ok(())
}
pub(crate) fn check_pair_inventory(root: &Path, count: usize) -> Result<()> {
    for name in ["images", "labels"] {
        let dir = root.join(name);
        let mut n = 0;
        if dir.try_exists()? {
            for split in fs::read_dir(dir)? {
                let split = split?;
                ensure!(split.file_type()?.is_dir(), "Unexpected file");
                n += fs::read_dir(split.path())?.count();
            }
        }
        ensure!(n == count, "Untracked pair")
    }
    Ok(())
}

pub fn verify(root: &Path, draw: bool) -> Result<Value> {
    let report = read(&root.join("report.json"))?;
    let size = serde_json::from_value(report["size"].clone())?;
    let keys: Vec<String> = serde_json::from_value(read(&root.join("classes.json"))?)?;
    let held = crate::ledger::check(root, &keys)?;
    ensure!(
        held == report["review_required"].as_bool().unwrap_or(false),
        "Review hold differs from class map"
    );
    ensure!(
        (root.join("id-map.json").is_file()
            && !keys.is_empty()
            && keys.iter().all(|k| data::valid(k))
            && keys.iter().collect::<BTreeSet<_>>().len() == keys.len())
            || (keys.is_empty() && root.join("review-classes.json").is_file())
            || (!keys.is_empty() && crate::batch::selection(&keys)?.measured == keys),
        "Invalid class map"
    );
    let mut counts = BTreeMap::<String, usize>::new();
    let mut totals = BTreeMap::<String, usize>::new();
    let mut groups = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for row in rows(root)? {
        let row = row?;
        let split = row["split"].as_str().context("Missing split")?;
        let mid = row["match"].as_u64().context("Missing match")?;
        let tick = row["tick"].as_u64().context("Missing tick")?;
        let view = row["view"].as_u64().context("Missing camera")?;
        let id = format!("m{mid}-t{tick}-v{view}");
        ensure!(
            row["id"] == id
                && data::split_ok(split)
                && seen.insert(id.clone())
                && groups
                    .insert(mid, split.to_owned())
                    .is_none_or(|s| s == split),
            "Repeated frame or mixed split"
        );
        let image = root.join("images").join(split).join(format!("{id}.png"));
        let txt = root.join("labels").join(split).join(format!("{id}.txt"));
        let objects = row["objects"].as_array().context("Missing objects")?;
        let text = labels(&keys, objects, size)?;
        ensure!(
            !objects.is_empty()
                && sha(&image)? == row["image"]
                && sha(&txt)? == row["labels"]
                && fs::read_to_string(txt)?.replace("\r\n", "\n") == text,
            "Changed training pair"
        );
        *counts.entry(split.into()).or_default() += 1;
        for obj in objects {
            *totals
                .entry(obj["class"].as_str().unwrap().into())
                .or_default() += 1;
        }
        if draw {
            let marks = text
                .lines()
                .map(|line| preview::Label::parse(line, keys.len()))
                .collect::<Result<Vec<_>>>()?;
            draw_preview(root, split, &id, &marks, &keys)?;
        }
    }
    let splits = counts.keys().map(String::as_str).collect();
    ensure!(
        report["images"] == json!(counts)
            && report["boxes"] == json!(totals)
            && fs::read_to_string(root.join("data.yaml"))?.replace("\r\n", "\n")
                == data::source_yaml(&keys, &splits),
        "Inconsistent dataset report"
    );
    check_pair_inventory(root, seen.len())?;
    if let Some(entries) = crate::events::inventory(root, &report)? {
        let mut recordings = BTreeMap::new();
        for row in &entries {
            let split = row["split"].as_str().context("Missing split")?;
            let mid = row["match"].as_u64().context("Missing match")?;
            let id = row["id"].as_str().context("Missing ID")?;
            ensure!(
                data::split_ok(split)
                    && !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    && seen.insert(id.into())
                    && groups
                        .insert(mid, split.to_owned())
                        .is_none_or(|s| s == split),
                "Invalid proposal or mixed split"
            );
            let path = root.join("events").join(split).join(format!("{id}.png"));
            let kind = crate::events::proposal(
                &path,
                &mid.to_string(),
                row["receipt"].as_str().context("Missing receipt")?,
            )?;
            let receipt = read(&path.with_extension("json"))?;
            verify_recording(
                &mut recordings,
                mid,
                receipt["demo_sha256"]
                    .as_str()
                    .context("Missing recording")?,
            )?;
            crate::events::verify_job(
                root.parent().context("Missing Studio job")?,
                root,
                row,
                &path,
                kind.key(),
            )?;
            ensure!(
                row["class"] == kind.key() && row["image"] == sha(&path)?,
                "Changed proposal"
            );
        }
    }
    Ok(report)
}

pub fn filter(root: &Path, out: &Path, names: &[String], draw: bool) -> Result<()> {
    let report = verify(root, false)?;
    ensure!(
        report["review_required"] != true,
        "Review legacy images before filtering"
    );
    let review = root.join("review-classes.json");
    if review.try_exists()? {
        let selection: Vec<String> = serde_json::from_value(read(&review)?)?;
        let measured = crate::batch::selection(&selection)?.measured;
        let discarded: Vec<_> = selection
            .into_iter()
            .filter(|k| !measured.contains(k))
            .collect();
        anyhow::bail!(
            "Filtering would discard review classes {}. Finish review in Annotate",
            discarded.join(", ")
        );
    }
    ensure!(
        !root.join("events.json").try_exists()?,
        "Unresolved event manifest. Open in Annotate"
    );
    let keys = crate::batch::selection(names)?;
    let available: Vec<String> = serde_json::from_value(read(&root.join("classes.json"))?)?;
    ensure!(
        !keys.review && keys.measured.iter().all(|k| available.contains(k)),
        "Unknown filter class"
    );
    let out = std::path::absolute(out)?;
    let parent = out.parent().context("Missing parent")?;
    fs::create_dir_all(parent)?;
    ensure!(
        !out.exists() && !parent.canonicalize()?.starts_with(root.canonicalize()?),
        "Choose a new folder outside the dataset"
    );
    let tmp = tempfile::tempdir_in(parent)?;
    let mut export = Export::new(
        tmp.path(),
        keys.measured,
        serde_json::from_value(report["size"].clone())?,
    )?;
    for row in rows(root)? {
        let row = row?;
        let image = root
            .join("images")
            .join(row["split"].as_str().context("Missing split")?)
            .join(format!("{}.png", row["id"].as_str().context("Missing ID")?));
        export.add(&image, row)?;
    }
    let ignored = export
        .skipped
        .get("No selected class")
        .copied()
        .unwrap_or_default();
    let mut filtered = export.finish(&report["source"], None, None)?;
    filtered["parent"] = json!(sha(&root.join("audit.jsonl"))?);
    filtered["filtered_out"] = json!(ignored);
    filtered["skipped"] = report["skipped"].clone();
    fs::copy(root.join("held.jsonl"), tmp.path().join("held.jsonl"))?;
    fs::write(
        tmp.path().join("report.json"),
        serde_json::to_vec_pretty(&filtered)?,
    )?;
    verify(tmp.path(), draw)?;
    fs::rename(tmp.path(), out)?;
    Ok(())
}
