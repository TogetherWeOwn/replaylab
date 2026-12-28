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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    excluded: bool,
    pub split: String,
    group: String,
    hash: String,
    #[serde(default)]
    evidence: Option<Evidence>,
    #[serde(default)]
    replay: events::Replay,
}
#[derive(Serialize, Deserialize)]
pub struct Project {
    #[serde(skip)]
    pub root: PathBuf,
    pub classes: Vec<Class>,
    pub frames: Vec<Frame>,
    pub selected: BTreeSet<String>,
    pub current: usize,
    #[serde(default)]
    source_classes: Option<Vec<String>>,
    #[serde(default, skip_serializing)]
    permanent_ids: Vec<String>,
    #[serde(default)]
    review_manifest: Option<String>,
    #[serde(default, skip_serializing)]
    review_decision: Option<String>,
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

pub(crate) fn check_free_camera(receipt: &Value) -> Result<()> {
    let source = &receipt["source"];
    let frame = &receipt["frame"];
    let tick = u32::deserialize(&source["tick"]).context("Missing recording tick")?;
    let engine = u32::deserialize(&source["engine_tick"]).context("Missing engine tick")?;
    let clocks = <[f64; 4]>::deserialize(&frame["clocks"]).context("Missing frame clocks")?;
    ensure!(
        tick >= 9
            && engine >= tick
            && frame["tick"] == tick
            && frame["engine_tick"] == engine
            && clocks == [f64::from(engine); 4],
        "Rendered frame and recording times disagree"
    );
    let pose = <[f64; 6]>::deserialize(&source["pose"]).context("Missing requested pose")?;
    let camera = <[f64; 7]>::deserialize(&frame["camera"]).context("Missing free camera")?;
    let session =
        <[f64; 7]>::deserialize(&frame["session_camera"]).context("Missing session camera")?;
    ensure!(
        frame["observer_mode"] == 4
            && camera == session
            && camera[6] > 0.
            && camera[6] < 179.
            && pose.iter().all(|n| n.abs() <= 65536.)
            && pose[..3] != [0.; 3]
            && (-89.0..=89.0).contains(&pose[3])
            && pose[4].abs() <= 360.
            && pose[5] == 0.
            && (0..3).map(|i| (camera[i] - pose[i]).powi(2)).sum::<f64>() < 0.03f64.powi(2)
            && (3..6).all(|i| ((camera[i] - pose[i] + 180.).rem_euclid(360.) - 180.).abs() < 0.05),
        "Free camera differs from requested pose"
    );
    Ok(())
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
    list.extend(crate::replay_types::catalog().iter().map(|row| Class {
        key: row.key.clone(),
        name: row.name.clone(),
        group: row.group.clone(),
    }));
    Ok(list)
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
            let split = path
                .ancestors()
                .filter_map(|p| p.file_name()?.to_str())
                .find(|s| matches!(*s, "train" | "val" | "test"))
                .unwrap_or("train")
                .to_string();
            let digest = hash(&fs::read(&path)?);
            frames.push(Frame {
                path,
                group: digest.clone(),
                hash: digest,
                evidence: None,
                replay: events::Replay::default(),
                split,
                confirmed: false,
                excluded: false,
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
    if let Some(active) = crate::ledger::active(root) {
        return active;
    }
    if root.join("for-review/review-classes.json").is_file() {
        root.join("for-review")
    } else if root.join("dataset/classes.json").is_file() {
        root.join("dataset")
    } else {
        root.to_owned()
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Decision {
    Pending,
    Confirmed,
    Excluded,
}

impl Frame {
    pub(crate) fn decision(&self) -> Decision {
        if self.excluded {
            Decision::Excluded
        } else if self.confirmed {
            Decision::Confirmed
        } else {
            Decision::Pending
        }
    }

    pub(crate) fn decide(&mut self, decision: Decision) {
        self.confirmed = decision == Decision::Confirmed;
        self.excluded = decision == Decision::Excluded;
    }

    pub(crate) fn pending(&self) -> bool {
        self.decision() == Decision::Pending
    }

    pub(crate) fn group_id(&self) -> &str {
        &self.group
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
            ensure!(
                p.permanent_ids.iter().collect::<BTreeSet<_>>().len() == p.permanent_ids.len()
                    && p.permanent_ids.iter().all(|k| keys.contains(k)),
                "Invalid saved ID map"
            );
            for f in &p.frames {
                ensure!(!(f.confirmed && f.excluded), "Conflicting frame decisions");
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
            if p.frames
                .iter()
                .any(|f| matches!(f.evidence, Some(Evidence::Manual { .. })))
            {
                if let Some(saved) = &p.review_decision {
                    ensure!(
                        Some(saved) == p.decision()?.as_ref(),
                        "Saved event decisions changed"
                    );
                } else {
                    // Older states did not bind confirmations to boxes or the active selection.
                    for frame in &mut p.frames {
                        if matches!(frame.evidence, Some(Evidence::Manual { .. })) {
                            frame.decide(Decision::Pending);
                        }
                    }
                }
            }
            let source = p.source_project()?;
            p.refresh(source.as_ref())?;
            if let Some(source) = source {
                p.source_classes = source.source_classes;
                p.review_manifest = source.review_manifest;
            }
            p.export_ids()?;
            p.classes
                .extend(catalogue()?.into_iter().filter(|c| !keys.contains(&c.key)));
            return Ok(p);
        }
        let mut p = Self::import(root)?;
        p.refresh(None)?;
        Ok(p)
    }

    fn refresh(&mut self, source: Option<&Project>) -> Result<()> {
        let identities = self.provenance(source)?;
        for (f, (replay, group)) in self.frames.iter_mut().zip(identities) {
            f.replay = replay;
            f.group = group;
        }
        Ok(())
    }

    fn import(root: PathBuf) -> Result<Self> {
        let mut p = Self {
            source_classes: None,
            permanent_ids: vec![],
            review_manifest: None,
            review_decision: None,
            root,
            classes: catalogue()?,
            frames: vec![],
            selected: BTreeSet::new(),
            current: 0,
        };
        if p.root.join("classes.json").exists() {
            let names: Vec<String> =
                serde_json::from_slice(&fs::read(p.root.join("classes.json"))?)?;
            crate::ledger::check(&p.root, &names)?;
            let audit = fs::read_to_string(p.root.join("audit.jsonl"))?;
            let rows = audit
                .lines()
                .map(serde_json::from_str)
                .collect::<serde_json::Result<Vec<AuditRow>>>()?;
            let splits = rows.iter().map(|row| row.split.as_str()).collect();
            check_yaml(&p.root, &names, &splits)?;
            let mut known: BTreeSet<_> = p.classes.iter().map(|c| c.key.clone()).collect();
            for key in &names {
                if known.insert(key.clone()) {
                    p.add_class(key)?;
                }
                ensure!(p.selected.insert(key.clone()), "Duplicate class")
            }
            let choice = p.root.join("review-classes.json");
            if choice.is_file() {
                let requested: Vec<String> = serde_json::from_slice(&fs::read(&choice)?)?;
                ensure!(
                    !requested.is_empty() && requested.iter().all(|key| known.contains(key)),
                    "Unknown review class"
                );
                let order: BTreeMap<_, _> =
                    requested.iter().enumerate().map(|(i, k)| (k, i)).collect();
                p.classes
                    .sort_by_cached_key(|c| order.get(&c.key).copied().unwrap_or(usize::MAX));
                let count = requested.len();
                p.selected = requested.into_iter().collect();
                ensure!(count == p.selected.len(), "Duplicate selection");
            }
            for row in rows {
                let split = row.split.as_str();
                let id = row.id.as_str();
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
                    row.image == digest && row.labels == hash(txt.as_bytes()),
                    "Changed pair {id}"
                );
                let (w, h) = image::image_dimensions(&path)?;
                let mut boxes = vec![];
                row.check_classes(&txt, &names)?;
                crate::measurement::verify_export(&p.root, &row, &txt, &names)?;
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
                for target in &row.manual {
                    ensure!(
                        choice.is_file()
                            && p.selected.contains(&target.key)
                            && crate::targets::manual(&target.key),
                        "Unconfirmed state outside its review folder"
                    );
                    if let Some([l, t, r, b]) = target.bbox {
                        ensure!(
                            l < r && r <= 1280 && t < b && b <= 720 && target.pixels > 0,
                            "Invalid state bounds"
                        );
                        let bbox = if (w, h) == (1280, 720) {
                            [l, t, r, b]
                        } else {
                            ensure!(w == h && matches!(w, 320 | 640), "Invalid state image");
                            preview::Label {
                                cls: 0,
                                box_yolo: [
                                    (l + r) as f64 / 2560.,
                                    (t + b + 560) as f64 / 2560.,
                                    (r - l) as f64 / 1280.,
                                    (b - t) as f64 / 1280.,
                                ],
                            }
                            .rect(w, h)
                        };
                        boxes.push(Label {
                            key: target.key.clone(),
                            bbox,
                            source: "suggested".into(),
                            original_xywh: None,
                        });
                    }
                }
                let (replay, group) = row.identity()?;
                p.frames.push(Frame {
                    replay,
                    path,
                    boxes,
                    split: split.into(),
                    confirmed: false,
                    excluded: false,
                    group,
                    hash: digest,
                    evidence: row.mask.map(|mask| Evidence::Measured { mask }),
                });
            }
            let report_path = p.root.join("report.json");
            let report: Value = if report_path.try_exists()? {
                serde_json::from_slice(&fs::read(report_path)?)?
            } else {
                Value::Null
            };
            if let Some(rows) = events::inventory(&p.root, &report)? {
                let mut splits = BTreeMap::new();
                let mut ids = BTreeSet::new();
                let mut recordings = BTreeMap::new();
                p.review_manifest = Some(hash(&serde_json::to_vec(&(
                    hash(&fs::read(p.root.join("events.json"))?),
                    hash(&fs::read(&choice)?),
                ))?));
                for f in &p.frames {
                    ensure!(
                        splits
                            .insert(f.group.clone(), f.split.clone())
                            .is_none_or(|s| s == f.split),
                        "Mixed split for a replay"
                    );
                }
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
                            && ids.insert(id.to_ascii_lowercase())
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
                    let measurement = events::verify_job(
                        p.root.parent().context("Missing event job")?,
                        &p.root,
                        &row,
                        &path,
                        kind.key(),
                    )?;
                    let capture: Value =
                        serde_json::from_slice(&fs::read(path.with_extension("json"))?)?;
                    crate::library::verify_recording(
                        &mut recordings,
                        group.parse()?,
                        capture["demo_sha256"]
                            .as_str()
                            .context("Missing replay digest")?,
                    )?;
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
                        confirmed: measurement.is_some(),
                        excluded: false,
                        boxes: measurement
                            .into_iter()
                            .map(|bbox| Label {
                                key: kind.key().into(),
                                bbox,
                                source: "depth".into(),
                                original_xywh: None,
                            })
                            .collect(),
                        replay: events::Replay::default(),
                        evidence: if measurement.is_some() {
                            Some(Evidence::Measured {
                                mask: capture["measurement"]["visibility_sha256"]
                                    .as_str()
                                    .context("Missing visibility digest")?
                                    .into(),
                            })
                        } else {
                            Some(Evidence::Manual { proposal })
                        },
                    });
                }
            }
            p.source_classes = Some(names);
        } else {
            scan(&p.root, &mut p.frames, 0)?;
            p.frames.sort_by(|a, b| a.path.cmp(&b.path));
            p.selected
                .extend(["soul_ready".to_owned(), "deadhead".to_owned()]);
        }
        ensure!(!p.frames.is_empty(), "No clean PNG or JPEG images found");
        Ok(p)
    }
    fn source_project(&self) -> Result<Option<Self>> {
        if self.source_classes.is_none()
            && !self.root.join("classes.json").exists()
            && !self.root.join("audit.jsonl").is_file()
        {
            return Ok(None);
        }
        ensure!(
            self.root.join("classes.json").is_file(),
            "Missing source classes"
        );
        let source = Self::import(self.root.clone())?;
        if let Some(names) = &self.source_classes {
            ensure!(
                Some(names) == source.source_classes.as_ref(),
                "Source classes changed"
            );
        }
        if let Some(expected) = &self.review_manifest {
            ensure!(
                source.review_manifest.as_ref() == Some(expected),
                "Event manifest or selection changed"
            );
        }
        Ok(Some(source))
    }

    fn provenance(&self, source: Option<&Project>) -> Result<Vec<(events::Replay, String)>> {
        let mut result = Vec::new();
        let originals = source
            .into_iter()
            .flat_map(|p| &p.frames)
            .map(|f| (&f.path, f))
            .collect::<BTreeMap<_, _>>();
        let mut paths = BTreeSet::new();
        if let Some(s) = source
            && s.review_manifest.is_some()
        {
            ensure!(
                s.frames.len() == self.frames.len(),
                "Saved event inventory changed"
            );
        }
        for f in &self.frames {
            ensure!(paths.insert(&f.path), "Duplicate saved frame");
            let mut replay = f.replay.clone();
            let mut group = &f.group;
            if source.is_some() {
                let original = originals.get(&f.path).context("Missing source frame")?;
                group = &original.group;
                replay.merge(original.replay.clone())?;
                ensure!(original.hash == f.hash, "Source image changed");
                if matches!(original.evidence, Some(Evidence::Manual { .. }))
                    || matches!(f.evidence, Some(Evidence::Manual { .. }))
                {
                    ensure!(
                        original.evidence == f.evidence && original.split == f.split,
                        "Saved event evidence or split changed"
                    );
                }
                if original.boxes.iter().any(|b| b.source == "depth") {
                    ensure!(
                        original.evidence == f.evidence
                            && original.split == f.split
                            && f.boxes.len() == 1
                            && f.boxes[0].source == "depth"
                            && f.boxes[0].key == original.boxes[0].key
                            && f.boxes[0].bbox == original.boxes[0].bbox
                            && f.boxes[0].original_xywh.is_none(),
                        "Saved event mask changed"
                    );
                }
                for b in f.boxes.iter().filter(|b| b.source == "imported") {
                    ensure!(
                        original.boxes.iter().any(|o| o.key == b.key
                            && o.bbox == b.bbox
                            && (b.original_xywh.is_none() || b.original_xywh == o.original_xywh)),
                        "Saved class differs from source"
                    );
                }
            }

            let (claim, sidecar) = events::metadata(&f.path, &f.hash)?;
            if sidecar
                .as_ref()
                .is_some_and(|v| v["evidence"]["kind"] == "proposal")
            {
                ensure!(
                    matches!(
                        f.evidence,
                        Some(Evidence::Manual { .. } | Evidence::Measured { .. })
                    ) && self.root.join("events.json").is_file(),
                    "Open Studio event proposals through the original review job"
                );
            }
            replay.merge(claim)?;
            if source.is_none()
                && self.source_classes.is_none()
                && group.len() == 64
                && group.bytes().all(|b| b.is_ascii_hexdigit())
                && (replay.match_id.is_some() || replay.demo_sha256.is_some())
            {
                group = &f.hash;
            }
            result.push((replay, group.clone()));
        }
        resolve_replays(&mut result)?;
        Ok(result)
    }

    fn decision(&self) -> Result<Option<String>> {
        let Some(manifest) = &self.review_manifest else {
            return Ok(None);
        };
        let events = self
            .frames
            .iter()
            .filter(|f| matches!(f.evidence, Some(Evidence::Manual { .. })))
            .collect::<Vec<_>>();
        let selection = self
            .classes
            .iter()
            .filter(|c| self.selected.contains(&c.key))
            .map(|c| &c.key)
            .collect::<Vec<_>>();
        Ok(Some(hash(&serde_json::to_vec(&(
            manifest, selection, events,
        ))?)))
    }
    fn export_ids(&self) -> Result<Vec<String>> {
        let mut keys = if self.root.join("review-classes.json").exists() {
            serde_json::from_slice(&fs::read(self.root.join("review-classes.json"))?)?
        } else {
            self.source_classes.clone().unwrap_or_default()
        };
        if !self.permanent_ids.is_empty() {
            ensure!(
                self.permanent_ids.starts_with(&keys),
                "Saved IDs disagree with the source dataset"
            );
            keys = self.permanent_ids.clone();
        }
        crate::ledger::append(
            &mut keys,
            self.classes
                .iter()
                .filter(|c| self.selected.contains(&c.key))
                .map(|c| c.key.clone()),
        );
        Ok(keys)
    }
    pub fn save(&self) -> Result<()> {
        #[derive(Serialize)]
        struct Saved<'a> {
            #[serde(flatten)]
            project: &'a Project,
            permanent_ids: Vec<String>,
            review_decision: Option<String>,
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(
            &mut tmp,
            &Saved {
                project: self,
                permanent_ids: self.export_ids()?,
                review_decision: self.decision()?,
            },
        )?;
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
    pub fn split_locked(&self) -> bool {
        self.frames.iter().any(|f| {
            f.group == self.frames[self.current].group
                && matches!(f.evidence, Some(Evidence::Manual { .. }))
        })
    }
    pub fn set_split(&mut self, split: &str) {
        if self.split_locked() {
            return;
        }
        let group = self.frames[self.current].group.clone();
        for f in self.frames.iter_mut().filter(|f| f.group == group) {
            f.split = split.into()
        }
    }
    pub fn suggest(&mut self) -> Result<usize> {
        let f = &mut self.frames[self.current];
        if f.boxes.iter().any(|b| b.source == "depth") {
            return Ok(0);
        }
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
                f.decide(Decision::Pending);
            }
        }
        Ok(f.boxes.len() - n)
    }
    pub fn export(&self, out: &Path) -> Result<usize> {
        self.export_with_masks(out, &BTreeMap::new(), false)
    }

    /// Keep automatic rows in their original audit format. An imported mask is
    /// never a human review, and a saved edit must never be auto-confirmed.
    pub fn collect_wave(root: &Path, out: &Path) -> Result<Decision> {
        crate::dataset::verify(root, false)?;
        let mut p = Self::open(root)?;
        let selection: Vec<String> =
            serde_json::from_slice(&fs::read(root.join("review-classes.json"))?)?;
        ensure!(
            p.selected == selection.iter().cloned().collect()
                && p.selected.len() == selection.len(),
            "Review must complete the original recording selection"
        );
        let report = crate::library::read(&root.join("report.json"))?;
        if let Some(classes) = report.get("render_classes") {
            ensure!(*classes == json!(selection), "Changed render selection");
        }
        let job = root
            .parent()
            .context("Missing recording job")?
            .join("job.json");
        if job.try_exists()? {
            let names: Vec<String> =
                serde_json::from_value(crate::library::read(&job)?["classes"].clone())?;
            ensure!(
                crate::batch::selection(&names)?.requested == selection,
                "Changed review selection"
            );
        }
        let mut masks = BTreeMap::new();
        if !root.join(STATE).try_exists()? {
            if p.selected.iter().any(|k| crate::targets::manual(k)) {
                let trap = crate::replay_types::type_key("CCitadel_Priest_SlideTrap");
                if p.selected
                    .iter()
                    .any(|k| crate::targets::manual(k) && k != &trap)
                    || report["render_classes"] != json!(selection)
                    || !crate::mask_check::trap_absent(root, &report)?
                {
                    return Ok(Decision::Pending);
                }
            }
            for line in fs::read_to_string(root.join("audit.jsonl"))?.lines() {
                let row: Value = serde_json::from_str(line)?;
                let id = row["id"].as_str().context("Missing ID")?;
                let split = row["split"].as_str().context("Missing split")?;
                let path = p.root.join("images").join(split).join(format!("{id}.png"));
                ensure!(
                    row["mask"]
                        .as_str()
                        .is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
                        && row["objects"]
                            .as_array()
                            .is_some_and(|items| !items.is_empty()
                                && items
                                    .iter()
                                    .all(|o| o["pixels"].as_u64().is_some_and(|n| n > 0))),
                    "Missing measured objects"
                );
                masks.insert(path, row);
            }
            for frame in &mut p.frames {
                if masks.contains_key(&frame.path) {
                    frame.decide(Decision::Confirmed);
                }
            }
        }
        if p.frames.iter().any(Frame::pending) {
            return Ok(Decision::Pending);
        }
        if !p.frames.iter().any(|f| f.confirmed) {
            return Ok(Decision::Excluded);
        }
        p.export_with_masks(out, &masks, true)?;
        Ok(Decision::Confirmed)
    }
    fn export_with_masks(
        &self,
        out: &Path,
        masks: &BTreeMap<PathBuf, Value>,
        wave: bool,
    ) -> Result<usize> {
        ensure!(!out.exists(), "Choose a new export folder");
        let keys = self.export_ids()?;
        ensure!(!self.selected.is_empty(), "Select at least one class");
        ensure!(
            !keys.is_empty() && keys.iter().all(|k| valid(k)),
            "Select at least one class"
        );
        let source = self.source_project()?;
        let identities = self.provenance(source.as_ref())?;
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
            let (replay, group) = &identities[i];
            ensure!(
                split_ok(s) && groups.insert(group, s).is_none_or(|old| old == s),
                "Mixed split for a replay"
            );
            if f.boxes.iter().any(|b| b.source == "depth") {
                ensure!(
                    source
                        .as_ref()
                        .is_some_and(|p| p.frames.iter().any(
                            |v| v.path == f.path && v.boxes.iter().any(|b| b.source == "depth")
                        ))
                        && self.selected.contains(&f.boxes[0].key),
                    "Measured events require the selected original"
                );
            }
            let bytes = fs::read(&f.path)?;
            ensure!(hash(&bytes) == f.hash, "Changed image {}", f.path.display());
            let mut im = image::load_from_memory(&bytes)?.to_rgb8();
            let measured = f.boxes.iter().any(|b| b.source == "depth");
            let mut origin = Value::Null;
            let mut scaled = f.boxes.clone();
            if measured {
                let receipt = crate::library::read(&f.path.with_extension("json"))?;
                origin = json!({"folder":self.root,"receipt":crate::library::sha(&f.path.with_extension("json"))?,"measurement":receipt["measurement"],"requested":receipt["requested"],"evidence":receipt["evidence"],"image":f.hash});
                let size: u32 = serde_json::from_value(
                    crate::library::read(&self.root.join("report.json"))?["size"].clone(),
                )?;
                ensure!(matches!(size, 320 | 640 | 1280), "Unsupported event width");
                if size != 1280 {
                    let mut padded = image::RgbImage::new(1280, 1280);
                    image::imageops::replace(&mut padded, &im, 0, 280);
                    im = image::imageops::resize(
                        &padded,
                        size,
                        size,
                        image::imageops::FilterType::Lanczos3,
                    );
                    let [l, t, r, d] = scaled[0].bbox;
                    let raw = format!(
                        "{:.10} {:.10} {:.10} {:.10}",
                        (l + r) as f64 / 2560.,
                        (t + d + 560) as f64 / 2560.,
                        (r - l) as f64 / 1280.,
                        (d - t) as f64 / 1280.
                    );
                    scaled[0].bbox =
                        preview::Label::parse(&format!("0 {raw}"), 1)?.rect(size, size);
                    scaled[0].original_xywh = Some(raw);
                }
            }
            let (w, h) = im.dimensions();
            ensure!(
                seen.insert(hash(im.as_raw())),
                "Repeated image {}",
                f.path.display()
            );
            let id = if measured || masks.contains_key(&f.path) {
                f.path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .context("Missing measured event ID")?
                    .to_owned()
            } else if wave {
                format!(
                    "m{}-review-{i:06}",
                    replay.match_id.context("Missing reviewed recording ID")?
                )
            } else {
                format!("review-{i:06}")
            };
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
            for b in &scaled {
                if !self.selected.contains(&b.key) {
                    continue;
                }
                let Some(idx) = keys.iter().position(|k| *k == b.key) else {
                    continue;
                };
                let [l, t, r, d] = b.bbox;
                ensure!(l < r && r <= w && t < d && d <= h, "Box outside frame {i}");
                if matches!(b.key.as_str(), "deadhead" | "soul_ready" | "soul_closed")
                    && f.evidence.is_some()
                    && b.source != "depth"
                {
                    let kind = target.context("Use an event capture for transient labels")?;
                    ensure!(b.key == kind.key(), "Different event target");
                    ensure!(
                        b.key != "deadhead" || (b.source == "manual" && b.original_xywh.is_none()),
                        "Trace and confirm this skull manually"
                    );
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
            if (!measured || w == 1280) && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                fs::write(&png, bytes)?
            } else {
                im.save(&png)?
            }
            fs::write(label, &txt)?;
            preview::draw(im, &marks, &keys, &keys)
                .save(dest.join(format!("previews/{s}-{id}.png")))?;
            if let Some(original) = masks.get(&f.path) {
                let mut row = original.clone();
                ensure!(
                    row["image"] == f.hash && row["split"] == *s && row["id"] == id,
                    "Measured frame changed"
                );
                row["labels"] = json!(hash(txt.as_bytes()));
                writeln!(audit, "{row}")?;
            } else {
                writeln!(
                    audit,
                    "{}",
                    json!({"id":id,"split":s,"group":group,"match":replay.match_id,"recording":replay.demo_sha256,"image":hash(&fs::read(png)?),"labels":hash(txt.as_bytes()),"boxes":labels,"reviewed":!measured,"event_original":origin,"evidence":f.evidence})
                )?;
            }
            splits.insert(s.as_str());
        }
        drop(audit);
        ensure!(!seen.is_empty(), "Confirm frames before export");
        fs::write(dest.join("classes.json"), serde_json::to_vec_pretty(&keys)?)?;
        fs::write(dest.join("data.yaml"), yaml(&keys, &splits))?;
        let capture = if wave {
            Some(crate::ledger::Capture::from_report(&crate::library::read(
                &self.root.join("report.json"),
            )?)?)
        } else {
            None
        };
        crate::ledger::write(dest, &keys, false, capture)?;
        fs::rename(dest, out)?;
        Ok(seen.len())
    }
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
pub fn check_yaml(root: &Path, keys: &[String], splits: &BTreeSet<&str>) -> Result<()> {
    let existing = fs::read_to_string(root.join("data.yaml"))?.replace("\r\n", "\n");
    ensure!(
        existing == yaml(keys, splits) || existing == source_yaml(keys, splits),
        "data.yaml differs from the exported classes or splits"
    );
    Ok(())
}

#[derive(Deserialize)]
pub struct AuditRow {
    pub id: String,
    #[serde(default)]
    pub manual: Vec<crate::transient::ReviewTarget>,
    pub split: String,
    pub image: String,
    pub labels: String,
    pub event_original: Option<Value>,
    mask: Option<String>,
    evidence: Option<Evidence>,
    reviewed: Option<bool>,
    r#match: Option<u64>,
    group: Option<String>,
    recording: Option<String>,
    #[serde(default, deserialize_with = "annotations")]
    objects: Option<Vec<Value>>,
    #[serde(default, deserialize_with = "annotations")]
    boxes: Option<Vec<Value>>,
}

fn annotations<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<Vec<Value>>, D::Error> {
    Vec::deserialize(input).map(Some)
}

impl AuditRow {
    pub fn depth_box(&self) -> bool {
        self.boxes
            .as_ref()
            .is_some_and(|boxes| boxes.iter().any(|b| b["source"] == "depth"))
    }
    pub fn measured_mask(&self) -> Option<&str> {
        match &self.evidence {
            Some(Evidence::Measured { mask }) => Some(mask),
            _ => None,
        }
    }

    pub fn identity(&self) -> Result<(events::Replay, String)> {
        let replay = events::Replay {
            match_id: self.r#match,
            demo_sha256: self.recording.clone(),
        };
        let group = match self.r#match {
            Some(id) => {
                let group = id.to_string();
                ensure!(
                    self.group.as_ref().is_none_or(|s| s == &group),
                    "Conflicting replay group"
                );
                group
            }
            None => self
                .group
                .clone()
                .filter(|s| !s.is_empty())
                .context("Missing replay group")?,
        };
        Ok((replay, group))
    }

    pub fn check_classes(&self, txt: &str, names: &[String]) -> Result<()> {
        ensure!(
            !matches!(self.evidence, Some(Evidence::Proposal { .. }))
                && (!matches!(self.evidence, Some(Evidence::Manual { .. }))
                    || self.reviewed == Some(true)),
            "Unconfirmed event evidence"
        );
        for (items, key) in [(&self.objects, "class"), (&self.boxes, "key")] {
            if let Some(items) = items {
                ensure!(
                    items.len() == txt.lines().count(),
                    "Audit label count differs"
                );
                for (item, line) in items.iter().zip(txt.lines()) {
                    let label = preview::Label::parse(line, names.len())?;
                    ensure!(
                        item[key] == names[label.cls],
                        "Audit class differs from label"
                    );
                }
            }
        }
        Ok(())
    }
}

pub fn resolve_replays(identities: &mut [(events::Replay, String)]) -> Result<()> {
    let mut groups = BTreeMap::<String, events::Replay>::new();
    for (replay, group) in identities.iter() {
        let claims = groups.entry(group.clone()).or_default();
        claims.merge(events::Replay {
            match_id: group.parse().ok(),
            demo_sha256: group.strip_prefix("demo-").map(String::from),
        })?;
        claims.merge(replay.clone())?;
    }
    let mut recordings = BTreeMap::new();
    let mut matches = BTreeMap::new();
    for replay in groups.values() {
        if let (Some(id), Some(demo)) = (replay.match_id, &replay.demo_sha256) {
            ensure!(
                recordings
                    .insert(demo.clone(), id)
                    .is_none_or(|old| old == id)
                    && matches
                        .insert(id, demo.clone())
                        .is_none_or(|old| old == *demo),
                "Conflicting replay identity"
            );
        }
    }
    for (replay, group) in identities {
        *replay = groups[group].clone();
        if let Some(id) = replay.match_id.or_else(|| {
            replay
                .demo_sha256
                .as_ref()
                .and_then(|d| recordings.get(d).copied())
        }) {
            replay.match_id = Some(id);
            *group = id.to_string();
        } else if let Some(demo) = &replay.demo_sha256 {
            *group = format!("demo-{demo}");
        }
    }
    Ok(())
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
    fn saved_custom_ids_survive_toggles() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        image::RgbImage::new(32, 32).save(tmp.path().join("frame.png"))?;
        let mut p = Project::open(tmp.path())?;
        p.selected = [
            "trooper_medic_sapphire".into(),
            "trooper_ranged_sapphire".into(),
        ]
        .into();
        p.save()?;
        let mut q = Project::open(tmp.path())?;
        q.selected = ["hero_6".into()].into();
        q.save()?;
        assert_eq!(
            Project::open(tmp.path())?.export_ids()?,
            [
                "trooper_medic_sapphire",
                "trooper_ranged_sapphire",
                "hero_6"
            ]
        );
        Ok(())
    }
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
    fn filter_confirmed_export_keeps_geometry_and_rejects_changed_pairs() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        image::RgbImage::new(240, 160).save(root.join("frame.png"))?;
        let mut p = Project::open(root)?;
        p.selected = ["hero_1".into(), "deadhead".into()].into();
        p.frames[0].boxes = vec![Label {
            key: "deadhead".into(),
            bbox: [60, 40, 180, 120],
            original_xywh: None,
            source: "manual".into(),
        }];
        p.frames[0].confirmed = true;
        let source = root.join("confirmed");
        p.export(&source)?;
        let keep = ["deadhead".to_string()];
        let out = root.join("subset");
        crate::dataset::filter(&source, &out, &keep, false)?;
        let label = "labels/train/review-000000.txt";
        assert_eq!(crate::ledger::keys(&out)?, keep);
        assert_eq!(
            fs::read_to_string(out.join(label))?,
            "0 0.5000000000 0.5000000000 0.5000000000 0.5000000000\n"
        );
        let bad = root.join("bad");
        let nested = source.join("child/subset");
        assert!(crate::dataset::filter(&source, &nested, &keep, false).is_err());
        assert!(!source.join("child").exists());
        assert!(crate::dataset::filter(&source, &out, &keep, false).is_err());
        assert!(
            crate::dataset::filter(
                &source,
                &bad,
                &["deadhead".into(), "deadhead".into()],
                false
            )
            .is_err()
        );
        assert!(!bad.exists());
        for key in ["hero_1", "hero_6"] {
            assert!(crate::dataset::filter(&source, &bad, &[key.into()], false).is_err());
            assert!(!bad.exists());
        }
        let map = source.join("id-map.json");
        let original = fs::read(&map)?;
        let mut changed: Value = serde_json::from_slice(&original)?;
        changed["review_required"] = json!(true);
        fs::write(&map, serde_json::to_vec(&changed)?)?;
        assert!(crate::dataset::filter(&source, &bad, &keep, false).is_err());
        assert!(!bad.exists());
        fs::write(&map, original)?;
        fs::write(source.join(label), "")?;
        assert!(crate::dataset::filter(&source, &bad, &keep, false).is_err());
        assert!(!bad.exists());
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
    fn capture_pair(root: &Path, files: [&str; 2], matches: [u64; 2]) -> Result<()> {
        for (i, split) in ["train", "val"].iter().enumerate() {
            let dir = root.join(split);
            fs::create_dir(&dir)?;
            let path = dir.join("frame.png");
            image::RgbImage::new(32 + i as u32, 32).save(&path)?;
            let row = json!({"png_hash":hash(&fs::read(path)?), "match_id":matches[i],
                "demo_sha256":format!("demo-{}", matches[i]), "reported_demo_tick":100+i});
            let data = if files[i] == "orb-shots.json" {
                json!([{"png_hash":"other", "match_id":99}, row])
            } else {
                row
            };
            fs::write(dir.join(files[i]), data.to_string())?;
        }
        Ok(())
    }

    #[test]
    fn one_replay_across_capture_formats_and_old_state() -> Result<()> {
        for files in [
            ["frame.json"; 2],
            ["orb-shots.json"; 2],
            ["pending.json", "orb-shots.json"],
            ["frame.json", "pending.json"],
        ] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            capture_pair(root, files, [54321; 2])?;
            let mut p = Project::open(root)?;
            for f in &mut p.frames {
                f.confirmed = true;
            }
            let out = root.join("mixed");
            assert!(p.export(&out).is_err());
            assert!(!out.exists());
            let mut saved = serde_json::to_value(&p)?;
            for f in saved["frames"].as_array_mut().unwrap() {
                f["group"] = f["hash"].clone();
                f.as_object_mut().unwrap().remove("replay");
            }
            fs::write(root.join(STATE), saved.to_string())?;
            let mut reopened = Project::open(root)?;
            assert!(reopened.export(&out).is_err());
            reopened.set_split("train");
            assert_eq!(reopened.export(&out)?, 2);
            assert!(!out.join("images/val").exists());
        }
        Ok(())
    }

    #[test]
    fn reconcile_partial_identity_and_reject_ambiguous_metadata() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        capture_pair(root, ["frame.json"; 2], [7, 7])?;
        let file = root.join("val/frame.json");
        let mut row: Value = serde_json::from_slice(&fs::read(&file)?)?;
        row.as_object_mut().unwrap().remove("match_id");
        fs::write(&file, row.to_string())?;
        let mut p = Project::open(root)?;
        p.set_split("test");
        assert!(p.frames.iter().all(|f| f.split == "test"));
        row["match_id"] = json!(8);
        fs::write(&file, row.to_string())?;
        assert!(Project::open(root).is_err());
        row["match_id"] = json!(7);
        row["demo_sha256"] = json!("different");
        fs::write(&file, row.to_string())?;
        assert!(Project::open(root).is_err());
        row["demo_sha256"] = json!("demo-7");
        fs::write(&file, json!([row, row]).to_string())?;
        assert!(Project::open(root).is_err());
        row["png_hash"] = json!("unrelated");
        fs::write(&file, row.to_string())?;
        assert!(Project::open(root).is_err());
        fs::remove_file(&file)?;
        fs::write(root.join("val/orb-shots.json"), json!([row]).to_string())?;
        let mut custom = Project::open(root)?;
        custom.set_split("test");
        assert_eq!(custom.frames[1].split, "val");
        Ok(())
    }

    #[test]
    fn old_manifest_hash_does_not_override_distinct_captures() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        capture_pair(root, ["orb-shots.json"; 2], [1, 2])?;
        let mut rows = vec![];
        for split in ["train", "val"] {
            let file = root.join(split).join("orb-shots.json");
            let entries: Vec<Value> = serde_json::from_slice(&fs::read(file)?)?;
            rows.push(entries[1].clone());
        }
        let manifest = serde_json::to_vec(&rows)?;
        for split in ["train", "val"] {
            fs::write(root.join(split).join("orb-shots.json"), &manifest)?;
        }
        let mut saved = serde_json::to_value(Project::open(root)?)?;
        for frame in saved["frames"].as_array_mut().unwrap() {
            frame.as_object_mut().unwrap().remove("replay");
            frame["group"] = json!(hash(&manifest));
            frame["confirmed"] = json!(true);
        }
        fs::write(root.join(STATE), saved.to_string())?;
        assert_eq!(Project::open(root)?.export(&root.join("out"))?, 2);
        Ok(())
    }

    #[test]
    fn distinct_replays_package_but_conflicting_claims_fail() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        capture_pair(root, ["pending.json", "orb-shots.json"], [1, 2])?;
        let mut p = Project::open(root)?;
        for f in &mut p.frames {
            f.confirmed = true;
        }
        p.frames[0].boxes.push(Label {
            key: "deadhead".into(),
            bbox: [4, 4, 12, 12],
            source: "manual".into(),
            original_xywh: None,
        });
        p.save()?;
        let out = dir.path().join("pair");
        Project::open(root)?.export(&out)?;
        let zip = root.join("pair.zip");
        crate::platform::package(&out, &zip)?;
        let mut archive = zip::ZipArchive::new(fs::File::open(zip)?)?;
        assert!(archive.by_name("images/val/review-000001.png").is_ok());
        let mut row: Value = serde_json::from_slice(&fs::read(root.join("train/pending.json"))?)?;
        row["match_id"] = json!(2);
        fs::write(root.join("train/frame.json"), row.to_string())?;
        assert!(Project::open(root).is_err());
        assert!(p.export(&root.join("conflict")).is_err());
        fs::remove_file(root.join("train/frame.json"))?;
        fs::write(root.join("train/pending.json"), row.to_string())?;
        assert!(Project::open(root).is_err());
        Ok(())
    }

    #[test]
    fn source_order_must_agree_with_yaml_audit_and_saved_imports() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::create_dir_all(root.join("images/train"))?;
        fs::create_dir_all(root.join("labels/train"))?;
        let path = root.join("images/train/a.png");
        image::RgbImage::new(80, 80).save(&path)?;
        let line = "0 0.5 0.5 0.25 0.25\n";
        fs::write(root.join("labels/train/a.txt"), line)?;
        let mut row = json!({"id":"a","match":1,"split":"train","objects":[{"class":"walker"}],
            "image":hash(&fs::read(path)?),"labels":hash(line.as_bytes())});
        let audit = root.join("audit.jsonl");
        fs::write(&audit, row.to_string())?;
        let classes = root.join("classes.json");
        let yaml = root.join("data.yaml");
        fs::write(
            &yaml,
            "train: images/train\nval: null\ntest: null\nnames:\n  0: walker\n  1: patron_amber\n",
        )?;
        let swapped = r#"["patron_amber","walker"]"#;
        fs::write(&classes, swapped)?;
        assert!(Project::open(root).is_err());
        fs::write(&classes, r#"["walker","patron_amber"]"#)?;
        fs::write(root.join("review-classes.json"), r#"["walker","deadhead"]"#)?;
        let mut p = Project::open(root)?;
        assert_eq!(p.frames[0].boxes[0].key, "walker");
        assert!(p.selected.contains("deadhead"));
        p.frames[0].confirmed = true;
        p.save()?;
        let mut legacy = serde_json::to_value(&p)?;
        legacy.as_object_mut().unwrap().remove("source_classes");
        legacy["frames"][0]
            .as_object_mut()
            .unwrap()
            .remove("replay");
        let state = root.join(STATE);
        fs::write(&state, legacy.to_string())?;
        let reopened = Project::open(root)?;
        fs::write(&classes, swapped)?;
        assert!(Project::open(root).is_err());
        assert!(reopened.export(&root.join("legacy-swap")).is_err());
        legacy["frames"][0]["boxes"][0]["key"] = json!("patron_amber");
        fs::write(&state, legacy.to_string())?;
        fs::write(&classes, r#"["walker","patron_amber"]"#)?;
        assert!(Project::open(root).is_err());
        assert_eq!(fs::read_to_string(&state)?, legacy.to_string());
        p.save()?;
        fs::write(&classes, swapped)?;
        assert!(Project::open(root).is_err());
        assert!(p.export(&root.join("bad")).is_err());
        fs::write(
            &yaml,
            "train: images/train\nval: null\ntest: null\nnames:\n  0: patron_amber\n  1: walker\n",
        )?;
        assert!(Project::open(root).is_err());
        row["objects"][0]["class"] = json!("patron_amber");
        fs::write(&audit, row.to_string())?;
        assert!(Project::open(root).is_err());
        let mut old = serde_json::to_value(&p)?;
        old.as_object_mut().unwrap().remove("source_classes");
        fs::write(root.join(STATE), old.to_string())?;
        assert!(Project::open(root).is_err());
        fs::remove_file(root.join(STATE))?;
        let mut q = Project::open(root)?;
        q.frames[0].boxes.clear();
        q.add_class("custom_target")?;
        q.selected.insert("custom_target".into());
        q.frames[0].boxes.push(Label {
            key: "custom_target".into(),
            bbox: [5, 5, 20, 20],
            source: "manual".into(),
            original_xywh: None,
        });
        q.frames[0].confirmed = true;
        q.save()?;
        let corrected = root.join("corrected");
        Project::open(root)?.export(&corrected)?;
        assert_eq!(
            Project::open(&corrected)?.frames[0].boxes[0].key,
            "custom_target"
        );
        let file = corrected.join("audit.jsonl");
        let mut evidence: Value = serde_json::from_slice(&fs::read(&file)?)?;
        evidence["boxes"][0]["key"] = json!("walker");
        fs::write(file, evidence.to_string())?;
        assert!(Project::open(&corrected).is_err());
        Ok(())
    }

    #[test]
    fn studio_events_need_pixels_and_a_decision() -> Result<()> {
        fn fixture_json(path: &Path) -> Result<Value> {
            Ok(serde_json::from_slice(&fs::read(path)?)?)
        }
        let temp = tempfile::tempdir()?;
        let job = temp.path();
        let root = &job.join("for-review");
        let work = job.join("work");
        fs::create_dir_all(&work)?;
        let selection = json!(["deadhead", "soul_ready", "hero_1"]);
        fs::write(
            job.join("job.json"),
            json!({"classes":selection,"validation":[18],"test":[],"start":1,"stop":3000})
                .to_string(),
        )?;
        fs::write(work.join("review-targets.json"), selection.to_string())?;
        let source = json!({"build":27678042,"client":6965});
        fs::write(
            work.join("inputs.json"),
            json!({"recordings":{"17":"a".repeat(64),"18":"d".repeat(64)},"source":source})
                .to_string(),
        )?;
        let original = |path: &Path, key: &str, v: &Value| -> Result<Vec<u8>> {
            let mid = &v["match_id"];
            let demo = &v["demo_sha256"];
            let batch = work.join(format!("{mid}-{key}"));
            let dir = batch.join("view-000000");
            let capture = dir.join("capture");
            fs::create_dir_all(&capture)?;
            fs::copy(path, capture.join("frame.png"))?;
            let plan = json!({"source":source,"match_id":mid,"demo":demo,"rows":[v["requested"]]})
                .to_string();
            fs::write(batch.join("event-plan.json"), &plan)?;
            let unit = json!({"entity":15,"serial":7});
            let frame=json!({"source":{"match":mid,"view":0,"original":demo,"recording":demo,"tick":2000,"engine_tick":2100,
                "version":6965,"build":27678042,"unit":unit},"frame":{"tick":2000,"engine_tick":2100,"subjects":[{},unit]},"png_sha256":v["png_hash"]}).to_string();
            fs::write(capture.join("frame.json"), &frame)?;
            let mut receipt = v.clone();
            let queue = hash(plan.as_bytes());
            receipt["evidence"]["queue"] = json!(queue);
            receipt["evidence"]["capture"] = json!(hash(frame.as_bytes()));
            fs::write(dir.join("result.json"),json!({"match":mid,"tick":2000,"view":0,"status":"proposal","class":key,"queue":queue,"receipt":receipt}).to_string())?;
            Ok(serde_json::to_vec(&receipt)?)
        };
        let image = root.join("events/train/m17-soul_ready-0.png");
        fs::create_dir_all(image.parent().unwrap())?;
        fs::write(root.join("classes.json"), "[]")?;
        fs::write(root.join("data.yaml"), "names:\n")?;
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
            let bytes = original(&image, "soul_ready", v)?;
            fs::write(
                root.join("report.json"),
                r#"{"proposals":1,"event_schema":2}"#,
            )?;
            fs::write(image.with_extension("json"), &bytes)?;
            fs::write(
                root.join("events.json"),
                serde_json::to_vec(
                    &json!([{"id":"m17-soul_ready-0","split":"train","view":0,"tick":2000,"engine":2100,"recording":"a".repeat(64),"target":15,"serial":7,"match":17,"class":"soul_ready","image":digest,"receipt":hash(&bytes)}]),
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
        let skull = root.join("events/val/m18-deadhead-0.png");
        fs::create_dir_all(skull.parent().unwrap())?;
        let mut pixels = image::RgbImage::new(1280, 720);
        for x in 626..654 {
            for y in 346..374 {
                pixels.put_pixel(x, y, image::Rgb([x as u8, y as u8, 120]));
            }
        }
        // Unrelated textured scenery and a crop ending just before the target.
        pixels.put_pixel(45, 50, image::Rgb([120, 80, 60]));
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
        let bytes = original(&skull, "deadhead", &deadhead)?;
        fs::write(skull.with_extension("json"), &bytes)?;
        let mut rows = fixture_json(&root.join("events.json"))?;
        rows.as_array_mut().unwrap().push(json!({"id":"m18-deadhead-0","split":"val","match":18,"view":0,"tick":2000,"recording":"d".repeat(64),"engine":2100,"target":15,"serial":7,"class":"deadhead","image":skull_hash,"receipt":hash(&bytes)}));
        fs::write(root.join("events.json"), serde_json::to_vec(&rows)?)?;
        fs::write(
            root.join("report.json"),
            r#"{"proposals":2,"event_schema":2}"#,
        )?;
        let mut p = Project::open(root)?;
        assert!(p.frames[0].boxes.is_empty());
        assert_eq!(p.suggest()?, 1);
        let out = root.join("export");
        assert!(p.export(&out).is_err());
        p.save()?;
        let mut forged = fixture_json(&root.join(STATE))?;
        forged["frames"][0]["confirmed"] = json!(true);
        fs::write(root.join(STATE), forged.to_string())?;
        assert!(Project::open(root).is_err());
        forged.as_object_mut().unwrap().remove("review_decision");
        fs::write(root.join(STATE), forged.to_string())?;
        assert!(!Project::open(root)?.frames[0].confirmed);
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
        for wrong in [[40, 40, 68, 68], [626, 346, 640, 374], [626, 346, 654, 360]] {
            p.frames[1].boxes[0].bbox = wrong;
            assert!(p.export(&out).is_err(), "Wrong textured crop {wrong:?}");
            assert!(!out.exists());
        }
        p.frames[1].boxes[0].bbox = [626, 346, 654, 374];
        p.frames[1].boxes[0].source = "suggested".into();
        assert!(p.export(&out).is_err());
        p.frames[1].boxes[0].source = "manual".into();
        p.frames[1].confirmed = false;
        let pending = root.join("pending");
        assert_eq!(p.export(&pending)?, 1);
        assert!(!pending.join("images/val").exists());
        p.frames[1].confirmed = true;
        p.save()?;
        let p = Project::open(root)?;
        let state = root.join(STATE);
        let saved = fixture_json(&state)?;
        for (field, bad) in [
            ("split", json!("test")),
            ("evidence", Value::Null),
            ("hash", json!("f".repeat(64))),
        ] {
            let mut changed = saved.clone();
            changed["frames"][0][field] = bad;
            fs::write(&state, changed.to_string())?;
            assert!(Project::open(root).is_err(), "saved {field}");
        }
        fs::write(&state, saved.to_string())?;
        let manifest = root.join("events.json");
        let original_manifest = fs::read(&manifest)?;
        for corrupt in [false, true] {
            let mut rows = fixture_json(&manifest)?;
            rows[0].as_object_mut().unwrap().remove("view");
            if corrupt {
                rows[0]["serial"] = json!(9);
            }
            fs::write(&manifest, rows.to_string())?;
            assert!(Project::open(root).is_err());
            assert!(p.export(&out).is_err());
            fs::write(&manifest, &original_manifest)?;
        }
        for (file, pointer, bad) in [
            (root.join("events.json"), "/0/tick", json!(2001)),
            (root.join("events.json"), "/0/serial", json!(9)),
            (root.join("review-classes.json"), "/2", json!("hero_2")),
            (
                work.join("inputs.json"),
                "/recordings/17",
                json!("e".repeat(64)),
            ),
            (job.join("job.json"), "/validation/0", json!(17)),
            (
                work.join("17-soul_ready/view-000000/capture/frame.json"),
                "/source/recording",
                json!("d".repeat(64)),
            ),
            (
                work.join("17-soul_ready/event-plan.json"),
                "/rows/0/tick",
                json!(2001),
            ),
        ] {
            let old = fs::read(&file)?;
            let mut changed = fixture_json(&file)?;
            *changed.pointer_mut(pointer).unwrap() = bad;
            fs::write(&file, changed.to_string())?;
            assert!(Project::open(root).is_err(), "{pointer}");
            assert!(p.export(&out).is_err(), "{pointer}");
            fs::write(&file, old)?;
        }
        assert_eq!(p.export(&out)?, 2);
        assert_eq!(
            fixture_json(&out.join("classes.json"))?,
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
