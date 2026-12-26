use crate::{events, preview, transient::Evidence};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const STATE: &str = "replaylab-review.json";
#[derive(Serialize, Deserialize)]
pub struct Class {
    pub key: String,
    pub name: String,
    pub group: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Label {
    pub key: String,
    pub bbox: [u32; 4],
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_xywh: Option<String>,
}
#[derive(Serialize, Deserialize)]
pub struct Frame {
    pub path: PathBuf,
    pub boxes: Vec<Label>,
    pub confirmed: bool,
    pub split: String,
    group: String,
    hash: String,
    #[serde(default)]
    evidence: Option<Evidence>,
}
#[derive(Serialize, Deserialize)]
pub struct Project {
    #[serde(skip)]
    pub root: PathBuf,
    pub classes: Vec<Class>,
    pub frames: Vec<Frame>,
    pub selected: BTreeSet<String>,
    pub current: usize,
}
pub fn valid(key: &str) -> bool {
    key.len() <= 96
        && key.starts_with(|c: char| c.is_ascii_lowercase())
        && key
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        && !matches!(key, "true" | "false" | "null" | "yes" | "no" | "on" | "off")
}
pub fn hash(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
pub fn catalogue() -> Result<Vec<Class>> {
    let keys: Vec<String> = serde_json::from_str(include_str!("../../studio/classes.json"))?;
    let titles: BTreeMap<String, String> =
        serde_json::from_str(include_str!("../../studio/titles-6965.json"))?;
    let mut list = Vec::new();
    for k in keys {
        let group = match k.split('_').next() {
            Some("hero") => "Heroes",
            Some("trooper") => "Troopers",
            Some("summon") => "Summons",
            _ => "Neutrals",
        };
        list.push(Class {
            name: titles[&k].clone(),
            key: k,
            group: group.into(),
        });
    }
    list.extend(serde_json::from_str::<Vec<Class>>(include_str!(
        "../../studio/catalog.json"
    ))?);
    Ok(list)
}
fn read_json(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
fn scan(root: &Path, frames: &mut Vec<Frame>, depth: usize) -> Result<()> {
    ensure!(depth < 20, "Choose the image or dataset folder directly");
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if !matches!(
                entry.file_name().to_str(),
                Some(
                    "previews"
                        | "labels"
                        | "work"
                        | "depth"
                        | "capture"
                        | "review"
                        | "target"
                        | ".git"
                )
            ) {
                scan(&path, frames, depth + 1)?;
            }
        } else if kind.is_file()
            && matches!(
                path.extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .as_str(),
                "png" | "jpg" | "jpeg"
            )
        {
            let file = entry.file_name().to_string_lossy().to_lowercase();
            if file == "ids.png" || file.starts_with("frame.") && file != "frame.png" {
                continue;
            }
            let mut group = String::new();
            let pending = path.with_file_name("pending.json");
            if file == "frame.png" && pending.exists() {
                let meta = read_json(&pending)?;
                if let Some(id) = meta["match_id"].as_u64() {
                    group = id.to_string()
                }
            }
            let split = path
                .ancestors()
                .filter_map(|p| p.file_name()?.to_str())
                .find(|s| matches!(*s, "train" | "val" | "test"))
                .unwrap_or("train")
                .to_string();
            let digest = hash(&fs::read(&path)?);
            let manifest = path.with_file_name("orb-shots.json");
            if group.is_empty() && manifest.is_file() {
                group = hash(&fs::read(manifest)?);
            }
            if group.is_empty() {
                group = digest.clone()
            }
            frames.push(Frame {
                path,
                hash: digest,
                evidence: None,
                group,
                split,
                confirmed: false,
                boxes: vec![],
            });
        }
    }
    Ok(())
}

pub fn split_ok(s: &str) -> bool {
    matches!(s, "train" | "val" | "test")
}
pub fn dataset(root: &Path) -> PathBuf {
    if root.join("for-review/review-classes.json").is_file() {
        root.join("for-review")
    } else if root.join("dataset/classes.json").is_file() {
        root.join("dataset")
    } else {
        root.to_owned()
    }
}
impl Project {
    pub fn open(root: &Path) -> Result<Self> {
        let root = dataset(root).canonicalize()?;
        let state = root.join(STATE);
        if state.exists() {
            let mut p: Self = serde_json::from_slice(&fs::read(state)?)?;
            p.root = root;
            ensure!(p.current < p.frames.len(), "Invalid saved frame");
            let keys = p
                .classes
                .iter()
                .map(|k| k.key.clone())
                .collect::<BTreeSet<_>>();
            ensure!(
                keys.len() == p.classes.len()
                    && keys.iter().all(|k| valid(k))
                    && p.selected.is_subset(&keys),
                "Invalid saved classes"
            );
            for f in &p.frames {
                let (w, h) = image::image_dimensions(&f.path)?;
                for item in &f.boxes {
                    let [l, t, r, b] = item.bbox;
                    ensure!(
                        keys.contains(&item.key) && l < r && t < b && r <= w && b <= h,
                        "Invalid saved box"
                    );
                }
                ensure!(
                    f.path.canonicalize()?.starts_with(&p.root) && split_ok(&f.split),
                    "Invalid saved path or split"
                );
            }
            return Ok(p);
        }
        let mut p = Self {
            root,
            classes: catalogue()?,
            frames: vec![],
            selected: BTreeSet::new(),
            current: 0,
        };
        if p.root.join("classes.json").exists() {
            let names: Vec<String> =
                serde_json::from_slice(&fs::read(p.root.join("classes.json"))?)?;
            for key in &names {
                if !p.classes.iter().any(|c| c.key == *key) {
                    p.add_class(key)?;
                }
                ensure!(p.selected.insert(key.clone()), "Duplicate class")
            }
            let choice = p.root.join("review-classes.json");
            if choice.is_file() {
                let requested: Vec<String> = serde_json::from_slice(&fs::read(choice)?)?;
                ensure!(
                    !requested.is_empty()
                        && requested
                            .iter()
                            .all(|key| p.classes.iter().any(|c| c.key == *key)),
                    "Unknown review class"
                );
                p.classes.sort_by_key(|c| {
                    requested
                        .iter()
                        .position(|k| k == &c.key)
                        .unwrap_or(usize::MAX)
                });
                let count = requested.len();
                p.selected = requested.into_iter().collect();
                ensure!(count == p.selected.len(), "Duplicate selection");
            }
            let audit = fs::read_to_string(p.root.join("audit.jsonl"))?;
            for line in audit.lines() {
                let row: Value = serde_json::from_str(line)?;
                let split = row["split"].as_str().context("Missing split")?;
                let id = row["id"].as_str().context("Missing id")?;
                ensure!(
                    split_ok(split)
                        && !id.is_empty()
                        && id
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
                    "Bad image ID"
                );
                let path = p.root.join("images").join(split).join(format!("{id}.png"));
                let label = p.root.join("labels").join(split).join(format!("{id}.txt"));
                let txt = fs::read_to_string(label)?;
                let digest = hash(&fs::read(&path)?);
                ensure!(
                    row["image"] == digest && row["labels"] == hash(txt.as_bytes()),
                    "Changed pair {id}"
                );
                let (w, h) = image::image_dimensions(&path)?;
                let mut boxes = vec![];
                for l in txt.lines() {
                    let item = preview::Label::parse(l, names.len())?;
                    boxes.push(Label {
                        key: names[item.cls].clone(),
                        bbox: item.rect(w, h),
                        source: "imported".into(),
                        original_xywh: Some(
                            l.split_whitespace().skip(1).collect::<Vec<_>>().join(" "),
                        ),
                    })
                }
                let group = row["match"]
                    .as_u64()
                    .map(|m| m.to_string())
                    .or_else(|| row["group"].as_str().map(String::from))
                    .context("Missing match")?;
                p.frames.push(Frame {
                    path,
                    boxes,
                    split: split.into(),
                    confirmed: false,
                    group,
                    hash: digest,
                    evidence: row["mask"]
                        .as_str()
                        .map(|mask| Evidence::Measured { mask: mask.into() }),
                });
            }
            if p.root.join("events.json").is_file() {
                let mut splits = BTreeMap::new();
                for f in &p.frames {
                    ensure!(
                        splits
                            .insert(f.group.clone(), f.split.clone())
                            .is_none_or(|s| s == f.split),
                        "Mixed split for a replay"
                    );
                }
                let rows: Vec<Value> =
                    serde_json::from_slice(&fs::read(p.root.join("events.json"))?)?;
                for row in rows {
                    let id = row["id"].as_str().context("Missing event ID")?;
                    let split = row["split"].as_str().context("Missing split")?;
                    let group = row["match"]
                        .as_u64()
                        .context("Missing recording")?
                        .to_string();
                    ensure!(
                        split_ok(split)
                            && !id.is_empty()
                            && id
                                .bytes()
                                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                            && splits
                                .insert(group.clone(), split.into())
                                .is_none_or(|s| s == split),
                        "Invalid event ID or split"
                    );
                    let path = p.root.join("events").join(split).join(format!("{id}.png"));
                    let proposal = row["receipt"]
                        .as_str()
                        .context("Missing receipt")?
                        .to_owned();
                    let kind = events::proposal(&path, &group, &proposal)?;
                    let digest = hash(&fs::read(&path)?);
                    ensure!(
                        row["image"] == digest
                            && row["class"] == kind.key()
                            && p.selected.contains(kind.key()),
                        "Changed event target"
                    );
                    p.frames.push(Frame {
                        path,
                        hash: digest,
                        group,
                        split: split.into(),
                        confirmed: false,
                        boxes: vec![],
                        evidence: Some(Evidence::Manual { proposal }),
                    });
                }
            }
        } else {
            scan(&p.root, &mut p.frames, 0)?;
            p.frames.sort_by(|a, b| a.path.cmp(&b.path));
            p.selected
                .extend(["soul_ready".to_owned(), "deadhead".to_owned()]);
        }
        ensure!(!p.frames.is_empty(), "No clean PNG or JPEG images found");
        Ok(p)
    }
    pub fn save(&self) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(&mut tmp, self)?;
        tmp.flush()?;
        tmp.persist(self.root.join(STATE))?;
        Ok(())
    }
    pub fn add_class(&mut self, key: &str) -> Result<()> {
        ensure!(valid(key), "Use a lowercase class key, e.g. summon_drone");
        ensure!(
            !self.classes.iter().any(|c| c.key == key),
            "Class already listed"
        );
        self.classes.push(Class {
            key: key.into(),
            name: key.replace('_', " "),
            group: "Custom".into(),
        });
        Ok(())
    }
    pub fn set_split(&mut self, split: &str) {
        let group = self.frames[self.current].group.clone();
        for f in self.frames.iter_mut().filter(|f| f.group == group) {
            f.split = split.into()
        }
    }
    pub fn suggest(&mut self) -> Result<usize> {
        let f = &mut self.frames[self.current];
        let n = f.boxes.len();
        for (key, bbox) in events::suggest(&f.path)? {
            if self.selected.contains(&key)
                && !f.boxes.iter().any(|b| b.key == key && b.bbox == bbox)
            {
                f.boxes.push(Label {
                    key,
                    bbox,
                    original_xywh: None,
                    source: "suggested".into(),
                });
                f.confirmed = false;
            }
        }
        Ok(f.boxes.len() - n)
    }
    pub fn export(&self, out: &Path) -> Result<usize> {
        ensure!(!out.exists(), "Choose a new export folder");
        let keys = self
            .classes
            .iter()
            .filter(|c| self.selected.contains(&c.key))
            .map(|c| c.key.clone())
            .collect::<Vec<_>>();
        ensure!(
            !keys.is_empty() && keys.iter().all(|k| valid(k)),
            "Select at least one class"
        );
        let stage = tempfile::tempdir_in(
            out.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?;
        let dest = stage.path();
        let mut audit = fs::File::create(dest.join("audit.jsonl"))?;
        let mut seen = BTreeSet::new();
        let mut groups = BTreeMap::new();
        let mut splits = BTreeSet::new();
        fs::create_dir(dest.join("previews"))?;
        for (i, f) in self.frames.iter().enumerate().filter(|(_, f)| f.confirmed) {
            let s = &f.split;
            ensure!(
                split_ok(s) && groups.insert(&f.group, s).is_none_or(|old| old == s),
                "Mixed split for a replay"
            );
            let bytes = fs::read(&f.path)?;
            ensure!(hash(&bytes) == f.hash, "Changed image {}", f.path.display());
            let im = image::load_from_memory(&bytes)?.to_rgb8();
            let (w, h) = im.dimensions();
            ensure!(
                seen.insert(hash(im.as_raw())),
                "Repeated image {}",
                f.path.display()
            );
            let id = format!("review-{i:06}");
            let png = dest.join("images").join(s).join(format!("{id}.png"));
            let label = dest.join("labels").join(s).join(format!("{id}.txt"));
            for file in [&png, &label] {
                fs::create_dir_all(file.parent().unwrap())?;
            }
            let target = match &f.evidence {
                Some(Evidence::Manual { proposal }) => {
                    Some(events::proposal(&f.path, &f.group, proposal)?)
                }
                _ => None,
            };
            let mut txt = String::new();
            let mut marks = vec![];
            let mut labels = vec![];
            for b in &f.boxes {
                let Some(idx) = keys.iter().position(|k| *k == b.key) else {
                    continue;
                };
                let [l, t, r, d] = b.bbox;
                ensure!(l < r && r <= w && t < d && d <= h, "Box outside frame {i}");
                if matches!(b.key.as_str(), "deadhead" | "soul_ready") && f.evidence.is_some() {
                    let kind = target.context("Use an event capture for transient labels")?;
                    ensure!(b.key == kind.key(), "Different event target");
                    events::validate_box(&f.path, kind, b.bbox, &im)?;
                }
                let line = if let Some(raw) = &b.original_xywh {
                    ensure!(!raw.contains(['\r', '\n']), "Invalid imported label");
                    format!("{idx} {raw}")
                } else {
                    format!(
                        "{idx} {:.10} {:.10} {:.10} {:.10}",
                        (r as f64 + l as f64) / (2. * w as f64),
                        (d as f64 + t as f64) / (2. * h as f64),
                        (r - l) as f64 / w as f64,
                        (d - t) as f64 / h as f64
                    )
                };
                ensure!(
                    !txt.lines().any(|s| s == line),
                    "Duplicate label in frame {i}"
                );
                let mark = preview::Label::parse(&line, keys.len())?;
                ensure!(
                    mark.rect(w, h) == b.bbox,
                    "Saved coordinates differ from the displayed box"
                );
                marks.push(mark);
                txt.push_str(&line);
                txt.push('\n');
                labels.push(b);
            }
            if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                fs::write(&png, bytes)?
            } else {
                im.save(&png)?
            }
            fs::write(label, &txt)?;
            preview::draw(im, &marks, &keys, &keys)
                .save(dest.join(format!("previews/{s}-{id}.png")))?;
            writeln!(
                audit,
                "{}",
                json!({"id":id,"split":s,"group":f.group,"image":hash(&fs::read(png)?),"labels":hash(txt.as_bytes()),"boxes":labels,"reviewed":true,"evidence":f.evidence})
            )?;
            splits.insert(s.as_str());
        }
        drop(audit);
        ensure!(!seen.is_empty(), "Confirm frames before export");
        fs::write(dest.join("classes.json"), serde_json::to_vec_pretty(&keys)?)?;
        fs::write(dest.join("data.yaml"), yaml(&keys, &splits))?;
        fs::rename(dest, out)?;
        Ok(seen.len())
    }
}
pub fn yaml(keys: &[String], splits: &BTreeSet<&str>) -> String {
    let mut y = String::new();
    for s in ["train", "val", "test"] {
        if splits.contains(s) {
            y.push_str(&format!("{s}: images/{s}\n"))
        }
    }
    y.push_str("names:\n");
    for (i, k) in keys.iter().enumerate() {
        y.push_str(&format!("  {i}: '{k}'\n"))
    }
    y
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reopen_select_and_export() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let src = root.join("skull.png");
        image::RgbImage::new(240, 160).save(&src)?;
        let mut p = Project::open(root)?;
        p.selected = ["deadhead".into()].into();
        p.frames[0].boxes = vec![
            Label {
                key: "deadhead".into(),
                bbox: [60, 40, 180, 120],
                original_xywh: None,
                source: "manual".into(),
            },
            Label {
                key: "hero_1".into(),
                bbox: [0, 0, 80, 40],
                original_xywh: None,
                source: "manual".into(),
            },
        ];
        let out = root.join("export");
        assert!(p.export(&out).is_err());
        assert!(!out.exists());
        p.frames[0].confirmed = true;
        p.save()?;
        let p = Project::open(root)?;
        assert_eq!(p.export(&out)?, 1);
        assert_eq!(
            fs::read_to_string(out.join("labels/train/review-000000.txt"))?,
            "0 0.5000000000 0.5000000000 0.5000000000 0.5000000000\n"
        );
        assert_eq!(
            fs::read(&src)?,
            fs::read(out.join("images/train/review-000000.png"))?
        );
        assert_ne!(
            fs::read(&src)?,
            fs::read(out.join("previews/train-review-000000.png"))?
        );
        assert_eq!(Project::open(&out)?.frames[0].boxes.len(), 1);
        fs::write(&src, "changed")?;
        assert!(p.export(&root.join("changed")).is_err());
        Ok(())
    }
    #[test]
    fn retain_subpixel_edges_on_import_and_reexport() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        image::RgbImage::new(640, 640).save(root.join("frame.png"))?;
        let mut p = Project::open(root)?;
        p.selected = ["deadhead".into()].into();
        let line = "0 0.250781250 0.500781250 0.125000000 0.087500000";
        let f = &mut p.frames[0];
        f.confirmed = true;
        f.boxes.push(Label {
            key: "deadhead".into(),
            bbox: preview::Label::parse(line, 1)?.rect(640, 640),
            source: "imported".into(),
            original_xywh: Some(line[2..].into()),
        });
        let source = root.join("first");
        p.export(&source)?;
        let mut q = Project::open(&source)?;
        q.frames[0].confirmed = true;
        q.save()?;
        let out = root.join("second");
        Project::open(&source)?.export(&out)?;
        assert_eq!(
            fs::read_to_string(out.join("labels/train/review-000000.txt"))?,
            format!("{line}\n")
        );
        q.frames[0].boxes[0].bbox[0] += 1;
        assert!(q.export(&root.join("inconsistent")).is_err());
        Ok(())
    }
    #[test]
    fn studio_events_need_pixels_and_a_decision() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let image = root.join("events/train/orb.png");
        fs::create_dir_all(image.parent().unwrap())?;
        fs::write(root.join("classes.json"), "[]")?;
        fs::write(
            root.join("review-classes.json"),
            r#"["deadhead","soul_ready","hero_1"]"#,
        )?;
        fs::write(root.join("audit.jsonl"), "")?;
        let mut pixels = image::RgbImage::new(1280, 720);
        for y in 344..376 {
            for x in 624..656 {
                pixels.put_pixel(x, y, image::Rgb([5, 220, 190]));
            }
        }
        pixels.save(&image)?;
        let digest = hash(&fs::read(&image)?);
        let receipt = json!({"match_id":17,"demo_sha256":"a".repeat(64),"png_hash":digest,
            "reported_demo_tick":2000,"reported_engine_tick":2100,"view":"clean","dimensions":[1280,720],
            "evidence":{"kind":"proposal","queue":"b".repeat(64),"capture":"c".repeat(64)},
            "requested":{"tick":2000,"engine":2100,"identity":"orb_window","mode":"fly",
            "target":15,"serial":7,"clear":15,"mask":0,"foreground":0,"other_candidates":0,
            "center":[0.5,0.5],"event":{"clock_seconds":32.0,"launch":{"entity":15,"serial":7,
            "launch":9,"start":30.0,"open":31.0,"close":33.0,"first_net":2000,"last_net":2140}}}});
        let publish = |v: &Value| -> Result<()> {
            let bytes = serde_json::to_vec(v)?;
            fs::write(image.with_extension("json"), &bytes)?;
            fs::write(
                root.join("events.json"),
                serde_json::to_vec(
                    &json!([{"id":"orb","split":"train","match":17,"class":"soul_ready","image":digest,"receipt":hash(&bytes)}]),
                )?,
            )?;
            Ok(())
        };
        for (field, bad) in [
            ("/requested/event/clock_seconds", json!(30.5)),
            ("/requested/event/clock_seconds", json!(33.0)),
            ("/requested/event/launch/serial", json!(6)),
            ("/requested/event/launch/last_net", json!(2101)),
            ("/requested/foreground", json!(1)),
            ("/requested/mask", json!(1)),
            ("/requested/other_candidates", json!(1)),
        ] {
            let mut changed = receipt.clone();
            *changed.pointer_mut(field).unwrap() = bad;
            publish(&changed)?;
            assert!(Project::open(root).is_err(), "{field}");
        }
        publish(&receipt)?;
        let skull = root.join("events/val/skull.png");
        fs::create_dir_all(skull.parent().unwrap())?;
        let mut pixels = image::RgbImage::new(1280, 720);
        for x in 626..654 {
            for y in 346..374 {
                pixels.put_pixel(x, y, image::Rgb([x as u8, y as u8, 120]));
            }
        }
        pixels.save(&skull)?;
        let mut deadhead = receipt.clone();
        let skull_hash = hash(&fs::read(&skull)?);
        deadhead["png_hash"] = json!(skull_hash);
        deadhead["match_id"] = json!(18);
        deadhead["demo_sha256"] = json!("d".repeat(64));
        deadhead["requested"]["identity"] = json!("deadhead");
        deadhead["requested"]["event"] = json!({"state":2,"hp":8,"lifetime":{"entity":15,"serial":7,"launch":null,"messages":[{
            "channel":"damage","in_stream":true,"attacker_kind":"CCitadelPlayerPawn","damage_type":1,
            "team":2,"attacker_team":3,"skull_state":2,"health_lost":3,"server_net":2101,"callback_net":2100}]}});
        let bytes = serde_json::to_vec(&deadhead)?;
        fs::write(skull.with_extension("json"), &bytes)?;
        let mut rows = read_json(&root.join("events.json"))?;
        rows.as_array_mut().unwrap().push(json!({"id":"skull","split":"val","match":18,"class":"deadhead","image":skull_hash,"receipt":hash(&bytes)}));
        fs::write(root.join("events.json"), serde_json::to_vec(&rows)?)?;
        let mut p = Project::open(root)?;
        assert!(p.frames[0].boxes.is_empty());
        assert_eq!(p.suggest()?, 1);
        let out = root.join("export");
        assert!(p.export(&out).is_err());
        p.frames[0].confirmed = true;
        let shell = p.frames[0].boxes[0].bbox;
        p.frames[0].boxes[0].bbox = [590, 330, 690, 390];
        assert!(p.export(&out).is_err());
        p.frames[0].boxes[0].bbox = shell;
        p.current = 1;
        assert_eq!(p.suggest()?, 0);
        p.frames[1].confirmed = true;
        p.frames[1].boxes.push(Label {
            key: "deadhead".into(),
            bbox: [10, 10, 20, 20],
            source: "manual".into(),
            original_xywh: None,
        });
        assert!(p.export(&out).is_err());
        p.frames[1].boxes[0].bbox = [626, 346, 654, 374];
        p.save()?;
        let p = Project::open(root)?;
        assert_eq!(p.export(&out)?, 2);
        assert_eq!(
            read_json(&out.join("classes.json"))?,
            json!(["deadhead", "soul_ready", "hero_1"])
        );
        assert!(fs::read_to_string(out.join("labels/train/review-000000.txt"))?.starts_with("1 "));
        assert_eq!(
            hash(&fs::read(out.join("images/train/review-000000.png"))?),
            digest
        );
        assert_eq!(crate::platform::package(&out, &root.join("review.zip"))?, 2);
        fs::write(image.with_extension("json"), "{}")?;
        assert!(p.export(&root.join("changed")).is_err());
        Ok(())
    }
    #[test]
    fn no_unknown_keys() -> Result<()> {
        let keys = catalogue()?;
        let set = keys.iter().map(|c| c.key.as_str()).collect::<BTreeSet<_>>();
        assert_eq!(keys.len(), set.len());
        assert!(set.iter().all(|k| valid(k)));
        for k in [
            "soul_ready",
            "deadhead",
            "walker",
            "neutral_midboss",
            "summon_bishop",
            "hero_81",
        ] {
            assert!(set.contains(k))
        }
        Ok(())
    }
}
