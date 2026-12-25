//! Native images remain a distinct evidence type. A rendered mask is not
//! a recorded screenshot and cannot be submitted as one.
use crate::{
    dataset::{self, Batch, Item, Sample, SourceRef},
    install::{self, sha},
    npc, quality, read, replay, roster, write,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    schema: u32,
    reviewed_sizes: [u32; 2],
    runs: Vec<Decision>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    render: PathBuf,
    sha256: String,
    split: String,
    accepted: Vec<usize>,
    #[serde(default)]
    ordinary_ivy: Vec<IvyReview>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IvyReview {
    row: usize,
    actor: [u32; 2],
}
#[derive(Deserialize)]
struct Report {
    schema: u32,
    status: String,
    source: install::Source,
    demo: String,
    match_id: u32,
    active_play: bool,
    visibility_schema: u32,
    #[serde(default)]
    confirmation_requested: bool,
    profile: String,
    capture_size: [u32; 2],
    labels_produced: usize,
    mounted: crate::engine::Mount,
    unresolved_textures_or_models: Vec<String>,
    frames: Vec<Frame>,
}
#[derive(Deserialize)]
struct Frame {
    row: usize,
    view: Value,
    image: String,
    mask: String,
    image_sha256: String,
    mask_sha256: String,
    color_mask: String,
    color_mask_sha256: String,
    wrong_owner: u64,
    actors: Vec<Actor>,
    holds: Vec<String>,
    review_views: BTreeMap<u32, String>,
    nonfinite_channels: usize,
    background_nonfinite: usize,
    outside_color: u64,
    native: crate::engine::Rendered,
    confirmation: Option<crate::engine::Rendered>,
}
#[derive(Deserialize)]
struct Actor {
    actor: [u32; 2],
    visibility: Option<crate::engine::visibility::Visibility>,
    instance: u16,
    class: Option<String>,
    source: Option<String>,
    team: Option<u32>,
    omitted_pixels: u64,
    omitted_xyxy: Option<[u32; 4]>,
    pixels: u64,
    xyxy: Option<[u32; 4]>,
    changed_pixels: u64,
    changed_xyxy: Option<[u32; 4]>,
}

fn items(frame: &Frame, ordinary: &BTreeSet<[u32; 2]>) -> Result<Vec<Item>> {
    let ivy = frame
        .actors
        .iter()
        .filter(|a| a.pixels > 0 && a.source.as_deref() == Some("hero_20"))
        .map(|a| a.actor)
        .collect::<BTreeSet<_>>();
    ensure!(
        ivy == *ordinary,
        "Ordinary Ivy must be visually confirmed for each visible identity in row {}",
        frame.row
    );
    ensure!(
        frame.holds.is_empty()
            && frame.wrong_owner == 0
            && frame.nonfinite_channels == 0
            && frame.background_nonfinite == 0
            && frame.outside_color == 0
            && frame.view["mode"] == "fly"
            && frame.view["held_peers"] == 0,
        "Held frame {}",
        frame.row
    );
    let mut keys = BTreeSet::new();
    let mut objects = Vec::new();
    let comparison = &frame.view["comparison"];
    for (i, actor) in frame.actors.iter().enumerate() {
        ensure!(
            actor.instance as usize == i + 1 && actor.actor[0] > 0 && keys.insert(actor.actor[0]),
            "Invalid instance identity"
        );
        ensure!(
            actor.omitted_xyxy == actor.xyxy
                && actor.omitted_pixels <= actor.pixels
                && (actor.pixels == 0) == (actor.omitted_pixels == 0),
            "Omission color bounds differ from depth"
        );
        ensure!(
            actor.changed_xyxy == actor.xyxy
                && actor.changed_pixels <= actor.pixels
                && (actor.pixels == 0) == (actor.changed_pixels == 0),
            "Color bounds differ from depth"
        );
        let Some(bbox) = actor.xyxy else {
            ensure!(
                actor.pixels == 0 && actor.visibility.is_none(),
                "Hidden instance has pixels"
            );
            continue;
        };
        let class = actor.class.as_ref().context("Unresolved visible actor")?;
        let source = actor.source.as_deref().context("Missing recorded role")?;
        ensure!(
            actor.pixels > 0
                && actor.pixels <= 2560 * 1440
                && npc::target(source)
                && npc::visual(source) == class
                && npc::validate_team(class, actor.team)
                && npc::source_matches(source, actor.team),
            "Unsupported visible actor"
        );
        let [l, t, r, b] = bbox;
        ensure!(
            r <= 2560
                && b <= 1440
                && r.saturating_sub(l) >= 8
                && b.saturating_sub(t) >= 8
                && actor.pixels <= u64::from((r - l) * (b - t)),
            "Invalid or subpixel box at 320"
        );
        objects.push(Item {
            id: actor.instance,
            class: class.clone(),
            team: actor.team,
            relation: None,
            pixels: actor.pixels,
            bbox,
        });
    }
    ensure!(!objects.is_empty(), "No visible actors");
    frame
        .native
        .check_scene(&frame.view, frame.actors.iter().map(|a| a.actor))?;
    frame.native.verify(
        frame.row,
        frame.actors.len(),
        objects.iter().map(|o| o.pixels).sum(),
    )?;
    if let Some(repeat) = &frame.confirmation {
        let changes = frame.native.differences(repeat, frame.actors.len());
        ensure!(
            changes.is_empty(),
            "Confirmation disagrees on row {}: {changes:?}",
            frame.row
        );
        for (i, actor) in frame.actors.iter().enumerate() {
            if let Some(bbox) = actor.xyxy {
                actor
                    .visibility
                    .as_ref()
                    .context("Missing training-size evidence")?
                    .verify(bbox, repeat, i)?;
            }
        }
    } else {
        ensure!(
            frame.actors.iter().all(|actor| actor.visibility.is_none()),
            "Unexpected training-size evidence"
        );
    }
    for role in ["unit", "hero"] {
        let participant = frame
            .actors
            .iter()
            .find(|a| a.pixels > 0 && comparison[role] == json!(a.actor))
            .context("Missing participant")?;
        let source = participant
            .source
            .as_deref()
            .context("Unknown participant")?;
        if role == "hero" {
            ensure!(source.starts_with("hero_"), "Invalid hero");
        } else {
            let class = npc::visual(source);
            ensure!(
                replay::combat::Encounters::All.accepts(class) && comparison["class"] == class,
                "Wrong unit"
            );
            if class.starts_with("summon_") {
                ensure!(
                    frame.view["tick"].as_u64().is_some()
                        && comparison["hero_shot"] == frame.view["tick"]
                        && comparison["retaliation"].is_null(),
                    "Expected direct hit"
                );
            }
        }
    }
    Ok(objects)
}

fn sample(
    dir: &Path,
    report: &Report,
    frame: &Frame,
    split: &str,
    origin: &SourceRef,
    ordinary: &BTreeSet<[u32; 2]>,
) -> Result<Sample> {
    let name = format!("view-{:04}", frame.row);
    ensure!(
        frame.image == format!("{name}.png") && frame.mask == format!("{name}.ids.png"),
        "Unexpected image names"
    );
    for size in [320u32, 640] {
        let file = dir.join(format!("{name}.{size}.png"));
        ensure!(
            frame.review_views.get(&size) == Some(&sha(&file)?),
            "Review view at {size} changed"
        );
    }
    let objects = items(frame, ordinary)?;
    ensure!(
        frame.color_mask == format!("{name}.rgb-ids.png")
            && sha(&dir.join(&frame.color_mask))? == frame.color_mask_sha256,
        "Color evidence changed"
    );
    let colors = image::open(dir.join(&frame.color_mask))?;
    let rgb = colors
        .as_luma16()
        .context("Expected 16-bit color ownership mask")?;
    let depth = image::open(dir.join(&frame.mask))?;
    let ids = depth.as_luma16().context("Expected 16-bit instance mask")?;
    ensure!(
        rgb.dimensions() == (2560, 1440)
            && ids.dimensions() == rgb.dimensions()
            && rgb
                .iter()
                .zip(ids.iter())
                .all(|(&c, &id)| c == 0 || c == id),
        "Color identifies a different actor"
    );
    let bounds = dataset::bounds(rgb);
    ensure!(
        bounds.len() == objects.len()
            && frame
                .actors
                .iter()
                .all(|actor| bounds.get(&actor.instance).copied()
                    == actor.omitted_xyxy.map(|rect| (rect, actor.omitted_pixels))),
        "Color mask disagrees with reported ownership"
    );
    Ok(Sample {
        group: format!("match-{}", report.match_id),
        split: split.into(),
        image: dir.join(&frame.image),
        hash: frame.image_sha256.clone(),
        origin: Some(origin.clone()),
        view: "fly".into(),
        evidence: "engine_mask".into(),
        mask: Some(dir.join(&frame.mask)),
        mask_hash: Some(frame.mask_sha256.clone()),
        mask_excludes: BTreeMap::new(),
        reviewed_sizes: vec![320, 640],
        objects,
    })
}

fn approved(path: &Path, only: Option<&str>, require_confirmation: bool) -> Result<Vec<Sample>> {
    let review: Review = read(path)?;
    ensure!(
        review.schema == 1 && review.reviewed_sizes == [320, 640] && !review.runs.is_empty(),
        "Both training views must be reviewed"
    );
    let origin = SourceRef::from_file(path)?;
    let parent = origin.file.parent().context("Review parent")?;
    let mut samples = Vec::new();
    let source = install::identity()?.1;
    let mut used = BTreeSet::new();
    for d in review.runs {
        let path = parent.join(&d.render).canonicalize()?;
        ensure!(
            !d.accepted.is_empty() && d.sha256 == sha(&path)?,
            "Empty selection or render changed"
        );
        ensure!(
            matches!(d.split.as_str(), "train" | "val" | "test"),
            "Unknown split"
        );
        let report: Report = read(&path)?;
        report.mounted.check()?;
        ensure!(
            !require_confirmation || report.confirmation_requested,
            "Independent confirmation required"
        );
        ensure!(
            report
                .frames
                .iter()
                .all(|f| f.confirmation.is_some() == report.confirmation_requested),
            "Partial confirmation"
        );
        ensure!(
            report.unresolved_textures_or_models.is_empty(),
            "Unresolved actor or lighting inputs"
        );
        ensure!(
            report.schema == 1
                && report.status == "native_review_only"
                && report.source == source
                && report.active_play
                && report.visibility_schema == crate::engine::VISIBILITY_SCHEMA
                && report.labels_produced == 0
                && report.capture_size == [2560, 1440]
                && report.profile == crate::engine::profile_digest(),
            "Wrong render build, provenance or resolution"
        );
        if only.is_none() {
            let home = crate::home()?;
            let recording = replay::Recording::open(&home, report.match_id, source.client)?;
            ensure!(
                recording.digest() == report.demo,
                "Recording differs from render"
            );
        }
        let dir = path.parent().context("Render parent")?;
        let mut ivy = BTreeMap::<usize, BTreeSet<[u32; 2]>>::new();
        for entry in d.ordinary_ivy {
            ensure!(
                d.accepted.contains(&entry.row)
                    && ivy.entry(entry.row).or_default().insert(entry.actor),
                "Unselected or duplicate Ivy review"
            );
        }
        for i in d.accepted {
            ensure!(used.insert((d.sha256.clone(), i)), "Repeated approval");
            let mut matching = report.frames.iter().filter(|x| x.row == i);
            let f = matching.next().context("Unknown camera row")?;
            ensure!(matching.next().is_none(), "Ambiguous camera row");
            if only.is_some_and(|h| h != f.image_sha256) {
                continue;
            }
            samples.push(sample(
                dir,
                &report,
                f,
                &d.split,
                &origin,
                &ivy.remove(&i).unwrap_or_default(),
            )?);
        }
    }
    ensure!(!samples.is_empty(), "No reviewed frames");
    Ok(samples)
}

pub(crate) fn verify(path: &Path, s: &Sample) -> Result<()> {
    let choices = approved(path, Some(&s.hash), false)?;
    ensure!(
        choices.len() == 1 && serde_json::to_value(&choices[0])? == serde_json::to_value(s)?,
        "Sample differs from the native review"
    );
    Ok(())
}

fn pair(stage: &Path, samples: &[Sample]) -> Result<usize> {
    let mut previous = None;
    let mut count = 0;
    for size in [320u32, 640] {
        let root = stage.join(size.to_string());
        let lines = fs::read_to_string(root.join("audit.jsonl"))?;
        let rows = lines
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ensure!(
            rows.len() == samples.len(),
            "Exporter held back a reviewed frame"
        );
        let mut current = Vec::new();
        count = 0;
        for (row, sample) in rows.iter().zip(samples) {
            let path = sample
                .image
                .parent()
                .context("Source directory")?
                .join(format!(
                    "{}.{size}.png",
                    sample
                        .image
                        .file_stem()
                        .context("Missing stem")?
                        .to_string_lossy()
                ));
            ensure!(
                row["output"] == sha(&path)?
                    && row["input"] == sample.hash
                    && row["size"] == size
                    && row["evidence"] == sample.evidence
                    && row["split"] == sample.split
                    && row["group"] == sample.group
                    && row["objects"] == json!(sample.objects)
                    && row["mask_sha256"] == json!(sample.mask_hash),
                "Export differs from the reviewed image or instances"
            );
            current.push((row["input"].clone(), row["label_sha256"].clone()));
            count += sample.objects.len();
        }
        let fingerprint = (sha(&root.join("classes.json"))?, current);
        if let Some(first) = previous {
            ensure!(first == fingerprint, "Cross-size label or class drift");
        }
        previous = Some(fingerprint);
    }
    Ok(count)
}

pub(crate) fn run(
    home: &Path,
    review: &Path,
    out: &Path,
    preview: bool,
    require_confirmation: bool,
) -> Result<()> {
    let digest = sha(review)?;
    let samples = approved(review, None, require_confirmation)?;
    let meta = json!({"schema":1,"evidence":"engine_mask","clock_receipts":0,"visibility_schema":crate::engine::VISIBILITY_SCHEMA,"required_confirmation":require_confirmation,"notes":"Native engine renders. No game-window captures or HUD. Coverage only."});
    publish(
        home,
        review,
        out,
        preview,
        Input::Engine(samples),
        meta,
        &digest,
    )
}

pub(crate) enum Input<'a> {
    Engine(Vec<Sample>),
    Client(&'a crate::client_pairs::Checked<'a>),
}

pub(crate) fn publish(
    home: &Path,
    review: &Path,
    out: &Path,
    preview: bool,
    frames: Input<'_>,
    mut report: Value,
    digest: &str,
) -> Result<()> {
    ensure!(
        !out.exists() && !out.is_symlink(),
        "Choose a new paired dataset folder"
    );
    let (samples, checked) = match frames {
        Input::Engine(samples) => (samples, None),
        Input::Client(batch) => (batch.samples().to_vec(), Some(batch)),
    };
    ensure!(
        samples.iter().all(|v| report["evidence"] == v.evidence),
        "Mixed native evidence types"
    );
    let parent = out
        .parent()
        .filter(|v| !v.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stage = tempfile::tempdir_in(parent)?;
    let dir = stage.path();
    let (classes, current) = if let Some(client) = checked {
        (client.roster().order.clone(), None)
    } else {
        let current = roster::Roster::current(home)?;
        let mut roster = current.clone();
        roster.units(home, &npc::Catalog::training(home)?)?;
        roster.pin_targets(home)?;
        (roster.order, Some(current))
    };
    let batch = Batch { classes, samples };
    dataset::groups(&batch)?;
    let manifest = dir.join("approved.json");
    write(&manifest, &batch)?;
    let opt = quality::Options {
        npcs: true,
        roster: current,
        preview,
        stats: true,
        ..Default::default()
    };
    let absolute = parent
        .canonicalize()?
        .join(out.file_name().context("Dataset folder name")?);
    for size in [320u32, 640] {
        let side = size.to_string();
        let data = dir.join(&side);
        dataset::export_checked(&manifest, &data, size, false, &opt, checked)?;
        quality::read_report(&data)?;
        let yaml = data.join("data.yaml");
        let old = fs::read_to_string(&yaml)?;
        let (_, body) = old
            .split_once('\n')
            .context("Incomplete dataset configuration")?;
        let target = absolute
            .join(&side)
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .replace('\\', "/");
        fs::write(
            &yaml,
            format!("path: {}\n{body}", serde_json::to_string(&target)?),
        )?;
    }
    let count = pair(dir, &batch.samples)?;
    if let Some(client) = checked {
        client.check()?;
    }
    ensure!(sha(review)? == digest, "Selection changed during export");
    report["review_sha256"] = json!(digest);
    report["sizes"] = json!([320, 640]);
    report["images_per_size"] = json!(batch.samples.len());
    report["objects_per_size"] = json!(count);
    report["classes"] = json!(batch.classes.len());
    write(&dir.join("paired.json"), &report)?;
    fs::rename(dir, out)?;
    println!("{report}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn still() -> Value {
        let sha = "d".repeat(64);
        json!({
            "row":0,
            "view":{"mode":"fly","engine":9857,"held_peers":0,"comparison":{"bystanders":[],"hero":[77,98],"unit":[3412,96],"class":"neutral_drain_creature"}},
            "actors":[
                {"actor":[77,98],"class":"hero_67","source":"hero_67","team":3,"instance":1,"pixels":100,"xyxy":[30,30,40,40],"omitted_pixels":97,"omitted_xyxy":[30,30,40,40],"changed_pixels":99,"changed_xyxy":[30,30,40,40]},
                {"actor":[3412,96],"class":"neutral_drain_creature","source":"neutral_drain_creature","team":4,"instance":2,"pixels":100,"xyxy":[2550,20,2560,30],"omitted_pixels":100,"omitted_xyxy":[2550,20,2560,30],"changed_pixels":100,"changed_xyxy":[2550,20,2560,30]}
            ],
            "color_mask":"","color_mask_sha256":"","wrong_owner":0,
            "native":{"snow":{"state":"active","depth_sha256":sha,"surface_sha256":sha,"stable":true},"breakables":{"engine":9857,"vaults":0,"vault_actors":[],"active":8,"held":0,"other_subclasses":1,"inactive":2,"bind_pose":1},"color_ids":sha,"omission_colors":[sha,sha],"ambiguous_color":0,"nonfinite_omissions":0,"index":0,"passes":5,"omission_codes":[],"channels":[sha,sha,sha,sha],"restored_channels":[sha,sha,sha,sha],
                "check":{"nearer":0,"overlaps":0,"unowned":0,"outside":0,"foreground":200,"restored_color":true,"restored_depth":true},
                "color":sha,"depth":sha,"restored_color":sha,"restored_depth":sha,"ids":sha,"background_depth":sha,"background_color":sha},
            "image":"","mask":"","image_sha256":"","mask_sha256":"","review_views":{},
            "nonfinite_channels":0,"background_nonfinite":0,"outside_color":0,"holds":[]
        })
    }

    #[test]
    fn only_a_drawn_vault_can_cover_an_unlabelled_bystander() -> Result<()> {
        let mut frame = still();
        frame["view"]["comparison"]["bystanders"] = json!([{
            "actor":[3467,407],"class":"neutral_sinners_sacrifice","clear":8,
            "edge_check":false,"surface_mask":0,"transitioning":false,"class_in_scope":false
        }]);
        let accept =
            |value: &Value| items(&serde_json::from_value(value.clone())?, &BTreeSet::new());
        assert!(accept(&frame).is_err());
        let props = &mut frame["native"]["breakables"];
        props["vaults"] = json!(1);
        props["vault_actors"] = json!([[3467, 407]]);
        assert_eq!(accept(&frame)?.len(), 2);
        frame["native"]["breakables"]["vault_actors"][0][1] = json!(408);
        assert!(accept(&frame).is_err());
        for actor in [[0, 0], [77, 98], [77, 77]] {
            frame["view"]["comparison"]["bystanders"][0]["actor"] = json!(actor);
            frame["native"]["breakables"]["vault_actors"][0] = json!(actor);
            assert!(accept(&frame).is_err());
        }
        Ok(())
    }

    #[test]
    fn exact_clipped_subject_keeps_its_last_column() -> Result<()> {
        let result = items(&serde_json::from_value(still())?, &BTreeSet::new())?;
        assert_eq!(result.len(), 2);
        assert_eq!(result[1].bbox, [2550, 20, 2560, 30]);
        Ok(())
    }

    #[test]
    fn snow_evidence_must_be_present_even_for_a_dry_map() -> Result<()> {
        let mut frame = still();
        frame["native"]["snow"] = json!({"state":"inactive"});
        let f: Frame = serde_json::from_value(frame.clone())?;
        assert_eq!(items(&f, &BTreeSet::new())?.len(), 2);
        frame["native"].as_object_mut().unwrap().remove("snow");
        assert!(serde_json::from_value::<Frame>(frame).is_err());
        Ok(())
    }

    #[test]
    fn approved_confirmation_must_match_raw_surfaces_and_instances() -> Result<()> {
        let mut frame = still();
        frame["native"]["omission_colors"] = json!(["1".repeat(64), "2".repeat(64)]);
        frame["confirmation"] = frame["native"].clone();
        for (i, actor) in frame["actors"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            let signal = json!({"changed":2,"peak":33,"total":44});
            actor["visibility"] =
                json!({"omitted":(i+1).to_string().repeat(64),"at_320":signal,"at_640":signal});
        }
        let verify = |v: Value| items(&serde_json::from_value(v)?, &BTreeSet::new());
        assert_eq!(verify(frame.clone())?.len(), 2);
        for (path, replacement) in [
            ("/actors/0/visibility", Value::Null),
            ("/actors/0/visibility/omitted", json!("2".repeat(64))),
            ("/actors/0/visibility/at_320/changed", json!(0)),
            ("/actors/1/visibility/at_640/peak", json!(0)),
            ("/actors/1/visibility/at_640/total", json!(67)),
            ("/actors/1/visibility/at_640/total", json!(33)),
            ("/actors/0/visibility/at_320/changed", json!(5)),
        ] {
            let mut changed = frame.clone();
            *changed.pointer_mut(path).unwrap() = replacement;
            assert!(verify(changed).is_err(), "{path}");
        }
        for (path, replacement) in [
            ("/depth", json!("1".repeat(64))),
            ("/background_depth", json!("2".repeat(64))),
            ("/background_color", json!("3".repeat(64))),
            ("/color_ids", json!("4".repeat(64))),
            ("/ids", json!("5".repeat(64))),
            ("/omission_colors/1", json!("6".repeat(64))),
            ("/breakables/active", json!(9)),
            ("/snow/depth_sha256", json!("7".repeat(64))),
            ("/snow/surface_sha256", json!("9".repeat(64))),
            ("/snow/stable", json!(false)),
            ("/snow", json!({"state":"inactive"})),
            ("/check/foreground", json!(199)),
            ("/index", json!(1)),
            ("/check/restored_depth", json!(false)),
            ("/passes", json!(6)),
        ] {
            let mut changed = frame.clone();
            *changed["confirmation"].pointer_mut(path).unwrap() = replacement;
            assert!(verify(changed).is_err(), "{path}");
        }
        let mut changed = frame;
        for key in ["color", "restored_color"] {
            changed["confirmation"][key] = json!("0".repeat(64));
        }
        assert!(verify(changed).is_err());
        Ok(())
    }

    #[test]
    fn approval_cannot_override_missing_or_changed_measurements() -> Result<()> {
        for (path, replacement) in [
            ("/native/color_ids", json!("")),
            ("/native/snow/stable", json!(false)),
            ("/native/snow/depth_sha256", json!("bad")),
            ("/native/snow/surface_sha256", json!("bad")),
            ("/native/omission_colors", json!([])),
            ("/native/omission_colors/1", json!("bad")),
            ("/native/ambiguous_color", json!(1)),
            ("/native/nonfinite_omissions", json!(1)),
            ("/wrong_owner", json!(1)),
            ("/actors/0/omitted_pixels", json!(101)),
            ("/actors/1/omitted_xyxy/2", json!(2559)),
            ("/native/channels/1", json!("a".repeat(64))),
            ("/native/restored_channels/3", json!("b".repeat(64))),
            ("/native/index", json!(3)),
            ("/native/breakables/engine", json!(9855)),
            ("/native/breakables/held", json!(1)),
            ("/native/breakables/vaults", json!(1)),
            ("/native/breakables/vault_actors", json!([[3828, 862]])),
            (
                "/view/comparison/bystanders",
                json!([{"actor":[83,764],"class":"hero_31",
                "clear":20,"edge_check":true,"surface_mask":0,"transitioning":true,"class_in_scope":true}]),
            ),
            ("/native/breakables/bind_pose", json!(9)),
            ("/native/omission_codes", json!([1, 1])),
            ("/native/check/restored_depth", json!(false)),
            ("/native/restored_color", json!("a".repeat(64))),
            ("/native/ids", json!("")),
            ("/native/check/foreground", json!(199)),
            ("/native/check/nearer", json!(1)),
            ("/native/check/overlaps", json!(1)),
            ("/native/check/outside", json!(1)),
            ("/native/check/unowned", json!(1)),
            ("/native/passes", json!(4)),
            ("/view/mode", json!("eye")),
            ("/view/held_peers", json!(1)),
            ("/view/comparison/unit/1", json!(97)),
            ("/view/comparison/hero", json!([3412, 96])),
            ("/view/comparison/class", json!("neutral_plant")),
            ("/actors/0/instance", json!(2)),
            ("/actors/1/actor/0", json!(77)),
            ("/actors/1/team", json!(3)),
            ("/actors/0/changed_pixels", json!(101)),
            ("/actors/1/changed_xyxy/2", json!(2559)),
            ("/actors/1/source", json!("hero_2")),
            ("/actors/1/class", Value::Null),
            ("/holds", json!(["unresolved_peer"])),
            ("/nonfinite_channels", json!(1)),
            ("/outside_color", json!(4)),
            ("/background_nonfinite", json!(1)),
        ] {
            let mut input = still();
            *input.pointer_mut(path).unwrap() = replacement;
            assert!(
                items(&serde_json::from_value(input)?, &BTreeSet::new()).is_err(),
                "accepted {path}"
            );
        }
        Ok(())
    }

    #[test]
    fn excluded_form_and_subpixel_objects_stay_out() -> Result<()> {
        let mut ivy = still();
        for field in ["class", "source"] {
            ivy["actors"][0][field] = json!("hero_20");
        }
        let mut ivy: Frame = serde_json::from_value(ivy)?;
        assert!(items(&ivy, &BTreeSet::new()).is_err());
        assert!(items(&ivy, &BTreeSet::from([[77, 99]])).is_err());
        let ordinary = BTreeSet::from([[77, 98]]);
        assert_eq!(items(&ivy, &ordinary)?.len(), 2);
        ivy.holds.push("unknown_visible_form".into());
        assert!(items(&ivy, &ordinary).is_err());
        let mut small = still();
        for field in ["xyxy", "changed_xyxy", "omitted_xyxy"] {
            small["actors"][0][field] = json!([30, 30, 50, 35]);
        }
        assert!(items(&serde_json::from_value(small)?, &BTreeSet::new()).is_err());
        Ok(())
    }
}
