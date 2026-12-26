use crate::{data, preview};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
};
use zip::{ZipWriter, write::SimpleFileOptions};

#[derive(Deserialize)]
struct Entry {
    id: String,
    split: String,
    image: String,
    labels: String,
    r#match: Option<u64>,
    group: Option<String>,
}
pub(crate) fn source_yaml(keys: &[String], splits: &BTreeSet<&str>) -> String {
    let mut s = String::new();
    for k in ["train", "val", "test"] {
        let dir = if splits.contains(k) {
            format!("images/{k}")
        } else {
            "null".into()
        };
        s += &format!("{k}: {dir}\n");
    }
    s += "names:\n";
    for (i, key) in keys.iter().enumerate() {
        s += &format!("  {i}: {key}\n")
    }
    s
}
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
    let root = data::dataset(folder).canonicalize()?;
    ensure!(
        output
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("zip"))
            && !output.exists(),
        "Choose a new .zip file"
    );
    ensure!(
        !root.join("review-classes.json").exists(),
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
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let tmp = tempfile::NamedTempFile::new_in(parent)?;
    let mut zip = ZipWriter::new(tmp);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut ids = BTreeSet::new();
    let mut images = BTreeSet::new();
    let mut groups = BTreeMap::new();
    let mut splits = BTreeSet::new();
    let mut train_labels = 0;
    for line in BufReader::new(fs::File::open(root.join("audit.jsonl"))?).lines() {
        let row: Entry = serde_json::from_str(&line?)?;
        let id = row.id;
        let s = row.split;
        ensure!(
            data::split_ok(&s)
                && !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                && ids.insert(id.to_ascii_lowercase()),
            "Duplicate frame or invalid split"
        );
        let group = row
            .r#match
            .map(|n| n.to_string())
            .or(row.group)
            .context("No replay group")?;
        ensure!(
            !group.is_empty() && groups.insert(group, s.clone()).is_none_or(|old| old == s),
            "One replay occurs in more than one split"
        );
        let path = format!("images/{s}/{id}.png");
        let txt = format!("labels/{s}/{id}.txt");
        let bytes = checked(&root, &path, &row.image)?;
        let annotation = checked(&root, &txt, &row.labels)?;
        let im = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?.to_rgb8();
        ensure!(
            im.width() > 9
                && im.height() > 9
                && images.insert((im.width(), im.height(), data::hash(im.as_raw()))),
            "Duplicate or too small image {id}"
        );
        let mut boxes = BTreeSet::new();
        for l in std::str::from_utf8(&annotation)?.lines() {
            let b = preview::Label::parse(l, keys.len())?;
            ensure!(
                boxes.insert((b.cls, b.box_yolo.map(f64::to_bits))),
                "Duplicate label in {id}"
            );
            if s == "train" {
                train_labels += 1;
            }
        }
        zip.start_file(path, options)?;
        zip.write_all(&bytes)?;
        zip.start_file(txt, options)?;
        zip.write_all(&annotation)?;
        splits.insert(s);
    }
    let splits = splits.iter().map(String::as_str).collect::<BTreeSet<_>>();
    ensure!(
        train_labels > 0 && splits.contains("train") && splits.contains("val"),
        "Training needs a labeled training image and a separate validation match. Test is optional."
    );
    let yaml = data::yaml(&keys, &splits);
    let existing = fs::read_to_string(root.join("data.yaml"))?.replace("\r\n", "\n");
    ensure!(
        existing == yaml || existing == source_yaml(&keys, &splits),
        "data.yaml differs from the exported classes or splits"
    );
    zip.start_file("data.yaml", options)?;
    zip.write_all(yaml.as_bytes())?;
    let tmp = zip.finish()?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(output)?;
    Ok(ids.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{Label, Project};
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
