#[path = "lineup.rs"]
pub mod lineup;
#[path = "remeasure.rs"]
pub mod remeasure;
#[path = "similar.rs"]
pub mod similar;
use crate::{
    dataset::Item,
    preview::{self, Label},
    *,
};
use serde_json::json;
use std::collections::{BTreeMap as Map, BTreeSet as Set};
use std::fmt::Write;
use std::io::{BufRead, BufReader};

#[derive(clap::Args, Default, Debug)]
pub struct Options {
    /// Require complete hero + unit labels. Incompatible with hero-only reviews.
    #[arg(long)]
    pub npcs: bool,
    /// Reject renders and manual imports without original capture receipts.
    #[arg(long)]
    pub require_clock_proof: bool,
    /// Recheck active play against each original library recording. Implies clock proof.
    #[arg(long)]
    pub require_active_play: bool,
    #[arg(skip)]
    pub roster: Option<roster::Roster>,
    /// Additional manifests, reconciled by class name. Reject duplicate images and split leaks.
    #[arg(long = "add")]
    pub add: Vec<PathBuf>,
    /// Annotate copies under previews/<split>. Never touch training images.
    #[arg(long, visible_alias = "previews")]
    pub preview: bool,
    /// Include zero-count classes and split, scale and source coverage.
    #[arg(long)]
    pub stats: bool,
    /// Count distinct training images, not instances. Implies --stats.
    #[arg(long, default_value_t = 0)]
    pub min_train_images: usize,
    /// Number of independent groups containing the class in training.
    #[arg(long, default_value_t = 0)]
    pub min_train_groups: usize,
}
#[derive(Default, Serialize, Clone)]
pub struct Counts {
    instances: usize,
    images: usize,
    #[serde(skip)]
    groups: Set<String>,
    distinct_groups: usize,
    reviewed_images: usize,
    reviewed_groups: usize,
    clock_images: usize,
    clock_instances: usize,
    clock_groups: usize,
    #[serde(skip)]
    proved_matches: Set<String>,
    #[serde(skip)]
    verified_groups: Set<String>,
    center_grid: [usize; 9],
    reviewed_center_grid: [usize; 9],
    touches_edge: usize,
    small: usize,
    medium: usize,
    large: usize,
    by_view: Map<String, usize>,
    by_source_team: Map<String, usize>,
    by_source: Map<String, usize>,
}
impl Counts {
    // Count centers in thirds of the original viewport. Including padding
    // would hide underrepresented top and bottom positions.
    fn placement(&mut self, [l, t, r, b]: [u32; 4], [w, h]: [u32; 2], reviewed: bool) {
        let third = |a: u32, b: u32, n: u32| {
            ((u64::from(a) + u64::from(b)) * 3 / (2 * u64::from(n))) as usize
        };
        let slot = third(t, b, h) * 3 + third(l, r, w);
        self.center_grid[slot] += 1;
        if reviewed {
            self.reviewed_center_grid[slot] += 1;
        }
        self.touches_edge += usize::from(l == 0 || t == 0 || r == w || b == h);
    }
    fn add(&mut self, row: &Row, first: bool, area: f64) {
        self.instances += 1;
        if row.clock.is_some() {
            self.clock_instances += 1;
            if first {
                self.clock_images += 1;
                self.proved_matches.insert(row.group.clone());
                self.clock_groups = self.proved_matches.len();
            }
        }
        if first {
            self.images += 1;
            if row.evidence == "reviewed" {
                self.reviewed_images += 1;
                self.verified_groups.insert(row.group.clone());
                self.reviewed_groups = self.verified_groups.len();
            }
            self.groups.insert(row.group.clone());
            self.distinct_groups = self.groups.len();
        }
        *self.by_view.entry(row.view.clone()).or_default() += 1;
        *self.by_source.entry(row.evidence.clone()).or_default() += 1;
        if area < 32. * 32. {
            self.small += 1;
        } else if area < 96. * 96. {
            self.medium += 1;
        } else {
            self.large += 1;
        }
    }
}
#[derive(Deserialize)]
struct Row {
    id: String,
    group: String,
    split: String,
    view: String,
    evidence: String,
    input: String,
    #[serde(default)]
    clock: Option<chain::Clock>,
    output: String,
    objects: Vec<Item>,
    pooled: bool,
    source_dimensions: [u32; 2],
    #[serde(default)]
    hud_view: viewport::HudView,
    size: u32,
    label_sha256: String,
    #[serde(default)]
    excluded_mask_ids: Map<u16, String>,
}
const SPLITS: [&str; 3] = ["train", "val", "test"];
#[test]
fn placement_uses_unpadded_edges_and_handles_thirds() {
    let mut c = Counts::default();
    for y in [0, 99, 199] {
        for x in [0, 159, 319] {
            c.placement([x, y, x + 2, y + 2], [480, 300], true);
        }
    }
    assert_eq!(c.center_grid, [1; 9]);
    assert_eq!(c.touches_edge, 5);
    c.placement([u32::MAX - 1, 299, u32::MAX, 300], [u32::MAX, 300], false);
    assert_eq!(c.reviewed_center_grid, [1; 9]);
    assert_eq!(c.center_grid[8], 2);
    assert_eq!(c.touches_edge, 6);
}
fn rect_check(bbox: [u32; 4], raw: &Label, [w, h]: [u32; 2], side: u32) -> Result<()> {
    ensure!(
        w > 0 && h > 0 && matches!(side, 320 | 640),
        "Invalid dimensions"
    );
    let [x, y, a, b] = raw.box_yolo;
    let [l, t, r, d] = bbox;
    ensure!(l < r && t < d && r <= w && d <= h, "Invalid source box");
    for (n, p, q, len, edge) in [(w, l, r, a, x), (h, t, d, b, y)] {
        let view = ((n as f64 * side as f64 / w.max(h) as f64).round() as u32).max(1);
        let u = (side - view) / 2;
        for (input, output) in [(p, edge - len * 0.5), (q, edge + len * 0.5)] {
            let target = input as f64 * view as f64 / n as f64 + u as f64;
            ensure!(
                (target - output * side as f64).abs() < 0.00001,
                "Label edges changed during export"
            );
        }
    }
    Ok(())
}

fn verify_yaml(
    root: &Path,
    classes: &[String],
    frames: &Map<String, usize>,
    staging: bool,
) -> Result<()> {
    let source = fs::read_to_string(root.join("data.yaml"))?;
    let mut lines = source.lines();
    let declared: PathBuf = serde_json::from_str(
        lines
            .next()
            .and_then(|x| x.strip_prefix("path: "))
            .context("Missing dataset path")?,
    )?;
    ensure!(declared.is_absolute(), "Expected absolute dataset path");
    if !staging {
        ensure!(
            declared.canonicalize()? == root.canonicalize()?,
            "data.yaml points to a different dataset"
        );
    }
    for split in SPLITS {
        let target = if frames.contains_key(split) {
            format!("images/{split}")
        } else {
            "null".into()
        };
        ensure!(
            lines.next() == Some(format!("{split}: {target}").as_str()),
            "Unexpected {split} split in data.yaml"
        );
    }
    ensure!(lines.next() == Some("names:"), "Missing class names");
    for (i, key) in classes.iter().enumerate() {
        ensure!(
            lines.next() == Some(format!("  {i}: {key}").as_str()),
            "Wrong class {i} in data.yaml"
        );
    }
    ensure!(lines.next().is_none(), "Unexpected extra data.yaml field");
    Ok(())
}

pub fn inspect(root: &Path, opt: &Options, create: bool) -> Result<()> {
    let report = scan(root, opt, create)?;
    if !create {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }
    Ok(())
}
pub fn read_report(root: &Path) -> Result<serde_json::Value> {
    coverage_report(root, false)
}
pub fn coverage_report(root: &Path, require_clock_proof: bool) -> Result<serde_json::Value> {
    scan(
        root,
        &Options {
            require_clock_proof,
            ..Options::default()
        },
        false,
    )
}
fn scan(root: &Path, opt: &Options, create: bool) -> Result<serde_json::Value> {
    let classes: Vec<String> = read(&root.join("classes.json"))?;
    ensure!(
        !classes.is_empty() && classes.iter().collect::<Set<_>>().len() == classes.len(),
        "Invalid class map"
    );
    let roster: Option<roster::Roster> = root
        .join("roster.json")
        .exists()
        .then(|| read(&root.join("roster.json")))
        .transpose()?;
    if let Some(r) = &roster
        && classes != ["hero"]
    {
        ensure!(
            r.names.len() == classes.len()
                && classes.iter().all(|n| r.names.contains_key(n))
                && (r.order.is_empty() || r.order == classes),
            "Roster differs from exported class order"
        );
    }
    let npcs = classes
        .iter()
        .any(|k| k != "hero" && !k.starts_with("hero_"));
    let unit_review = if npcs {
        let record: serde_json::Value = read(&root.join("npc-review.json"))?;
        ensure!(
            record["scope"] == "heroes_and_npcs"
                && record["definition_sha256"]
                    .as_str()
                    .is_some_and(|s| s.len() == 64),
            "Missing unit evidence"
        );
        ensure!(
            classes.iter().all(|n| npc::visual(n) == n),
            "Obsolete split for a shared visual class"
        );
        let links = record["visual_classes"]
            .as_object()
            .context("Missing unit class map")?;
        ensure!(
            !links.is_empty()
                && links
                    .iter()
                    .all(|(source, v)| v == npc::visual(source) && classes.iter().any(|k| k == v))
                && classes
                    .iter()
                    .filter(|s| !s.starts_with("hero_"))
                    .all(|k| links.values().any(|v| k == v)),
            "Invalid unit class map"
        );
        Some(record)
    } else {
        ensure!(
            !root.join("npc-review.json").exists(),
            "Unexpected unit evidence"
        );
        None
    };
    let mut families = inventory::Inventory::default();
    let mut source_frames: Map<String, Map<String, usize>> = Map::new();
    let mut match_splits = Map::new();
    let mut capture_frames: Map<String, Map<String, usize>> = Map::new();
    let titles = classes
        .iter()
        .map(|n| {
            roster
                .as_ref()
                .and_then(|r| r.names.get(n))
                .unwrap_or(n)
                .clone()
        })
        .collect::<Vec<_>>();
    let mut counts = vec![
        Map::from([
            ("train", Counts::default()),
            ("val", Counts::default()),
            ("test", Counts::default())
        ]);
        classes.len()
    ];
    let mut seen = Set::new();
    let mut hashes = Set::new();
    let mut groups = Map::new();
    let mut frames = Map::new();
    let mut multiplicity = Map::<String, Map<usize, usize>>::new();
    let mut empty = 0;
    let mut total = 0;
    let mut expected = Set::new();
    let mut windows = Map::new();
    let mut hero_models_checked = 0usize;
    let mut resolution = None;
    for (i, line) in BufReader::new(fs::File::open(root.join("audit.jsonl"))?)
        .lines()
        .enumerate()
    {
        let row: Row = serde_json::from_str(&line?)?;
        ensure!(
            row.id == format!("f{i:06}") && SPLITS.contains(&row.split.as_str()),
            "Invalid frame identifier"
        );
        ensure!(
            resolution.replace(row.size).is_none_or(|n| n == row.size),
            "Resolution mismatch"
        );
        ensure!(
            groups
                .insert(row.group.clone(), row.split.clone())
                .is_none_or(|p| p == row.split),
            "Split leakage"
        );
        ensure!(
            !row.group.trim().is_empty()
                && matches!(
                    row.evidence.as_str(),
                    "reviewed" | "synthetic_mask" | "engine_mask" | "client_mask"
                )
                && matches!(row.size, 320 | 640),
            "Invalid audit metadata"
        );
        ensure!(
            !npcs || (!row.pooled && row.excluded_mask_ids.values().all(|v| v == "orb")),
            "Unsupported NPC exclusion"
        );
        if matches!(row.evidence.as_str(), "engine_mask" | "client_mask") {
            let matched = row.group.starts_with("match-");
            let input = if row.evidence == "client_mask" {
                let local = row.group.strip_prefix("practice-").is_some_and(|s| {
                    s.len() == 64
                        && s.bytes()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                });
                matches!(row.source_dimensions, [640, 360] | [1280, 720]) && (local || matched)
            } else {
                matched && row.source_dimensions == [2560, 1440]
            };
            ensure!(
                input
                    && npcs
                    && !row.objects.is_empty()
                    && row.view == "fly"
                    && row.hud_view == viewport::HudView::FullClear
                    && row.excluded_mask_ids.is_empty(),
                "Invalid engine mask evidence"
            );
        }
        let proof = if let Some(clock) = &row.clock {
            ensure!(
                row.evidence == "reviewed"
                    && row.view == "fly"
                    && row.source_dimensions == [2560, 1440],
                "Impossible clock source"
            );
            clock.check(&row.group, &row.input)?;
            if opt.require_active_play {
                let (mid, hash, tick) = clock.recording();
                let (prior, play, models) = match windows.entry(mid) {
                    std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::btree_map::Entry::Vacant(e) => {
                        let path = home()?
                            .join("library")
                            .join(mid.to_string())
                            .join(format!("{mid}.dem"));
                        ensure!(
                            install::sha(&path)? == hash,
                            "Different recording for match {mid}"
                        );
                        let (play, models) =
                            replay::play::with_models(&path, mid, install::identity()?.1.client)?;
                        ensure!(
                            install::sha(&path)? == hash,
                            "Recording changed for match {mid}"
                        );
                        e.insert((hash.to_owned(), play, models))
                    }
                };
                ensure!(prior == hash, "Multiple recordings for match {mid}");
                play.check(tick)
                    .with_context(|| format!("{} in match {mid}", row.id))?;
                for o in &row.objects {
                    if let Some(key) = o.class.strip_prefix("hero_") {
                        models
                            .check(tick, u32::from(o.id), key.parse::<u32>()?, o.team)
                            .with_context(|| {
                                format!("{} in match {mid}, tick {tick}, actor {}", row.id, o.id)
                            })?;
                        hero_models_checked += 1;
                    }
                }
            }
            "verified_replay"
        } else {
            ensure!(
                !opt.require_clock_proof && !opt.require_active_play,
                "{} lacks a replay clock receipt",
                row.id
            );
            if row.evidence == "reviewed" {
                "manual_review"
            } else {
                row.evidence.as_str()
            }
        };
        *capture_frames
            .entry(row.split.clone())
            .or_default()
            .entry(proof.to_owned())
            .or_default() += 1;
        families.add(&row.group, &row.split, &row.excluded_mask_ids)?;
        if let Some(id) = row
            .group
            .strip_prefix("match-")
            .and_then(|v| v.parse::<u32>().ok())
        {
            ensure!(
                id > 0
                    && row.group == format!("match-{id}")
                    && match_splits
                        .insert(id, row.split.clone())
                        .is_none_or(|old| old == row.split),
                "Invalid or repeated match across splits"
            );
        } else {
            ensure!(!row.group.starts_with("match-"), "Malformed match group");
        }
        *source_frames
            .entry(row.split.clone())
            .or_default()
            .entry(row.evidence.clone())
            .or_default() += 1;
        let png = format!("{}.png", row.id);
        let imgpath = root.join("images").join(&row.split).join(&png);
        let txtpath = root
            .join("labels")
            .join(&row.split)
            .join(format!("{}.txt", row.id));
        ensure!(
            hashes.insert(row.output.clone()) && install::sha(&imgpath)? == row.output,
            "Changed or duplicate image {}",
            row.id
        );
        ensure!(
            image::image_dimensions(&imgpath)? == (row.size, row.size),
            "Wrong encoded image size"
        );
        ensure!(
            install::sha(&txtpath)? == row.label_sha256,
            "Changed labels {}",
            row.id
        );
        expected.insert(imgpath.clone());
        expected.insert(txtpath.clone());
        let raw = fs::read_to_string(txtpath)?;
        let lines = raw
            .lines()
            .map(|s| Label::parse(s, classes.len()))
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            row.objects.len() == lines.len(),
            "Incomplete frame {}",
            row.id
        );
        if lines.is_empty() {
            empty += 1;
        }
        *multiplicity
            .entry(row.split.clone())
            .or_default()
            .entry(lines.len())
            .or_default() += 1;
        total += lines.len();
        *frames.entry(row.split.clone()).or_insert(0usize) += 1;
        let view = row.hud_view.viewport(row.source_dimensions)?;
        ensure!(
            row.hud_view == viewport::HudView::Unconfirmed
                || (row.evidence == "reviewed" && row.view == "fly")
                || (matches!(row.evidence.as_str(), "engine_mask" | "client_mask")
                    && row.view == "fly"
                    && row.hud_view == viewport::HudView::FullClear),
            "Unexpected HUD review"
        );
        let mut found = Set::new();
        for (obj, l) in row.objects.iter().zip(&lines) {
            ensure!(
                if row.pooled {
                    classes[l.cls] == "hero" && obj.class.starts_with("hero_")
                } else {
                    obj.class == classes[l.cls]
                },
                "Wrong class in {}",
                row.id
            );
            ensure!(
                npc::validate_team(&obj.class, obj.team),
                "Unit class and team conflict"
            );
            let bbox = view
                .translate(obj.bbox)
                .context("Box crosses the reviewed viewport")?;
            rect_check(bbox, l, view.size, row.size)?;
            let [_, _, bw, bh] = l.box_yolo;
            let count = counts[l.cls].get_mut(row.split.as_str()).unwrap();
            let team = match obj.team {
                Some(2) => "amber",
                Some(3) => "sapphire",
                Some(0 | 4) => "neutral",
                _ => "unknown",
            };
            *count.by_source_team.entry(team.into()).or_default() += 1;
            count.placement(bbox, view.size, row.evidence == "reviewed");
            count.add(
                &row,
                found.insert(l.cls),
                bw * bh * (row.size as f64).powi(2),
            );
        }
        if opt.preview {
            let dir = root.join("previews").join(&row.split);
            fs::create_dir_all(&dir)?;
            preview::draw(image::open(imgpath)?.into_rgb8(), &lines, &classes, &titles)
                .save(dir.join(png))?;
        }
        seen.insert(row.id);
    }
    ensure!(!seen.is_empty(), "No frames to inspect");
    verify_yaml(root, &classes, &frames, create)?;
    for kind in ["images", "labels"] {
        for d in fs::read_dir(root.join(kind))? {
            let d = d?;
            if d.file_type()?.is_file() && d.path().extension().is_some_and(|e| e == "cache") {
                continue;
            }
            ensure!(
                d.file_type()?.is_dir() && SPLITS.iter().any(|s| d.file_name() == *s),
                "Unexpected split"
            );
            for f in fs::read_dir(d.path())? {
                ensure!(expected.remove(&f?.path()), "Unexpected training file");
            }
        }
    }
    ensure!(expected.is_empty(), "Missing training files");
    let mut rows = Vec::new();
    let mut deficits = 0;
    let mut csv = String::from(
        "id,class,display_name,split,instances,images,distinct_groups,small,medium,large,train_image_gap,train_group_gap,reviewed_images,reviewed_groups,reviewed_instances,synthetic_instances,source_amber,source_sapphire,source_neutral,source_unknown,reviewed_train_image_gap,reviewed_train_group_gap,clock_images,clock_groups,clock_instances,clock_train_image_gap,clock_train_group_gap,top_left,top_middle,top_right,middle_left,middle_center,middle_right,bottom_left,bottom_middle,bottom_right,touches_edge,client_instances\n",
    );
    for (i, (name, c)) in classes.iter().zip(&counts).enumerate() {
        ensure!(
            name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "Unexpected class name"
        );
        let train = &c["train"];
        let need = opt.min_train_images.saturating_sub(train.images);
        let groups = opt.min_train_groups.saturating_sub(train.distinct_groups);
        let need_real = opt.min_train_images.saturating_sub(train.reviewed_images);
        let groups_real = opt.min_train_groups.saturating_sub(train.reviewed_groups);
        let need_clock = opt.min_train_images.saturating_sub(train.clock_images);
        let groups_clock = opt.min_train_groups.saturating_sub(train.clock_groups);
        let mut flags = Vec::new();
        if train.instances > 0 && train.center_grid[4] == train.instances {
            flags.push("only_center_third");
        }
        if need_real > 0 || groups_real > 0 {
            flags.push("below_reviewed_target");
        }
        if npc::shared(name)
            && (!train.by_source_team.contains_key("amber")
                || !train.by_source_team.contains_key("sapphire"))
        {
            flags.push("missing_source_side");
        }
        if name == "rat" && !train.by_source_team.contains_key("neutral") {
            flags.push("missing_neutral_source");
        }
        if train.instances == 0 {
            flags.push("no_train");
        }
        if c["val"].instances == 0 {
            flags.push("no_val");
        }
        if c["test"].instances == 0 {
            flags.push("no_test");
        }
        if !train.by_source.contains_key("reviewed") {
            flags.push("no_reviewed_train");
        }
        if !c["val"].by_source.contains_key("reviewed") {
            flags.push("no_reviewed_val");
        }
        if !c["test"].by_source.contains_key("reviewed") {
            flags.push("no_reviewed_test");
        }
        if need > 0 || groups > 0 {
            flags.push("below_training_target");
        }
        if !flags.is_empty() {
            deficits += 1;
        }
        for split in SPLITS {
            let a = &c[split];
            writeln!(
                csv,
                "{i},{name},\"{}\",{split},{},{},{},{},{},{},{need},{groups},{},{},{},{},{},{},{},{},{need_real},{groups_real},{},{},{},{need_clock},{groups_clock},{},{},{},{},{},{},{},{},{},{},{}",
                titles[i].replace('"', "\"\""),
                a.instances,
                a.images,
                a.distinct_groups,
                a.small,
                a.medium,
                a.large,
                a.reviewed_images,
                a.reviewed_groups,
                a.by_source.get("reviewed").copied().unwrap_or_default(),
                a.by_source
                    .get("synthetic_mask")
                    .copied()
                    .unwrap_or_default()
                    + a.by_source.get("engine_mask").copied().unwrap_or_default(),
                a.by_source_team.get("amber").copied().unwrap_or_default(),
                a.by_source_team
                    .get("sapphire")
                    .copied()
                    .unwrap_or_default(),
                a.by_source_team.get("neutral").copied().unwrap_or_default(),
                a.by_source_team.get("unknown").copied().unwrap_or_default(),
                a.clock_images,
                a.clock_groups,
                a.clock_instances,
                a.center_grid[0],
                a.center_grid[1],
                a.center_grid[2],
                a.center_grid[3],
                a.center_grid[4],
                a.center_grid[5],
                a.center_grid[6],
                a.center_grid[7],
                a.center_grid[8],
                a.touches_edge,
                a.by_source.get("client_mask").copied().unwrap_or_default()
            )?;
        }
        rows.push(json!({"id":i,"class":name,"display_name":titles[i],"color_rgb":preview::color(name),"split":c,"instances":c.values().map(|x|x.instances).sum::<usize>(),"images":c.values().map(|x|x.images).sum::<usize>(),"flags":flags,"train_image_gap":need,"train_group_gap":groups,"reviewed_train_image_gap":need_real,"reviewed_train_group_gap":groups_real,"clock_train_image_gap":need_clock,"clock_train_group_gap":groups_clock}));
    }
    let mut exclusions = families.report();
    let (scope, unsupported) = if let Some(receipt) = &unit_review {
        ensure!(
            receipt["eligible"] == seen.len()
                && receipt["held"]
                    .as_array()
                    .is_some_and(|entries| receipt["held_count"] == entries.len()),
            "Changed unit coverage"
        );
        exclusions
            .as_object_mut()
            .unwrap()
            .retain(|k, _| matches!(k.as_str(), "orb" | "deadhead"));
        for k in ["orb", "deadhead"] {
            exclusions[k]["status"] = json!("outside_unit_scope");
        }
        (
            "hero identities and NPCs",
            vec!["orb_open", "orb_closed", "deadhead"],
        )
    } else {
        (
            "hero identities",
            vec!["trooper", "neutral", "orb_open", "orb_closed", "deadhead"],
        )
    };
    let mut report = json!({"classes":rows,"frames":seen.len(),"instances":total,"empty":empty,"split_frames":frames,"class_count":classes.len(),"size":resolution,"groups":groups.len(),"classes_with_gaps":deficits,"train_image_target":opt.min_train_images,"train_group_target":opt.min_train_groups,"scale_note":"Area in exported pixels. Small below 32 squared, medium below 96 squared.","placement_note":"Box centers in thirds of the unpadded source image, row major from upper left. Edge contact counts boxes, not edges.","coverage_only":true,"source_frames":source_frames,"capture_frames":capture_frames,"match_splits":match_splits,"class_map_sha256":install::sha(&root.join("classes.json"))?,"excluded_families":exclusions,"scope":scope,"held_for_npcs":unit_review.as_ref().map(|r|&r["held_count"]),"unsupported":unsupported,"scale_authorized":false,"roster":roster});
    report["objects_per_frame"] = json!(multiplicity);
    if opt.require_active_play {
        report["verified_hero_models"] = json!(hero_models_checked);
        report["verified_active_play"] = json!(windows.iter().map(|(mid,(digest,play,_))|
        json!({"match_id":mid,"demo_sha256":digest,"play":play})).collect::<Vec<_>>());
    }
    if create && (opt.stats || opt.min_train_images > 0 || opt.min_train_groups > 0) {
        write(&root.join("stats.json"), &report)?;
        fs::write(root.join("stats.csv"), csv)?;
    }
    if create {
        println!(
            "Verified {} frames, {total} objects, {empty} negatives, {deficits} classes with coverage gaps",
            seen.len()
        );
    }
    Ok(report)
}
