//! Draw Studio's saved YOLO text on copies of the final trainer images.
#[path = "../preview.rs"]
mod preview;

use anyhow::{Context, Result, ensure};
use image::ImageFormat;
use rayon::prelude::*;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Cursor, Write};
use std::path::Path;

#[derive(Deserialize)]
struct Frame {
    split: String,
    r#match: u64,
    tick: u64,
    view: u64,
    image: String,
    labels: String,
}

fn checked(path: &Path, hash: &str) -> Result<Vec<u8>> {
    let bytes = fs::read(path).with_context(|| path.display().to_string())?;
    ensure!(
        format!("{:x}", Sha256::digest(&bytes)) == hash,
        "Input changed: {}",
        path.display()
    );
    Ok(bytes)
}

fn draw(root: &Path, row: Frame, classes: &[String], titles: &[String]) -> Result<()> {
    let split = row.split.as_str();
    ensure!(matches!(split, "train" | "val" | "test"), "Bad split");
    let id = format!("m{}-t{}-v{}", row.r#match, row.tick, row.view);
    let png = root.join("images").join(split).join(format!("{id}.png"));
    let txt = root.join("labels").join(split).join(format!("{id}.txt"));
    let rows = checked(&txt, &row.labels)?;
    let labels = std::str::from_utf8(&rows)?
        .lines()
        .map(|s| preview::Label::parse(s, classes.len()))
        .collect::<Result<Vec<_>>>()?;
    let image = image::load_from_memory_with_format(&checked(&png, &row.image)?, ImageFormat::Png)?;
    let marked = preview::draw(image.into_rgb8(), &labels, classes, titles);
    let dir = root.join("previews");
    let path = dir.join(format!("{split}-{id}.png"));
    let mut buffer = Cursor::new(Vec::new());
    marked.write_to(&mut buffer, ImageFormat::Png)?;
    let bytes = buffer.into_inner();
    if path.exists() && fs::read(&path)? == bytes {
        return Ok(());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    tmp.write_all(&bytes)?;
    tmp.persist(path)?;
    Ok(())
}

fn render(root: &Path) -> Result<()> {
    let classes: Vec<String> = serde_json::from_slice(&fs::read(root.join("classes.json"))?)?;
    let report: serde_json::Value = serde_json::from_slice(&fs::read(root.join("report.json"))?)?;
    let names: HashMap<String, String> = if report["source"]["client"] == 6965 {
        serde_json::from_str(include_str!("../../studio/titles-6965.json"))?
    } else {
        HashMap::new()
    };
    let titles = classes
        .iter()
        .map(|k| {
            names
                .get(k)
                .unwrap_or(k)
                .trim_start_matches("Neutral ")
                .to_owned()
        })
        .collect::<Vec<_>>();
    let dir = root.join("previews");
    fs::create_dir_all(&dir)?;
    ensure!(
        dir.canonicalize()? == root.canonicalize()?.join("previews"),
        "Choose a regular previews folder inside the dataset"
    );
    let audit = BufReader::new(fs::File::open(root.join("audit.jsonl"))?);
    audit
        .lines()
        .par_bridge()
        .try_for_each(|line| draw(root, serde_json::from_str(&line?)?, &classes, &titles))
}

fn main() -> Result<()> {
    let root = std::env::args_os()
        .nth(1)
        .context("Expected dataset folder")?;
    render(Path::new(&root))
}

#[test]
fn projects_the_saved_label_in_final_image_coordinates() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(root.join("classes.json"), br#"["hero_52"]"#)?;
    fs::write(root.join("report.json"), br#"{"source":{"client":6965}}"#)?;
    fs::create_dir_all(root.join("labels/test"))?;
    fs::create_dir_all(root.join("images/test"))?;
    let txt = root.join("labels/test/m9-t3-v7.txt");
    let png = root.join("images/test/m9-t3-v7.png");
    let dest = root.join("previews/test-m9-t3-v7.png");
    let label = "0 0.75 0.5 0.5 0.25\n";
    fs::write(&txt, label)?;
    for (w, h) in [(320, 320), (640, 640), (1280, 720)] {
        image::RgbImage::new(w, h).save(&png)?;
        let before = fs::read(&png)?;
        let row = serde_json::json!({
            "split": "test", "match": 9, "tick": 3, "view": 7,
            "labels": format!("{:x}", Sha256::digest(label)),
            "image": format!("{:x}", Sha256::digest(&before)),
        });
        fs::write(root.join("audit.jsonl"), row.to_string())?;
        render(root)?;
        let out = image::open(&dest)?.into_rgb8();
        assert_eq!(out.dimensions(), (w, h));
        let color = preview::color("hero_52");
        assert_eq!(out.get_pixel(w / 2, h * 3 / 8).0, color);
        assert_eq!(out.get_pixel(w - 1, h * 5 / 8 - 1).0, color);
        assert_eq!(out.get_pixel(w * 3 / 4, h / 2).0, [0; 3]);
        assert_eq!(fs::read(&png)?, before);
        assert_eq!(fs::read_to_string(&txt)?, label);
        let stamp = dest.metadata()?.modified()?;
        render(root)?;
        assert_eq!(stamp, dest.metadata()?.modified()?);
    }
    fs::write(&txt, "0 .25 .25 .25 .25")?;
    assert!(render(root).is_err());
    Ok(())
}
