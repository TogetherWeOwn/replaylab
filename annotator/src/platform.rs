use crate::{data, events, preview};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
};
use zip::{ZipWriter, write::SimpleFileOptions};

#[path = "volumes.rs"]
pub mod volumes;

fn checked(root: &Path, rel: &str, expected: &str) -> Result<Vec<u8>> {
    let path = root.join(rel);
    ensure!(
        path.canonicalize()?.starts_with(root),
        "File outside dataset"
    );
    let bytes = fs::read(path)?;
    ensure!(
        data::hash(&bytes) == expected,
        "File differs from audit: {rel}"
    );
    Ok(bytes)
}
pub fn package(folder: &Path, output: &Path) -> Result<usize> {
    Ok(archive(folder, output)?.counts.iter().sum())
}

pub struct Manifest {
    pub classes: Vec<String>,
    pub counts: [usize; 3],
    pub annotations: usize,
    pub labeled: usize,
    pub fingerprint: String,
}

pub fn archive(folder: &Path, output: &Path) -> Result<Manifest> {
    ensure!(
        output
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("zip"))
            && !output.exists(),
        "Choose a new .zip file"
    );
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let tmp = tempfile::NamedTempFile::new_in(parent)?;
    let mut zip = ZipWriter::new(tmp);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let manifest = validate(
        folder,
        |name, bytes| {
            zip.start_file(name, options)?;
            zip.write_all(bytes)?;
            Ok(())
        },
        |_, _, _| Ok(()),
    )?;
    let tmp = zip.finish()?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(output)?;
    Ok(manifest)
}

pub fn inspect(folder: &Path) -> Result<Manifest> {
    validate(folder, |_, _| Ok(()), |_, _, _| Ok(()))
}

fn validate(
    folder: &Path,
    emit: impl FnMut(&str, &[u8]) -> Result<()>,
    pair: impl FnMut(&data::AuditRow, u64, usize) -> Result<()>,
) -> Result<Manifest> {
    ensure!(
        !crate::coverage::has_pending(folder)?,
        "Finish pending recording reviews and resume collection before packaging"
    );
    let root = data::dataset(folder).canonicalize()?;
    crate::mask_check::alongside(
        || crate::mask_check::verify_retained(&root),
        || validate_pairs(&root, emit, pair),
    )
}

fn validate_pairs(
    root: &Path,
    mut emit: impl FnMut(&str, &[u8]) -> Result<()>,
    mut pair: impl FnMut(&data::AuditRow, u64, usize) -> Result<()>,
) -> Result<Manifest> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    let mut counts = [0; 3];
    let mut annotations = 0;
    let mut labeled = 0;
    ensure!(
        !root.join("review-classes.json").try_exists()?
            && !root.join("events.json").try_exists()?
            && !root.join("events").try_exists()?,
        "Open the job in Annotate. Check all requested entities and export confirmed frames there."
    );
    let keys: Vec<String> = serde_json::from_slice(
        &fs::read(root.join("classes.json")).context("Open a completed ReplayLab dataset")?,
    )?;
    ensure!(
        !keys.is_empty()
            && keys.iter().all(|k| data::valid(k))
            && keys.iter().collect::<BTreeSet<_>>().len() == keys.len(),
        "Invalid class map"
    );
    ensure!(
        !crate::ledger::check(root, &keys)?,
        "Review legacy frames for expanded classes in Annotate before packaging"
    );
    if root.join("report.json").try_exists()? {
        let report = crate::library::read(&root.join("report.json"))?;
        ensure!(
            report.get("proposals").is_none()
                && report.get("event_schema").is_none()
                && report.get("event_holds").is_none()
                && report["review_required"] != true,
            "Unresolved review inventory"
        );
    }
    if root.join("replaylab-review.json").is_file() {
        data::Project::open(root)?;
    }
    let mut ids = BTreeSet::new();
    let mut images = BTreeSet::new();
    let mut identities = Vec::new();
    let mut frame_splits = Vec::new();
    let mut splits = BTreeSet::new();
    let mut train_labels = 0;
    for line in BufReader::new(fs::File::open(root.join("audit.jsonl"))?).lines() {
        let line = line?;
        let row: data::AuditRow = serde_json::from_str(&line)?;
        ensure!(
            row.manual.is_empty(),
            "Finish recorded state review before packaging"
        );
        // Bind reuse to the audit, including reviewed status and receipt digest.
        digest.update(data::hash(line.as_bytes()));
        let id = row.id.as_str();
        let s = row.split.as_str();
        ensure!(
            data::split_ok(s)
                && !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                && ids.insert(id.to_ascii_lowercase()),
            "Duplicate frame or invalid split"
        );
        let path = format!("images/{s}/{id}.png");
        let txt = format!("labels/{s}/{id}.txt");
        let bytes = checked(root, &path, &row.image)?;
        let annotation = checked(root, &txt, &row.labels)?;
        let labels = std::str::from_utf8(&annotation)?;
        row.check_classes(labels, &keys)?;
        crate::measurement::verify_export(root, &row, labels, &keys)?;
        let (mut replay, group) = row.identity()?;
        let (claim, event) = events::metadata(&root.join(&path), &row.image)?;
        ensure!(
            !event.is_some_and(|v| v["evidence"]["kind"] == "proposal"),
            "Cannot package an event proposal"
        );
        replay.merge(claim)?;
        digest.update(serde_json::to_vec(&replay)?);
        identities.push((replay, group));
        frame_splits.push(s.to_owned());
        let im = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?.to_rgb8();
        ensure!(
            im.width() > 9
                && im.height() > 9
                && images.insert((im.width(), im.height(), data::hash(im.as_raw()))),
            "Duplicate or too small image {id}"
        );
        let mut boxes = BTreeSet::new();
        for l in labels.lines() {
            let b = preview::Label::parse(l, keys.len())?;
            ensure!(
                boxes.insert((b.cls, b.box_yolo.map(f64::to_bits))),
                "Duplicate label in {id}"
            );
            if s == "train" {
                train_labels += 1;
            }
        }
        labeled += usize::from(!boxes.is_empty());
        annotations += boxes.len();
        counts[match s {
            "train" => 0,
            "val" => 1,
            _ => 2,
        }] += 1;
        digest.update(serde_json::to_vec(&(&path, &row.image, &row.labels))?);
        emit(&path, &bytes)?;
        emit(&txt, &annotation)?;
        pair(
            &row,
            bytes.len() as u64 + annotation.len() as u64,
            boxes.len(),
        )?;
        splits.insert(s.to_owned());
    }
    data::resolve_replays(&mut identities)?;
    let mut groups = BTreeMap::new();
    for ((_, group), split) in identities.into_iter().zip(&frame_splits) {
        ensure!(
            groups.insert(group, split).is_none_or(|old| old == split),
            "One replay occurs in more than one split"
        );
    }
    let splits = splits.iter().map(String::as_str).collect::<BTreeSet<_>>();
    ensure!(
        train_labels > 0 && splits.contains("train") && splits.contains("val"),
        "Training needs a labeled training image and a separate validation match. Test is optional."
    );
    let yaml = data::yaml(&keys, &splits);
    data::check_yaml(root, &keys, &splits)?;
    emit("data.yaml", yaml.as_bytes())?;
    digest.update(yaml.as_bytes());
    Ok(Manifest {
        classes: keys,
        counts,
        annotations,
        labeled,
        fingerprint: format!("{:x}", digest.finalize()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{Label, Project};
    fn pair(root: &Path) -> Result<[serde_json::Value; 2]> {
        fs::write(root.join("classes.json"), r#"["walker","patron_amber"]"#)?;
        fs::write(
            root.join("data.yaml"),
            "train: images/train\nval: images/val\ntest: null\nnames:\n  0: walker\n  1: patron_amber\n",
        )?;
        let mut rows = [serde_json::Value::Null, serde_json::Value::Null];
        for (i, split) in ["train", "val"].iter().enumerate() {
            let path = root.join(format!("images/{split}/a{i}.png"));
            let label = root.join(format!("labels/{split}/a{i}.txt"));
            fs::create_dir_all(path.parent().unwrap())?;
            fs::create_dir_all(label.parent().unwrap())?;
            image::RgbImage::new(32 + i as u32, 32).save(&path)?;
            let line = "0 0.5 0.5 0.25 0.25\n";
            fs::write(label, line)?;
            rows[i] = serde_json::json!({"id":format!("a{i}"), "split":split, "match":i+1,
                "image":data::hash(&fs::read(path)?), "labels":data::hash(line.as_bytes()),
                "objects":[{"class":"walker"}]});
        }
        Ok(rows)
    }

    fn archive(root: &Path, rows: &[serde_json::Value; 2]) -> Result<usize> {
        fs::write(
            root.join("audit.jsonl"),
            format!("{}\n{}\n", rows[0], rows[1]),
        )?;
        package(root, &root.join("data.zip"))
    }

    #[test]
    fn zip_excludes_unconfirmed_events() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut rows = pair(root)?;
        rows[0]["evidence"] =
            serde_json::json!({"kind":"proposal","queue":"a".repeat(64),"capture":"b".repeat(64)});
        rows[0]["reviewed"] = serde_json::json!(true);
        assert!(archive(root, &rows).is_err());
        rows[0]["evidence"] = serde_json::json!({"kind":"manual","proposal":"b".repeat(64)});
        rows[0]["reviewed"] = serde_json::json!(false);
        assert!(archive(root, &rows).is_err());
        rows[0]["reviewed"] = serde_json::json!(true);
        fs::write(root.join("events.json"), "[]")?;
        assert!(archive(root, &rows).is_err());
        fs::remove_file(root.join("events.json"))?;
        let sidecar = root.join("images/train/a0.json");
        fs::write(&sidecar,serde_json::json!({"png_hash":rows[0]["image"],"requested":{"identity":"orb_window"},"evidence":{"kind":"proposal"}}).to_string())?;
        assert!(archive(root, &rows).is_err());
        assert!(!root.join("data.zip").exists());
        Ok(())
    }

    #[test]
    fn zip_checks_both_kinds_of_class_evidence() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut rows = pair(root)?;
        fs::write(root.join("classes.json"), r#"["patron_amber","walker"]"#)?;
        fs::write(
            root.join("data.yaml"),
            "train: images/train\nval: images/val\ntest: null\nnames:\n  0: patron_amber\n  1: walker\n",
        )?;
        assert!(archive(root, &rows).is_err());
        assert!(!root.join("data.zip").exists());
        for row in &mut rows {
            row.as_object_mut().unwrap().remove("objects");
            row["boxes"] = serde_json::json!([{"key":"walker","source":"manual"}]);
        }
        assert!(archive(root, &rows).is_err());
        assert!(!root.join("data.zip").exists());
        for row in &mut rows {
            row["boxes"][0]["key"] = serde_json::json!("patron_amber");
        }
        assert_eq!(archive(root, &rows)?, 2);
        Ok(())
    }

    #[test]
    fn zip_rejects_replay_conflicts_across_audit_formats() -> Result<()> {
        use serde_json::json;
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let original = pair(root)?;
        for claims in [
            [json!({"recording":"abc"}), json!({"recording":"abc"})],
            [json!({}), json!({"group":"1"})],
            [
                json!({"recording":"abc"}),
                json!({"match":null,"group":"demo-abc"}),
            ],
            [
                json!({"recording":"abc"}),
                json!({"match":null,"group":"2","recording":"abc"}),
            ],
            [json!({}), json!({"match":null,"group":"1"})],
        ] {
            let mut rows = original.clone();
            for (row, claim) in rows.iter_mut().zip(&claims) {
                row.as_object_mut()
                    .unwrap()
                    .extend(claim.as_object().unwrap().clone());
            }
            assert!(archive(root, &rows).is_err(), "{claims:?}");
            assert!(!root.join("data.zip").exists());
        }
        let mut legacy = original;
        legacy[1].as_object_mut().unwrap().remove("match");
        legacy[1].as_object_mut().unwrap().remove("objects");
        legacy[1]["group"] = json!("legacy-b");
        assert_eq!(archive(root, &legacy)?, 2);
        Ok(())
    }

    #[test]
    fn package_reviewed_data() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        for n in 0..2 {
            image::RgbImage::new(120 + n, 120).save(root.join(format!("{n}.png")))?
        }
        let mut p = Project::open(root)?;
        p.selected = ["soul_ready".into()].into();
        for frame in &mut p.frames {
            frame.confirmed = true
        }
        p.frames[0].boxes.push(Label {
            key: "soul_ready".into(),
            bbox: [30, 30, 90, 90],
            original_xywh: None,
            source: "manual".into(),
        });
        let out = root.join("upload.zip");
        p.export(&root.join("single"))?;
        assert!(package(&root.join("single"), &out).is_err());
        assert!(!out.exists());
        p.current = 1;
        p.set_split("test");
        let test_only = root.join("test_only");
        p.export(&test_only)?;
        assert!(package(&test_only, &out).is_err());
        assert!(!out.exists());
        p.set_split("val");
        let data = root.join("pairs");
        p.export(&data)?;
        assert_eq!(package(&data, &out)?, 2);
        let mut z = zip::ZipArchive::new(fs::File::open(&out)?)?;
        assert_eq!(z.len(), 5);
        assert_eq!(z.by_name("labels/val/review-000001.txt")?.size(), 0);
        assert_eq!(
            std::io::read_to_string(z.by_name("data.yaml")?)?,
            "train: images/train\nval: images/val\nnames:\n  0: 'soul_ready'\n"
        );
        assert!(package(&data, &out).is_err());
        fs::write(data.join("labels/train/review-000000.txt"), "0 .5 .5 .2 .2")?;
        assert!(package(&data, &root.join("broken.zip")).is_err());
        Ok(())
    }
}
