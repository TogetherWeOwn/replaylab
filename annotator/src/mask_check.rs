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
use std::collections::{BTreeMap, BTreeSet};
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

fn receipt_path(job: &Path, mid: u32, view: u64) -> Result<(PathBuf, Option<Value>)> {
    let wave = job.join(format!("waves/{mid}"));
    let work = if wave.join("work").is_dir() {
        wave.as_path()
    } else {
        job
    }
    .join("work");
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
        return Ok((batch.join(path), None));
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
    Ok((
        batch.join(format!("{mid}/view-{view:06}")),
        settings.get("render_classes").cloned(),
    ))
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
    original: &[Value],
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
    for obj in original
        .iter()
        .filter(|o| !keys.iter().any(|key| o["class"] == *key))
    {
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

fn depth_check(
    capture: &Path,
    row: &Value,
    study: &Value,
    mask: &Mask,
    required: Option<&str>,
    selection: Option<&Value>,
) -> Result<BTreeSet<String>> {
    let frame_file = capture.join("frame.json");
    let visibility = capture.join("visibility.json");
    let frame = read(&frame_file)?;
    let source = &frame["source"];
    let receipt = read(&visibility)?;
    ensure!(
        study["capture"]["sha256"] == sha(&frame_file)?
            && source["match"] == row["match"]
            && source["view"] == row["view"]
            && source["tick"] == row["tick"]
            && source["recording"] == row["recording"]
            && frame["frame"]["camera"] == row["camera"]
            && frame["visibility_sha256"] == sha(&visibility)?
            && frame["png_sha256"] == study["image"]
            && study["image"] == sha(&capture.join("frame.png"))?
            && receipt["color_patches"] == study["color_patches"],
        "Original capture differs from the review"
    );
    let proof: Proof = serde_json::from_value(receipt)?;
    client_depth::check_timeline(
        proof.schema,
        &proof.passes,
        serde_json::from_value(frame["endpoint_checks"].clone())?,
    )?;
    let active = proof
        .actors
        .iter()
        .filter(|a| a.drawable)
        .map(|a| a.entity)
        .collect::<Vec<_>>();
    let depth = client_depth::restore(&capture.join("depth"), &proof.passes, &active, 1280, 720)?;
    check_pixels(study, &proof, &depth, mask, required, selection)
}

#[derive(Default)]
struct Checked {
    frames: usize,
    boxes: usize,
    depth_frames: usize,
    other_frames: usize,
    hidden: BTreeSet<String>,
}

impl Checked {
    fn frame(
        &mut self,
        job: &Path,
        root: &Path,
        keys: &[String],
        row: &Value,
        required: Option<&str>,
        targeted: bool,
    ) -> Result<()> {
        if row.get("mask").is_none() {
            ensure!(
                row.get("view").is_none() && row.get("review").is_none(),
                "Missing ID mask reference"
            );
            self.other_frames += 1;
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
        let (source, selection) = receipt_path(job, mid, view)?;
        ensure!(
            !targeted || selection.is_some(),
            "Missing original pre-draw selection"
        );
        let review = source.join("review");
        let client = review.join("client.json");
        let ids = review.join("ids.png");
        let doc = read(&client)?;
        let study = &doc["study"];
        ensure!(
            sha(&client)? == row["review"]
                && doc["mask"] == row["mask"]
                && sha(&ids)? == row["mask"]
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
        let wanted = objects
            .iter()
            .filter(|obj| keys.iter().any(|k| obj["class"] == *k))
            .collect::<Vec<_>>();
        ensure!(
            row["objects"] == json!(wanted),
            "Objects differ from the original review"
        );
        let image = root.join("images").join(split).join(format!("{id}.png"));
        let (w, h) = image::image_dimensions(&image)?;
        let digest = match (w, h) {
            (320, 320) => &doc["views"][0],
            (640, 640) => &doc["views"][1],
            (1280, 720) => &study["image"],
            _ => anyhow::bail!("Unrecognized image dimensions"),
        };
        ensure!(
            *digest == row["image"] && row["image"] == sha(&image)?,
            "Training image differs from the review"
        );
        ensure!(
            image::image_dimensions(&ids)? == (1280, 720),
            "Expected a 1280 by 720 ID mask"
        );
        let original = image::open(&ids)?;
        let mask = original
            .as_luma16()
            .context("Expected single-channel 16-bit pixel IDs")?;
        let capture = source.join("capture");
        if selection.is_some() || required.is_some() || targeted || capture.try_exists()? {
            self.hidden.extend(depth_check(
                &capture,
                row,
                study,
                mask,
                required,
                selection.as_ref(),
            )?);
            self.depth_frames += 1;
        }
        let text = fs::read_to_string(root.join("labels").join(split).join(format!("{id}.txt")))?;
        self.boxes += labels(row, keys, mask, &text, w, objects)?;
        self.frames += 1;
        Ok(())
    }
}

pub fn verify(job: &Path, required: Option<&str>) -> Result<Value> {
    let root = data::dataset(job);
    let base = if job == root && (job.ends_with("dataset") || job.ends_with("for-review")) {
        job.parent().unwrap_or(job)
    } else if job.parent().is_some_and(|p| p.ends_with("revisions")) {
        job.parent().and_then(Path::parent).unwrap_or(job)
    } else {
        job
    };
    let keys: Vec<String> = serde_json::from_value(read(&root.join("classes.json"))?)?;
    let report = root.join("report.json");
    let map = root.join("id-map.json");
    let targeted = if report.try_exists()? {
        read(&report)?.get("render_classes").is_some()
    } else {
        map.try_exists()? && read(&map)?["capture"]["filtered"] == true
    };
    let mut checked = Checked::default();
    for line in BufReader::new(fs::File::open(root.join("audit.jsonl"))?).lines() {
        let row: Value = serde_json::from_str(&line?)?;
        checked
            .frame(base, &root, &keys, &row, required, targeted)
            .with_context(|| format!("Mask check failed for {}", row["id"]))?;
    }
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
        let keys = json!(["hero_1"]);
        write(data.join("classes.json"), &keys)?;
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
        let proof = json!({"schema":9,"passes":passes,"color_patches":[],"actors":[
            {"entity":14,"hero":1,"drawable":true},{"entity":95,"hero":6,"drawable":true}],
            "selection":{"classes":keys,"excluded":[95]}});
        write(cap.join("visibility.json"), &proof)?;
        let training = images.join("m123-t40-v36.png");
        image::RgbaImage::new(1280, 720).save(&training)?;
        fs::copy(&training, cap.join("frame.png"))?;
        let camera = json!([0, 0, 0, 0, 0, 0, 100]);
        let frame = json!({"source":{"match":123,"view":36,"tick":40,"recording":"sample"},
            "frame":{"camera":camera},"png_sha256":sha(&training)?,
            "visibility_sha256":sha(&cap.join("visibility.json"))?,"endpoint_checks":262});
        write(cap.join("frame.json"), &frame)?;
        mask.save(review.join("ids.png"))?;
        let objects = json!([{"id":14,"class":"hero_1","pixels":480,"bbox":[630,348,650,372]}]);
        let doc = json!({"mask":sha(&review.join("ids.png"))?,"study":{"source":[1280,720],
            "recording":"sample","tick":40,"camera":camera,"group":"match-123","color_patches":[],"exclusions":[],
            "capture":{"sha256":sha(&cap.join("frame.json"))?},"image":sha(&training)?,"objects":objects}});
        write(review.join("client.json"), &doc)?;
        let row = json!({"id":"m123-t40-v36","match":123,"view":36,"tick":40,"recording":"sample","camera":camera,
            "patches":[],"objects":objects,"review":sha(&review.join("client.json"))?,"mask":doc["mask"],
            "image":sha(&training)?,"split":"train"});
        write(data.join("audit.jsonl"), &row)?;
        fs::write(
            labels.join("m123-t40-v36.txt"),
            "0 0.5 0.5 0.015625 0.033333333\n",
        )?;
        let checked = verify(root, Some("hero_6"))?;
        assert_eq!(checked["depth_frames"], 1);
        assert_eq!(checked["hidden_heroes"], json!(["hero_6"]));
        assert!(verify(root, Some("hero_1")).is_err());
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
