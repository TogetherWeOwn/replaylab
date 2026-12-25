use crate::*;
use anyhow::Context;
use image::{
    GenericImageView, Rgb, RgbImage,
    imageops::{FilterType, replace},
};
use install::sha;
use std::collections::{BTreeMap as Map, BTreeSet as Set};
use std::io::Write;

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    pub file: PathBuf,
    pub sha256: String,
}
impl SourceRef {
    pub fn from_file(path: &Path) -> Result<Self> {
        Ok(Self {
            file: path.canonicalize()?,
            sha256: sha(path)?,
        })
    }
}
/// Resolve a long, explicitly selected list without scanning unrelated
/// scratch directories. Relative paths start at the JSON file.
pub(crate) fn expand_list(path: &Path, add: &mut Vec<PathBuf>) -> Result<PathBuf> {
    let bytes = fs::read(path)?;
    let names: Vec<PathBuf> =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
            .context("Expected a JSON array of manifest paths")?;
    ensure!(!names.is_empty(), "Empty manifest list");
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut paths = Vec::new();
    let mut seen = Set::new();
    for file in names
        .into_iter()
        .map(|name| dir.join(name))
        .chain(add.iter().cloned())
    {
        let p = file
            .canonicalize()
            .with_context(|| format!("Missing manifest {}", file.display()))?;
        ensure!(
            p.is_file() && seen.insert(p.clone()),
            "Expected a distinct manifest file {}",
            file.display()
        );
        paths.push(p);
    }
    let mut files = paths.into_iter();
    let first = files.next().context("Missing first manifest")?;
    *add = files.collect();
    Ok(first)
}
#[test]
fn expand_lists_relative_to_the_list_and_keep_explicit_order() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let p = dir.path().join("list.json");
    let a = dir.path().join("a space.json");
    let b = dir.path().join("b.json");
    let c = dir.path().join("c.json");
    for f in [&a, &b, &c] {
        fs::write(f, "{}")?;
    }
    fs::write(&p, "\u{feff}[\"b.json\",\"a space.json\"]")?;
    let mut more = vec![c.clone()];
    assert_eq!(expand_list(&p, &mut more)?, b.canonicalize()?);
    assert_eq!(more, vec![a.canonicalize()?, c.canonicalize()?]);
    assert!(expand_list(&p, &mut vec![b]).is_err());
    for bad in [
        "[]",
        "{}",
        r#"["."]"#,
        r#"["b.json","./b.json"]"#,
        r#"["missing"]"#,
    ] {
        fs::write(&p, bad)?;
        assert!(expand_list(&p, &mut vec![]).is_err());
    }
    Ok(())
}
pub(crate) fn source_classes(b: &Batch) -> Result<()> {
    let names = mapping(&b.classes)?;
    ensure!(
        b.samples
            .iter()
            .flat_map(|x| &x.objects)
            .all(|o| names.contains_key(o.class.as_str())),
        "Object class absent from its own manifest"
    );
    Ok(())
}
/// Re-read the authoritative cast rather than trusting IDs copied into a mask manifest.
pub(crate) fn validate_origin(s: &Sample) -> Result<()> {
    let Some(origin) = &s.origin else {
        ensure!(
            s.evidence == "reviewed" && s.split != "train",
            "Training or synthetic sample is missing a source record. Regenerate pairs or review."
        );
        return Ok(());
    };
    ensure!(sha(&origin.file)? == origin.sha256, "Changed source record");
    match s.evidence.as_str() {
        "synthetic_mask" => {
            let m: Legacy = read(&origin.file)?;
            ensure!(
                s.split == m.split
                    && s.group == m.group
                    && s.image
                        .parent()
                        .and_then(Path::file_name)
                        .and_then(|v| v.to_str())
                        == Some(&m.id)
                    && s.mask.as_ref().and_then(|p| p.parent()) == s.image.parent(),
                "Wrong scene or split"
            );
            if s.view == "hud" {
                ensure!(
                    m.hashes.get("image.png") == Some(&s.hash)
                        && m.hashes.get("ids.png") == s.mask_hash.as_ref(),
                    "Source hashes"
                );
            } else {
                ensure!(s.view == "clean", "Unknown rendered view")
            }
            let cast: Map<_, _> = m.actors.iter().map(|o| (o.id, o)).collect();
            ensure!(
                cast.len() == m.actors.len() && !cast.contains_key(&0),
                "Invalid cast IDs"
            );
            for o in &s.objects {
                let b = cast.get(&o.id).context("Unknown source actor")?;
                ensure!(
                    b.kind == "hero"
                        && o.class == format!("hero_{}", b.hero.context("Missing source hero")?)
                        && o.team == b.team
                        && o.relation == b.relation,
                    "Changed identity or actor role"
                );
                if s.view == "hud" {
                    ensure!(
                        b.bbox == Some(o.bbox) && b.visible_px == o.pixels,
                        "Changed visible box"
                    )
                }
            }
            for (id, kind) in &s.mask_excludes {
                ensure!(
                    cast.get(id)
                        .is_some_and(|o| o.kind == *kind && o.kind != "hero"),
                    "A visible hero cannot be excluded as scenery or another family"
                )
            }
        }
        "reviewed" => review::check_decision(&origin.file, s)?,
        "engine_mask" => crate::engine_pairs::verify(&origin.file, s)?,
        "client_mask" => crate::client_pairs::verify(&origin.file, s)?,
        _ => bail!("Unsupported evidence"),
    }
    Ok(())
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: u16,
    pub class: String,
    pub bbox: [u32; 4],
    pub pixels: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<u32>,
}
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub group: String,
    pub split: String,
    pub image: PathBuf,
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SourceRef>,
    pub view: String,
    pub evidence: String,
    pub mask: Option<PathBuf>,
    pub mask_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub mask_excludes: Map<u16, String>,
    pub reviewed_sizes: Vec<u32>,
    pub objects: Vec<Item>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub classes: Vec<String>,
    pub samples: Vec<Sample>,
}
fn identity(s: &str) -> bool {
    if let Some(raw) = s.strip_prefix("hero_") {
        return raw
            .parse::<u32>()
            .is_ok_and(|v| v > 0 && v.to_string() == raw);
    }
    let npc_key = npc::shared(s)
        || s.starts_with("neutral_")
        || s.ends_with("_amber")
        || s.ends_with("_sapphire");
    npc_key
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        || matches!(
            s,
            "deadhead" | "trooper" | "neutral" | "guardian" | "walker" | "orb_open" | "orb_closed"
        )
}
fn mapping(classes: &[String]) -> Result<Map<&str, usize>> {
    let mut ids = Map::new();
    for (i, n) in classes.iter().enumerate() {
        ensure!(
            identity(n) && ids.insert(n.as_str(), i).is_none(),
            "Unknown or repeated class {n}"
        );
    }
    ensure!(!ids.is_empty());
    Ok(ids)
}
pub(crate) fn groups(b: &Batch) -> Result<()> {
    let mut groups = Map::new();
    let mut hashes = Set::new();
    for s in &b.samples {
        ensure!(
            !s.group.trim().is_empty() && matches!(s.split.as_str(), "train" | "val" | "test"),
            "Missing split or group"
        );
        ensure!(
            matches!(s.view.as_str(), "hud" | "clean" | "fly" | "player"),
            "Unknown capture view"
        );
        ensure!(
            groups
                .insert(&s.group, &s.split)
                .is_none_or(|old| old == &s.split),
            "Group leakage: {}",
            s.group
        );
        ensure!(hashes.insert(&s.hash), "Duplicate capture");
    }
    ensure!(!b.samples.is_empty());
    Ok(())
}
pub(crate) fn bounds(
    mask: &image::ImageBuffer<image::Luma<u16>, Vec<u16>>,
) -> Map<u16, ([u32; 4], u64)> {
    let mut out = Map::new();
    for (x, y, id) in mask.enumerate_pixels() {
        if id[0] == 0 {
            continue;
        }
        let (b, n) = out.entry(id[0]).or_insert(([x, y, x + 1, y + 1], 0));
        b[0] = b[0].min(x);
        b[1] = b[1].min(y);
        b[2] = b[2].max(x + 1);
        b[3] = b[3].max(y + 1);
        *n += 1;
    }
    out
}
pub(crate) fn validate(s: &Sample, wh: (u32, u32), size: u32) -> Result<()> {
    ensure!(s.reviewed_sizes.contains(&size), "Unreviewed size");
    ensure!(
        matches!(
            s.evidence.as_str(),
            "reviewed" | "synthetic_mask" | "engine_mask" | "client_mask"
        ),
        "Frame must be reviewed or mask verified"
    );
    let mut ids = Set::new();
    let mut boxes = Set::new();
    for o in &s.objects {
        let [a, b, c, d] = o.bbox;
        ensure!(
            o.id != 0 && ids.insert(o.id) && boxes.insert(o.bbox),
            "Duplicate object"
        );
        ensure!(
            a < c && b < d && c <= wh.0 && d <= wh.1,
            "Box outside frame"
        );
    }
    if s.evidence == "reviewed" {
        ensure!(
            s.mask.is_none() && s.mask_hash.is_none() && s.mask_excludes.is_empty(),
            "Reviewed frames cannot bypass a supplied mask"
        );
    }
    if matches!(
        s.evidence.as_str(),
        "synthetic_mask" | "engine_mask" | "client_mask"
    ) {
        let p = s.mask.as_ref().context("No mask")?;
        ensure!(Some(sha(p)?) == s.mask_hash, "Mask changed");
        let im = image::open(p)?;
        ensure!(im.dimensions() == wh, "Mask size");
        let mask = im.as_luma16().context("Expected 16-bit instances")?;
        let stats = bounds(mask);
        for (&id, kind) in &s.mask_excludes {
            ensure!(
                stats.contains_key(&id)
                    && !ids.contains(&id)
                    && matches!(
                        kind.as_str(),
                        "lane" | "orb" | "neutral" | "summon" | "boss"
                    ),
                "Unexpected mask exclusion for ID {id}"
            );
        }
        ensure!(
            stats.len() == ids.len() + s.mask_excludes.len(),
            "Unaccounted visible instance. Reject whole frame"
        );
        for o in &s.objects {
            ensure!(
                stats.get(&o.id) == Some(&(o.bbox, o.pixels)),
                "Box disagrees with instance pixels"
            );
        }
    }
    Ok(())
}
pub(crate) fn letter(w: u32, h: u32, size: u32) -> (u32, u32, u32, u32) {
    let scale = size as f64 / w.max(h) as f64;
    let nw = ((w as f64 * scale).round() as u32).max(1);
    let nh = ((h as f64 * scale).round() as u32).max(1);
    (nw, nh, (size - nw) / 2, (size - nh) / 2)
}
// Review diagnostics and export must see exactly the same resized pixels.
pub(crate) fn training_view(im: &image::DynamicImage, size: u32) -> RgbImage {
    let (w, h) = im.dimensions();
    let (nw, nh, x, y) = letter(w, h, size);
    let mut rgb = RgbImage::from_pixel(size, size, Rgb([114; 3]));
    replace(
        &mut rgb,
        &im.resize_exact(nw, nh, FilterType::Lanczos3).to_rgb8(),
        x.into(),
        y.into(),
    );
    rgb
}

fn yolo(b: [u32; 4], w: u32, h: u32, size: u32) -> Result<[f64; 4]> {
    let (nw, nh, x, y) = letter(w, h, size);
    let [l, t, r, d] = b.map(f64::from);
    let (a, c) = (nw as f64 / w as f64, nh as f64 / h as f64);
    ensure!(
        (r - l) * a >= 1. && (d - t) * c >= 1.,
        "Subpixel object, reject frame"
    );
    Ok([
        x as f64 + (l + r) * a / 2.,
        y as f64 + (t + d) * c / 2.,
        (r - l) * a,
        (d - t) * c,
    ]
    .map(|v| v / size as f64))
}
pub fn export(
    input: &Path,
    out: &Path,
    size: u32,
    pool: bool,
    options: &quality::Options,
) -> Result<()> {
    export_checked(input, out, size, pool, options, None)
}

pub(crate) fn export_checked(
    input: &Path,
    out: &Path,
    size: u32,
    pool: bool,
    options: &quality::Options,
    checked: Option<&client_pairs::Checked<'_>>,
) -> Result<()> {
    ensure!(matches!(size, 320 | 640));
    ensure!(!out.exists(), "Choose a fresh output");
    let mut b: Batch = read(input)?;
    source_classes(&b)?;
    let mut roster = options.roster.clone();
    for file in &options.add {
        let extra: Batch = read(file)?;
        source_classes(&extra)?;
        for key in extra.classes {
            if !b.classes.contains(&key) {
                b.classes.push(key);
            }
        }
        b.samples.extend(extra.samples);
    }
    let current;
    let registry = if let Some(known) = checked {
        ensure!(
            options.npcs
                && !pool
                && options.add.is_empty()
                && b.samples == known.samples()
                && b.classes == known.roster().order,
            "Unexpected change to verified client batch"
        );
        roster = Some(known.roster().clone());
        Some(known.units())
    } else if options.npcs {
        ensure!(!pool, "Cannot pool heroes in an NPC export");
        let dir = home()?;
        current = npc::Catalog::training(&dir)?;
        let r = roster
            .as_mut()
            .context("Current roster required for NPCs")?;
        r.units(&dir, &current)?;
        Some(&current)
    } else {
        None
    };
    if let Some(ref mut r) = roster {
        r.extend(&mut b.classes)?;
        if options.npcs {
            r.pin_targets(&home()?)?;
            b.classes.clone_from(&r.order);
        }
    }
    let ids = mapping(&b.classes)?;
    groups(&b)?;
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let stage = tempfile::tempdir_in(parent)?;
    let root = stage.path();
    let mut manifest = fs::File::create(root.join("audit.jsonl"))?;
    let mut seen = Set::new();
    ensure!(
        options.npcs || b.classes.iter().all(|k| k.starts_with("hero_")),
        "Unit-aware manifests require --npcs"
    );
    let mut held = Vec::new();
    let names = if pool {
        vec!["hero".to_owned()]
    } else {
        b.classes.clone()
    };
    let mut counts = vec![0; names.len()];
    let mut splits = Set::new();
    for (i, s) in b.samples.iter_mut().enumerate() {
        ensure!(sha(&s.image)? == s.hash, "Image changed at frame {i}");
        if checked.is_none() {
            validate_origin(s).with_context(|| format!("Origin of frame {i}"))?;
        }
        let im = image::open(&s.image)?;
        let (w, h) = im.dimensions();
        validate(s, (w, h), size).with_context(|| format!("Frame {i}"))?;
        let mut hud_view = viewport::HudView::Unconfirmed;
        if s.evidence == "reviewed" {
            hud_view = review::scope(s, registry)?;
        } else if matches!(s.evidence.as_str(), "engine_mask" | "client_mask") {
            ensure!(
                options.npcs
                    && !pool
                    && s.view == "fly"
                    && !s.objects.is_empty()
                    && s.mask_excludes.is_empty(),
                "Native views require complete target masks"
            );
            hud_view = viewport::HudView::FullClear;
        } else if let Some(reg) = registry {
            if let Some(reason) = reg.populate(s, (w, h), size)? {
                held.push(serde_json::json!({"index":i,"input":s.hash,"group":s.group,"split":s.split,"reason":reason}));
                continue;
            }
            validate(s, (w, h), size)?;
        }
        if options.npcs {
            let omitted: Set<_> = s
                .objects
                .iter()
                .map(|o| &o.class)
                .filter(|k| !npc::target(k))
                .collect();
            if !omitted.is_empty() || s.view != "fly" {
                held.push(
                    serde_json::json!({"index":i,"input":s.hash,"group":s.group,"split":s.split,
                    "reason":"outside_training_scope","view":s.view,"classes":omitted}),
                );
                continue;
            }
        }
        let view = hud_view.viewport([w, h])?;
        let reason = if s.evidence == "reviewed"
            && s.origin.is_some()
            && hud_view == viewport::HudView::Unconfirmed
        {
            Some("hud_not_confirmed_clear")
        } else if s.objects.iter().any(|o| view.translate(o.bbox).is_none()) {
            Some("box_crosses_viewport")
        } else {
            None
        };
        if let Some(reason) = reason {
            held.push(
                serde_json::json!({"index":i,"input":s.hash,"group":s.group,"split":s.split,
                "reason":reason}),
            );
            continue;
        }
        let clock = chain::load(s).with_context(|| format!("Clock evidence for frame {i}"))?;
        ensure!(
            (!options.require_clock_proof && !options.require_active_play) || clock.is_some(),
            "Frame {i} lacks verified replay clock images"
        );
        let mut labels = String::new();
        for o in &s.objects {
            ensure!(
                npc::validate_team(&o.class, o.team),
                "Invalid side for unit {}",
                o.class
            );
            let cls = *ids
                .get(o.class.as_str())
                .context("Missing class in mapping")?;
            let cls = if pool { 0 } else { cls };
            let bbox = view.translate(o.bbox).context("Unreviewed clipping")?;
            let [x, y, bw, bh] = yolo(bbox, view.size[0], view.size[1], size)
                .with_context(|| format!("Frame {i}"))?;
            labels.push_str(&format!("{cls} {x:.9} {y:.9} {bw:.9} {bh:.9}\n"));
            counts[cls] += 1;
        }
        let rgb = training_view(&view.crop(im), size);
        let name = format!("f{:06}", seen.len());
        let split = &s.split;
        splits.insert(split.as_str());
        let images = root.join("images").join(split);
        let labs = root.join("labels").join(split);
        fs::create_dir_all(&images)?;
        fs::create_dir_all(&labs)?;
        let p = images.join(format!("{name}.png"));
        rgb.save(&p)?;
        let digest = sha(&p)?;
        ensure!(seen.insert(digest.clone()), "Repeated encoded frame at {i}");
        let label_path = labs.join(format!("{name}.txt"));
        fs::write(&label_path, labels)?;
        let label_sha256 = sha(&label_path)?;
        writeln!(
            manifest,
            "{}",
            serde_json::json!({"id":name,"source_dimensions":[w,h],"hud_view":hud_view,"size":size,"label_sha256":label_sha256,"group":s.group,"split":split,"view":s.view,"input":s.hash,"origin_sha256":s.origin.as_ref().map(|o|&o.sha256),"output":digest,"objects":s.objects,"evidence":s.evidence,"excluded_mask_ids":s.mask_excludes,"pooled":pool,"clock":clock,"mask_sha256":s.mask_hash})
        )?;
    }
    drop(manifest);
    ensure!(
        !seen.is_empty(),
        "No complete frames for this scope. Check targets, HUD review and visible bounds"
    );
    if !held.is_empty() {
        write(&root.join("held.json"), &held)?;
    }
    if let Some(reg) = registry {
        if checked.is_none() {
            ensure!(
                reg.source == install::identity()?.1,
                "Game changed during export"
            );
        }
        let mut links = reg.class_links();
        links.retain(|_, name| npc::target(name));
        write(
            &root.join("npc-review.json"),
            &serde_json::json!({"game":reg.source,"definition_sha256":reg.digest,"visual_classes":links,"held":held,"held_count":held.len(),"eligible":seen.len(),"scope":"heroes_and_npcs","coverage_only":true}),
        )?;
        println!("{} frames held for scope or visual review", held.len());
    }
    let mut yaml = format!(
        "path: {}\n",
        serde_json::to_string(
            &parent
                .canonicalize()?
                .join(out.file_name().context("Output directory")?)
                .to_string_lossy()
                .trim_start_matches(r"\\?\")
                .replace('\\', "/")
        )?
    );
    for split in ["train", "val", "test"] {
        if splits.contains(split) {
            yaml.push_str(&format!("{split}: images/{split}\n"));
        } else {
            yaml.push_str(&format!("{split}: null\n"));
        }
    }
    yaml.push_str("names:\n");
    for (i, n) in names.iter().enumerate() {
        yaml.push_str(&format!("  {i}: {n}\n"));
    }
    fs::write(root.join("data.yaml"), yaml)?;
    write(&root.join("classes.json"), &names)?;
    if let Some(r) = &roster {
        write(&root.join("roster.json"), r)?;
    }
    quality::inspect(root, options, true)?;
    fs::rename(root, out)?;
    println!(
        "{} images, {} labels at {size}. Counts {counts:?}",
        seen.len(),
        counts.iter().sum::<usize>()
    );
    Ok(())
}
#[derive(Deserialize)]
struct Legacy {
    actors: Vec<Body>,
    group: String,
    split: String,
    hashes: Map<String, String>,
    id: String,
}
#[derive(Deserialize)]
struct Body {
    id: u16,
    kind: String,
    hero: Option<u32>,
    bbox: Option<[u32; 4]>,
    visible_px: u64,
    relation: Option<String>,
    team: Option<u32>,
}
pub fn pairs(frames: &Path, clean: &Path, out: &Path) -> Result<()> {
    ensure!(!out.exists());
    let mut classes = Set::new();
    let mut pairs = Vec::new();
    let mut skipped = Vec::new();
    let mut entries = fs::read_dir(frames)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        if !e.file_type()?.is_dir() {
            continue;
        }
        let d = e.path();
        let m: Legacy = read(&d.join("frame.json"))?;
        ensure!(e.file_name().to_str() == Some(m.id.as_str()));
        let alt = clean.join(&m.id);
        if !alt.join("clean-mask.png").is_file() {
            skipped.push(m.id);
            continue;
        }
        let mut pair = vec![];
        let mut tiny = false;
        for view in ["hud", "clean"] {
            let (image, mask) = if view == "hud" {
                (d.join("image.png"), d.join("ids.png"))
            } else {
                (alt.join("clean.png"), alt.join("clean-mask.png"))
            };
            let hash = sha(&image)?;
            let mask_hash = sha(&mask)?;
            if view == "hud" {
                ensure!(
                    m.hashes.get("image.png") == Some(&hash)
                        && m.hashes.get("ids.png") == Some(&mask_hash),
                    "Source hashes"
                );
            }
            let im = image::open(&mask)?;
            let stats = bounds(im.as_luma16().context("Expected 16 bit IDs")?);
            ensure!(
                stats.keys().all(|id| m.actors.iter().any(|a| a.id == *id)),
                "Unmapped instance"
            );
            let mut objects = vec![];
            let mut mask_excludes = Map::new();
            let mut all_ids = Set::new();
            ensure!(
                m.actors.iter().all(|a| a.id != 0 && all_ids.insert(a.id)),
                "Duplicate or zero instance in input"
            );
            for a in &m.actors {
                if a.kind != "hero" {
                    if stats.contains_key(&a.id) {
                        mask_excludes.insert(a.id, a.kind.clone());
                    }
                    continue;
                }
                let hero = a.hero.context("Missing hero")?;
                let class = format!("hero_{hero}");
                classes.insert(hero);
                let item = stats.get(&a.id);
                if view == "hud" {
                    ensure!(
                        item.map(|v| v.0) == a.bbox && item.map_or(0, |v| v.1) == a.visible_px,
                        "Independent box mismatch {}",
                        m.id
                    );
                }
                if let Some(&(bbox, pixels)) = item {
                    if yolo(bbox, im.width(), im.height(), 320).is_err()
                        || pixels * 320 * 320 < 4 * (im.width().max(im.height()) as u64).pow(2)
                    {
                        tiny = true
                    }
                    objects.push(Item {
                        id: a.id,
                        class,
                        bbox,
                        pixels,
                        team: a.team,
                        relation: a.relation.clone(),
                    });
                }
            }
            pair.push(Sample {
                group: m.group.clone(),
                split: m.split.clone(),
                view: view.into(),
                image,
                mask: Some(mask),
                hash,
                origin: Some(SourceRef::from_file(&d.join("frame.json"))?),
                mask_hash: Some(mask_hash),
                objects,
                evidence: "synthetic_mask".into(),
                reviewed_sizes: vec![320, 640],
                mask_excludes,
            });
        }
        if tiny {
            skipped.push(m.id)
        } else {
            pairs.push(pair)
        }
    }
    ensure!(!pairs.is_empty(), "No usable pairs");
    let classes: Vec<_> = classes.iter().map(|n| format!("hero_{n}")).collect();
    fs::create_dir_all(out)?;
    for (name, k) in [("hud", 0), ("clean", 1), ("mixed", 2)] {
        let samples = pairs
            .iter()
            .enumerate()
            .map(|(i, p)| {
                p[if p[0].split != "train" {
                    0
                } else if k == 2 {
                    i % 2
                } else {
                    k
                }]
                .clone()
            })
            .collect();
        let b = Batch {
            classes: classes.clone(),
            samples,
        };
        groups(&b)?;
        write(&out.join(format!("{name}.json")), &b)?;
    }
    write(&out.join("excluded.json"), &skipped)?;
    println!(
        "{} paired scenes. {} excluded. {} hero identities.",
        pairs.len(),
        skipped.len(),
        classes.len()
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_team() {
        assert!(!identity("hero_enemy"));
        assert!(!identity("hero_7_ally"));
        assert!(identity("hero_7"));
        assert!(!identity("hero_07"));
    }
    #[test]
    fn pixels() {
        assert_eq!(
            yolo([0, 0, 1920, 1080], 1920, 1080, 640).unwrap(),
            [0.5, 0.5, 1., 0.5625]
        );
        assert!(yolo([0, 0, 1, 1], 1920, 1080, 320).is_err());
    }
    #[test]
    fn visible_only() {
        let mut m = image::ImageBuffer::new(4, 4);
        m.put_pixel(1, 2, image::Luma([2u16]));
        m.put_pixel(2, 1, image::Luma([2u16]));
        assert_eq!(bounds(&m)[&2], ([1, 1, 3, 3], 2));
    }
}

#[cfg(test)]
mod regression {
    use super::*;
    fn sample(name: &str, split: &str) -> Sample {
        Sample {
            group: "match1".into(),
            split: split.into(),
            image: "a.png".into(),
            hash: name.into(),
            view: "hud".into(),
            evidence: "reviewed".into(),
            origin: None,
            mask: None,
            mask_hash: None,
            reviewed_sizes: vec![640],
            mask_excludes: Map::new(),
            objects: vec![],
        }
    }
    #[test]
    fn leakage() {
        let mut b = Batch {
            classes: vec!["hero_1".into()],
            samples: vec![sample("a", "train"), sample("b", "test")],
        };
        assert!(groups(&b).is_err());
        b.samples[1].split = "train".into();
        assert!(groups(&b).is_ok());
        b.samples[1].hash = "a".into();
        assert!(groups(&b).is_err());
    }
    #[test]
    fn roles_cannot_change_identity() -> Result<()> {
        let mut results = vec![];
        for team in [2, 3] {
            for relation in ["self", "ally", "enemy"] {
                let v = serde_json::json!({"id":1,"hero":20,"kind":"hero","visible_px":15,"bbox":[0,0,3,5],"team":team,"relation":relation});
                let b: Body = serde_json::from_value(v)?;
                let hero = b.hero.context("unknown hero")?;
                results.push(format!("hero_{hero}"));
            }
        }
        assert!(results.iter().all(|v| v == "hero_20"));
        assert!(mapping(&["hero_20".into(), "hero_20".into()]).is_err());
        Ok(())
    }
    #[test]
    fn protected_or_unknown_inputs() {
        let mut s = sample("a", "train");
        assert!(validate(&s, (10, 10), 640).is_ok());
        assert!(validate(&s, (10, 10), 320).is_err());
        s.evidence = "pending".into();
        assert!(validate(&s, (10, 10), 640).is_err());
        s.evidence = "reviewed".into();
        s.objects = vec![Item {
            id: 1,
            class: "hero_1".into(),
            bbox: [0, 0, 11, 8],
            pixels: 0,
            team: None,
            relation: None,
        }];
        assert!(validate(&s, (10, 10), 640).is_err());
    }
}

pub fn filter(classes: &Path, hero: &[u32]) -> Result<Vec<usize>> {
    let names: Vec<String> = read(classes)?;
    let map = mapping(&names)?;
    let mut requested = Set::new();
    for id in hero {
        ensure!(
            requested.insert(*id),
            "Repeated identity {id}. A class filter cannot distinguish two instances."
        );
        ensure!(
            map.contains_key(format!("hero_{id}").as_str()),
            "Hero {id} is not trained in this class map"
        );
    }
    Ok(names
        .iter()
        .enumerate()
        .filter(|(_, name)| !hero.iter().any(|id| **name == format!("hero_{id}")))
        .map(|(i, _)| i)
        .collect())
}
#[test]
fn filter_resolves_indices() -> Result<()> {
    let d = tempfile::tempdir()?;
    let p = d.path().join("classes.json");
    write(&p, &["hero_1", "hero_20", "trooper", "hero_86"])?;
    assert_eq!(filter(&p, &[20, 1])?, vec![2, 3]);
    assert!(filter(&p, &[20, 20]).is_err());
    assert!(filter(&p, &[21]).is_err());
    Ok(())
}

#[cfg(test)]
mod export_contract {
    use super::*;
    use image::{GrayImage, ImageBuffer, Luma};
    #[test]
    fn rejects_partial_mask_and_preserves_audit() -> Result<()> {
        let d = tempfile::tempdir()?;
        let image = d.path().join("x.png");
        let p = d.path().join("m.png");
        GrayImage::new(32, 18).save(&image)?;
        let im: ImageBuffer<Luma<u16>, Vec<u16>> =
            ImageBuffer::from_fn(32, 18, |x, _| Luma([if x < 12 { 1 } else { 2 }]));
        im.save(&p)?;
        let item = Item {
            id: 1,
            class: "hero_7".into(),
            bbox: [0, 0, 12, 18],
            pixels: 216,
            team: Some(2),
            relation: Some("ally".into()),
        };
        let mut sample = Sample {
            image: image.clone(),
            hash: sha(&image)?,
            origin: None,
            mask: Some(p.clone()),
            mask_hash: Some(sha(&p)?),
            group: "game-1".into(),
            split: "train".into(),
            view: "clean".into(),
            evidence: "synthetic_mask".into(),
            objects: vec![item],
            reviewed_sizes: vec![320, 640],
            mask_excludes: Map::new(),
        };
        assert!(validate(&sample, (32, 18), 320).is_err());
        sample.mask_excludes.insert(2, "hero".into());
        assert!(validate(&sample, (32, 18), 320).is_err());
        sample.mask_excludes.insert(2, "lane".into());
        validate(&sample, (32, 18), 320)?;
        let cast = d.path().join("frame.json");
        write(
            &cast,
            &serde_json::json!({"id":d.path().file_name().unwrap().to_str().unwrap(),"group":"game-1","split":"train","hashes":{},"actors":[{"kind":"hero","id":1,"hero":7,"team":2,"relation":"ally","visible_px":216},{"kind":"lane","id":2,"visible_px":360}]}),
        )?;
        sample.origin = Some(SourceRef::from_file(&cast)?);
        validate_origin(&sample)?;
        let mut bad = sample.clone();
        bad.objects[0].class = "hero_2".into();
        assert!(validate_origin(&bad).is_err());
        bad.objects.clear();
        bad.mask_excludes.insert(1, "lane".into());
        validate(&bad, (32, 18), 320)?;
        assert!(validate_origin(&bad).is_err());
        let path = d.path().join("in.json");
        let batch = Batch {
            classes: vec!["hero_2".into(), "hero_7".into()],
            samples: vec![sample],
        };
        let missing = Batch {
            classes: vec!["hero_2".into()],
            samples: batch.samples.clone(),
        };
        assert!(source_classes(&missing).is_err());
        write(&path, &batch)?;
        for (pool, folder, expected) in [(true, "pool", "0 "), (false, "identities", "1 ")] {
            let out = d.path().join(folder);
            export(
                &path,
                &out,
                320,
                pool,
                &quality::Options {
                    preview: true,
                    stats: true,
                    min_train_images: 2,
                    min_train_groups: 1,
                    ..Default::default()
                },
            )?;
            let l = fs::read_to_string(out.join("labels/train/f000000.txt"))?;
            assert!(l.starts_with(expected));
            ensure!(out.join("previews/train/f000000.png").is_file());
            let stats: serde_json::Value = read(&out.join("stats.json"))?;
            assert_eq!(stats["instances"], 1);
            let cls = &stats["classes"][if pool { 0 } else { 1 }];
            assert_eq!(cls["train_image_gap"], 1);
            assert_eq!(cls["clock_train_image_gap"], 2);
            assert_eq!(cls["clock_train_group_gap"], 1);
            assert!(quality::coverage_report(&out, false).is_ok());
            let strict = quality::Options {
                require_active_play: true,
                ..Default::default()
            };
            let rejected = d.path().join(format!("{folder}-active"));
            assert!(export(&path, &rejected, 320, pool, &strict).is_err());
            assert!(!rejected.exists());
            let missing = quality::inspect(&out, &strict, false).unwrap_err();
            assert!(missing.to_string().contains("lacks a replay clock receipt"));
            let err = quality::coverage_report(&out, true).unwrap_err();
            assert!(err.to_string().contains("lacks a replay clock receipt"));
            assert_eq!(
                stats["classes"][if pool { 0 } else { 1 }]["split"]["train"]["images"],
                1
            );
            if !pool {
                assert_eq!(stats["classes"][0]["instances"], 0);
            }
            let plain = d.path().join(format!("{folder}-plain"));
            export(&path, &plain, 320, pool, &Default::default())?;
            assert!(!plain.join("previews").exists() && !plain.join("stats.csv").exists());
            for file in [
                "images/train/f000000.png",
                "labels/train/f000000.txt",
                "classes.json",
                "audit.jsonl",
            ] {
                assert_eq!(sha(&plain.join(file))?, sha(&out.join(file))?);
            }
            let spec = plain.join("data.yaml");
            let original = fs::read_to_string(&spec)?;
            fs::write(&spec, original.replace("  0: ", "  0: wrong_"))?;
            assert!(quality::inspect(&plain, &Default::default(), false).is_err());
            fs::write(&spec, &original)?;
            let rogue = plain.join("images/train/other.png");
            fs::copy(plain.join("images/train/f000000.png"), &rogue)?;
            assert!(quality::inspect(&plain, &Default::default(), false).is_err());
            fs::remove_file(rogue)?;
            fs::write(plain.join("labels/train/f000000.txt"), "")?;
            assert!(quality::inspect(&plain, &Default::default(), false).is_err());
            let row: serde_json::Value = read(&out.join("audit.jsonl"))?;
            assert_eq!(row["objects"][0]["class"], "hero_7");
            assert_eq!(row["objects"][0]["relation"], "ally");
            assert_eq!(row["objects"][0]["team"], 2);
            assert!(
                export(
                    &path,
                    &out,
                    320,
                    pool,
                    &quality::Options {
                        preview: true,
                        stats: true,
                        ..Default::default()
                    }
                )
                .is_err()
            );
        }
        Ok(())
    }
    #[test]
    fn replay_inset_exports_only_confirmed_whole_boxes() -> Result<()> {
        let d = tempfile::tempdir()?;
        let root = d.path();
        let image = root.join("frame.png");
        let mut frame = RgbImage::new(2560, 1440);
        for x in 0..128 {
            for y in 0..1440 {
                frame.put_pixel(x, y, Rgb([255, 0, 0]));
            }
        }
        frame.save(&image)?;
        viewport::previews(root, frame)?;
        let hash = sha(&image)?;
        let origin = root.join("decisions.json");
        let input = root.join("in.json");
        for (review, left, expected) in [
            ("unconfirmed", 128, false),
            ("inset_clear", 127, false),
            ("inset_clear", 128, true),
        ] {
            let bbox = [left, 72, 1280, 720];
            write(
                &origin,
                &serde_json::json!({
                    "match_id":1,"demo_sha256":"a".repeat(64),"split":"train",
                    "decisions":[{"frame_sha256":hash,"tick":3000,"disposition":"verified_full_frame",
                        "hud_view":review,"reviewed_sizes":[320,640],"actors":[
                            {"id":5,"class":"hero_7","disposition":"visible","bbox":bbox}]}]
                }),
            )?;
            write(
                &input,
                &serde_json::json!({
                    "classes":["hero_7"],"samples":[{"image":image,"hash":hash,
                        "group":"match-1","split":"train","view":"fly","evidence":"reviewed",
                        "origin":SourceRef::from_file(&origin)?,
                        "reviewed_sizes":[320,640],
                        "objects":[{"id":5,"class":"hero_7","team":2,"bbox":bbox,"pixels":0}]}]
                }),
            )?;
            for size in [320, 640] {
                let out = root.join(format!("{review}-{left}-{size}"));
                let run = export(&input, &out, size, false, &Default::default());
                if !expected {
                    assert!(run.unwrap_err().to_string().contains("No complete frames"));
                    assert!(!out.exists());
                    continue;
                }
                run?;
                assert_eq!(
                    sha(&out.join("images/train/f000000.png"))?,
                    sha(&root.join(format!("inset-{size}.png")))?
                );
                assert_eq!(
                    fs::read_to_string(out.join("labels/train/f000000.txt"))?,
                    "0 0.250000000 0.359375000 0.500000000 0.281250000\n"
                );
            }
        }
        Ok(())
    }
    #[test]
    fn reviewed_empty_and_changed_image() -> Result<()> {
        let d = tempfile::tempdir()?;
        let image = d.path().join("x.png");
        GrayImage::new(32, 18).save(&image)?;
        let sample = Sample {
            image: image.clone(),
            hash: sha(&image)?,
            origin: None,
            mask: None,
            mask_hash: None,
            group: "game-1".into(),
            split: "test".into(),
            view: "hud".into(),
            evidence: "reviewed".into(),
            objects: vec![],
            reviewed_sizes: vec![320, 640],
            mask_excludes: Map::new(),
        };
        let path = d.path().join("in.json");
        let batch = Batch {
            classes: vec!["hero_7".into()],
            samples: vec![sample],
        };
        write(&path, &batch)?;
        for size in [320, 640] {
            let out = d.path().join(size.to_string());
            export(&path, &out, size, false, &Default::default())?;
            assert!(fs::read_to_string(out.join("labels/test/f000000.txt"))?.is_empty());
        }
        GrayImage::new(16, 16).save(&image)?;
        let bad = d.path().join("bad");
        assert!(export(&path, &bad, 640, false, &Default::default()).is_err());
        assert!(!bad.exists());
        Ok(())
    }
}
