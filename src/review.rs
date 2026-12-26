//! Convert a full-frame manual review to a typed sample. All on-screen
//! heroes get an explicit disposition. Suggestions cannot sign a review.
use crate::{
    dataset::{Batch, Item, Sample},
    *,
};
use serde_json::json;

#[path = "recheck.rs"]
pub mod recheck;
use std::collections::{BTreeMap as Map, BTreeSet as Set};

#[derive(clap::Args)]
pub struct Review {
    /// Directory holding the matching replay index.
    pub index: PathBuf,
    /// Folder holding one or more subdirectories written by capture.
    pub captures: PathBuf,
    /// Fresh output for templates or a reviewed manifest.
    pub out: PathBuf,
    /// Filled-in decisions from a prior template. Omit to draft a template.
    #[arg(long)]
    pub decisions: Option<PathBuf>,
    /// Reject unlikely box positions and omitted high-visibility candidates.
    #[arg(long, requires = "decisions")]
    pub cross_check: bool,
    #[arg(long,default_value="test",value_parser=["train","val","test"])]
    pub split: String,
    /// Account for every NPC as well as every hero in this frame.
    #[arg(long)]
    pub npcs: bool,
    /// Optional side check for fixed objectives. Never supplies visual evidence.
    #[arg(long, requires = "npcs")]
    pub locations: Option<PathBuf>,
    /// Review only deliberate empty views planned from this original hero queue.
    #[arg(long, requires = "npcs")]
    pub empty_from: Option<PathBuf>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    frame_sha256: String,
    tick: u32,
    disposition: String,
    #[serde(default)]
    hud_view: viewport::HudView,
    #[serde(default)]
    reviewed_sizes: Vec<u32>,
    actors: Vec<DecisionActor>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionActor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patron_phase: Option<u32>,
    id: u32,
    class: String,
    disposition: String,
    bbox: Option<[u32; 4]>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unit_definition_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    location_sha256: Option<String>,
    match_id: u32,
    demo_sha256: String,
    split: String,
    decisions: Vec<Decision>,
}
fn actor_key(a: &replay::Actor) -> Option<String> {
    if a.kind == "CCitadelPlayerPawn" {
        return Some(format!("hero_{}", a.hero.filter(|v| *v > 0)?));
    }
    let u = a.unit.as_ref()?;
    if u.reason.as_deref() == Some("carrier") {
        return None;
    }
    Some(u.class.clone().unwrap_or_else(|| "unresolved_npc".into()))
}
fn visible_as(class: &str) -> &'static str {
    if class.starts_with("hero_")
        || class.starts_with("neutral_")
        || npc::shared(npc::visual(class))
    {
        "visible"
    } else {
        "visible_team_confirmed"
    }
}
pub(crate) fn confirmed_status(empty: bool) -> &'static str {
    if empty {
        "verified_empty_frame"
    } else {
        "verified_full_frame"
    }
}
fn conclude(
    decision: &Decision,
    expected: &Decision,
    f: &replay::Frame,
    image: &Path,
    group: &str,
    split: &str,
) -> Result<Option<Sample>> {
    ensure!(
        decision.frame_sha256 == expected.frame_sha256 && decision.tick == expected.tick,
        "Changed frame or tick"
    );
    if decision.disposition == "hold" {
        return Ok(None);
    }
    ensure!(
        (decision.disposition == "verified_full_frame"
            || decision.disposition == "verified_empty_frame")
            && !decision.reviewed_sizes.is_empty()
            && decision
                .reviewed_sizes
                .iter()
                .all(|n| matches!(n, 320 | 640)),
        "Missing full-frame or size review"
    );
    let mut ids = Set::new();
    let mut objects = vec![];
    for d in &decision.actors {
        ensure!(ids.insert(d.id), "Duplicate actor");
        let actor = f
            .actors
            .iter()
            .find(|a| {
                a.entity == d.id
                    && expected
                        .actors
                        .iter()
                        .any(|e| e.id == d.id && e.class == d.class)
            })
            .context("Unknown actor")?;
        let key = actor_key(actor).context("Unresolved identity")?;
        ensure!(key == d.class, "Actor differs from replay");
        match d.disposition.as_str() {
            "not_visible" if d.bbox.is_none() => (),
            "stone_form" if d.bbox.is_none() && key == "hero_20" => (),
            state if state == visible_as(&key) && key != "unresolved_npc" => {
                ensure!(
                    actor.unit.as_ref().is_none_or(|u| u.in_stream),
                    "Unit left the replay stream. Hold the frame"
                );
                ensure!(
                    actor.known_form() && actor.patron_phase == d.patron_phase,
                    "Unknown or changed hero model or Patron phase. Re-index or hold this frame"
                );
                let bbox = d.bbox.context("Visible actor needs a reviewed box")?;
                ensure!(
                    npc::source_matches(&key, actor.team.map(u32::from)),
                    "Unit team mismatch"
                );
                ensure!(
                    actor.review_candidate(),
                    "Check dead or transitioning actor separately"
                );
                objects.push(Item {
                    id: u16::try_from(actor.entity)?,
                    class: npc::visual(&key).to_owned(),
                    bbox,
                    pixels: 0,
                    team: actor.team.map(u32::from),
                    relation: None,
                })
            }
            _ => bail!("Unresolved or conflicting actor disposition. Hold the frame"),
        }
    }
    ensure!(
        expected.actors.iter().all(|a| ids.contains(&a.id)),
        "Incomplete frame review"
    );
    ensure!(
        decision.disposition == confirmed_status(objects.is_empty()),
        "An empty frame requires an explicit empty review. A positive frame needs a visible actor"
    );
    let s = Sample {
        group: group.into(),
        split: split.into(),
        image: image.canonicalize()?,
        hash: decision.frame_sha256.clone(),
        view: "fly".into(),
        evidence: "reviewed".into(),
        origin: None,
        mask: None,
        mask_hash: None,
        mask_excludes: Map::new(),
        reviewed_sizes: decision.reviewed_sizes.clone(),
        objects,
    };
    for &side in &s.reviewed_sizes {
        dataset::validate(&s, image::image_dimensions(image)?, side)?;
    }
    Ok(Some(s))
}
pub(crate) fn scope(s: &Sample, registry: Option<&npc::Catalog>) -> Result<viewport::HudView> {
    if let Some(o) = &s.origin {
        let d: ReviewFile = read(&o.file)?;
        ensure!(
            d.unit_definition_sha256.as_deref() == registry.map(|x| x.digest.as_str()),
            "Re-review entire frame for the selected NPC scope"
        );
        return d
            .decisions
            .into_iter()
            .find(|row| row.frame_sha256 == s.hash)
            .map(|row| row.hud_view)
            .context("No HUD review for source frame");
    }
    ensure!(registry.is_none(), "No full NPC review supplied");
    Ok(viewport::HudView::Unconfirmed)
}
pub(crate) fn check_decision(path: &Path, s: &Sample) -> Result<()> {
    let source: ReviewFile = read(path)?;
    ensure!(
        s.view == "fly"
            && source.split == s.split
            && s.group == format!("match-{}", source.match_id),
        "Changed reviewed group or split"
    );
    let mut it = source.decisions.iter().filter(|d| d.frame_sha256 == s.hash);
    let d = it.next().context("Image has no source decision")?;
    ensure!(
        it.next().is_none()
            && d.disposition == confirmed_status(s.objects.is_empty())
            && d.reviewed_sizes == s.reviewed_sizes,
        "Changed size review or decision"
    );
    let mut visible = Map::new();
    for a in &d.actors {
        match (a.disposition.as_str(), a.bbox) {
            ("not_visible", None) => (),
            ("stone_form", None) if a.class == "hero_20" => (),
            (v, Some(b)) if v == visible_as(&a.class) && a.class != "unresolved_npc" => ensure!(
                (!a.class.starts_with("patron_") || a.patron_phase == Some(0))
                    && visible.insert(a.id, (&a.class, b)).is_none(),
                "Unverified Patron form or duplicate source actor"
            ),
            _ => bail!("Incomplete source decision"),
        }
    }
    for o in &s.objects {
        ensure!(
            visible
                .remove(&u32::from(o.id))
                .is_some_and(|(k, box_)| npc::visual(k) == o.class
                    && o.bbox == box_
                    && npc::source_matches(k, o.team)),
            "Actor or box differs from the review"
        );
    }
    ensure!(visible.is_empty(), "Missing an actor from the review");
    Ok(())
}
fn template(frame: &replay::Frame, digest: String, npcs: bool) -> Decision {
    // Include every actor in the selected scope. In particular do not assume geometry finds all
    // limbs, characters outside the approximate frustum or moving effects.
    let actors = frame
        .actors
        .iter()
        .filter(|o| npcs || o.kind == "CCitadelPlayerPawn")
        .filter_map(|o| {
            Some(DecisionActor {
                patron_phase: o.patron_phase,
                id: o.entity,
                class: actor_key(o)?,
                disposition: "pending".into(),
                bbox: None,
            })
        })
        .collect();
    Decision {
        frame_sha256: digest,
        tick: frame.tick,
        actors,
        disposition: "hold".into(),
        hud_view: viewport::HudView::Unconfirmed,
        reviewed_sizes: vec![],
    }
}
pub fn run(home: &Path, a: Review) -> Result<()> {
    ensure!(!a.out.exists(), "Use a fresh output directory");
    let idx: replay::Index = read(&a.index.join("index.json"))?;
    let play = idx.active()?;
    ensure!(
        !idx.needs_hero_models(),
        "Re-index with hero model evidence into a fresh directory"
    );
    let src = install::identity()?.1;
    ensure!(idx.client == src.client, "Stale index");
    let map = geo::Map::open(&install::active(home, &src)?)?;
    let mut roster = roster::Roster::current(home)?;
    let registry = if a.npcs {
        let cat = npc::Catalog::current(home)?;
        cat.verify(&idx, &a.index.join("npcs.json"))?;
        roster.units(home, &cat)?;
        Some(cat)
    } else {
        None
    };
    let location_sha256 = a
        .locations
        .as_ref()
        .map(|p| locations::check(p, registry.as_ref().context("Require --npcs")?, &idx))
        .transpose()?;
    let unit_definition_sha256 = registry.as_ref().map(|cat| cat.digest.clone());
    ensure!(
        a.empty_from.is_none() || (a.npcs && (a.decisions.is_none() || a.cross_check)),
        "An empty review needs --npcs and --cross-check when applying decisions"
    );
    let mut expected = Vec::new();
    let mut sources = Map::new();
    let mut traces = Vec::new();
    let mut projections = Vec::new();
    let mut paths = fs::read_dir(a.captures)?.collect::<std::io::Result<Vec<_>>>()?;
    paths.sort_by_key(|x| x.file_name());
    for e in paths {
        if !e.file_type()?.is_dir() {
            continue;
        }
        let d = e.path();
        let data: serde_json::Value = read(&d.join("pending.json"))?;
        let row = &data["requested"];
        chain::check_training_row(row)?;
        let empty = row["identity"] == "empty_scene";
        ensure!(
            empty == a.empty_from.is_some(),
            "Review a dedicated empty-scene batch with --empty-from"
        );
        if row["mode"] != "fly"
            || !row["identity"].as_str().is_some_and(|x| {
                empty
                    || x.starts_with("hero_")
                    || (a.npcs && roster.names.contains_key(npc::visual(x)))
            })
        {
            continue;
        }
        ensure!(
            data["source"] == serde_json::to_value(&src)?
                && data["demo_sha256"] == idx.demo
                && data["match_id"] == idx.match_id
                && data["view"] == "clean",
            "Different game, replay or unsupported view"
        );
        let tick: u32 = serde_json::from_value(data["reported_demo_tick"].clone())?;
        let engine: u32 = serde_json::from_value(data["reported_engine_tick"].clone())?;
        let from: u32 = serde_json::from_value(data["from"].clone())?;
        capture::confirmed(row, tick, engine, from)?;
        let frame = idx
            .frames
            .iter()
            .find(|f| f.tick == tick && f.net == engine)
            .context("Replay frame not found")?;
        let pose: [f64; 6] = serde_json::from_value(data["reported_pose"].clone())?;
        let line = format!(
            "setpos {} {} {};setang {} {} {}",
            pose[0], pose[1], pose[2], pose[3], pose[4], pose[5]
        );
        capture::verify_pose(row, Some(&line))?.context("Camera missing")?;
        let path = d.join("frame.png");
        let digest = install::sha(&path)?;
        ensure!(
            data["png_hash"] == digest
                && sources
                    .insert(digest.clone(), (frame, path.clone()))
                    .is_none(),
            "Duplicate or changed frame"
        );
        let (w, h) = image::image_dimensions(&path)?;
        let target: u32 = serde_json::from_value(row["target"].clone())?;
        let candidates = plan::inspect_view(&map, frame, pose, target, w, h);
        if let Some(original) = &a.empty_from {
            ensure!(
                data == chain::pending(&d)? && data["clock_proof"]["requested"] == *row,
                "Empty scenes require a verified replay clock"
            );
            plan::controls::check_empty(&map, &idx, frame, row, original)?;
            ensure!(
                !candidates.iter().any(|o| o.watch),
                "A possible actor is in the recorded view"
            );
        } else {
            let hero = candidates
                .iter()
                .find(|o| o.primary)
                .context("No primary actor")?;
            ensure!(
                !hero.transitioning
                    && row["identity"] == hero.class
                    && frame
                        .actors
                        .iter()
                        .any(|o| o.entity == target && row["serial"] == o.serial),
                "Primary actor mismatch"
            );
        }
        expected.push(template(frame, digest.clone(), a.npcs));
        let no_health_signal: Vec<_> = frame
            .actors
            .iter()
            .filter(|o| o.hp.is_none_or(|v| v <= 0) && o.review_candidate())
            .map(|o| o.entity)
            .collect();
        let inactive: Vec<_> = frame
            .actors
            .iter()
            .filter(|o| o.in_stream == Some(false) || o.unit.as_ref().is_some_and(|u| !u.in_stream))
            .map(|o| o.entity)
            .collect();
        let lens_risks = plan::lens_risks(
            frame,
            [pose[0] as f32, pose[1] as f32, pose[2] as f32],
            target,
        );
        let transitioning: Vec<_> = candidates
            .iter()
            .filter(|o| o.transitioning && o.watch)
            .map(|o| o.id)
            .collect();
        let pickups = idx.pickup_scan.then(|| {
            plan::events::pickup_hints(
                &map,
                [pose[0] as f32, pose[1] as f32, pose[2] as f32],
                [pose[3] as f32, pose[4] as f32],
                target,
                frame,
            )
        });
        let enclosure = map.enclosure([pose[0] as f32, pose[1] as f32, pose[2] as f32]);
        let guardian_cues = if a.npcs {
            plan::guardian::inspect(&path, frame, pose, &candidates)?
        } else {
            Vec::new()
        };
        for reading in guardian_cues.iter().filter(|row| row.check_color) {
            println!(
                "Inspect Guardian color at tick {tick}, actor {}, {} px. See guardian_cues in evidence.json",
                reading.id, reading.size
            );
        }
        traces.push(json!({
            "guardian_cues": guardian_cues, "active_play": play.contains(tick),
            "camera_surfaces": enclosure, "pickup_candidates": pickups,
            "check_respawn": transitioning, "close_actors": lens_risks,
            "no_health_signal": no_health_signal, "out_of_stream": inactive,
            "frame_sha256": digest, "path": path, "tick": tick,
            "queue_row": data["queue_row"], "geometry_only": candidates,
            "dimensions": [w,h], "target": target, "pose": pose, "from": from,
            "engine": engine
        }));
        projections.push((w, candidates, enclosure.suspect));
    }
    ensure!(!expected.is_empty(), "No fly captures");
    let parent = a
        .out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let stage = tempfile::tempdir_in(parent)?;
    let out = stage.path();
    if let Some(decisions) = a.decisions {
        let d: ReviewFile = read(&decisions)?;
        ensure!(
            d.location_sha256 == location_sha256
                && d.unit_definition_sha256 == unit_definition_sha256
                && d.demo_sha256 == idx.demo
                && d.match_id == idx.match_id
                && d.split == a.split
                && d.decisions.len() == expected.len(),
            "Changed review inputs"
        );
        let group = format!("match-{}", idx.match_id);
        let mut classes = vec![];
        let mut current = roster.clone();
        if !a.npcs {
            current.pin(home, None)?;
        }
        current.extend(&mut classes)?;
        let mut samples = vec![];
        for ((review, entry), (w, points, suspect)) in
            d.decisions.iter().zip(&expected).zip(&projections)
        {
            let (f, path) = &sources[&entry.frame_sha256];
            if let Some(s) = conclude(review, entry, f, path, &group, &a.split)? {
                play.check(f.tick)?;
                ensure!(
                    a.empty_from.is_some() == s.objects.is_empty(),
                    "An empty review cannot accept boxes or omit the primary"
                );
                ensure!(
                    !suspect,
                    "Camera may be inside a solid at tick {}. Hold this frame",
                    review.tick
                );
                if a.cross_check {
                    cross_check(review, &s.objects, points, *w)?;
                }
                samples.push(s);
            }
        }
        let resolved = out.join("decisions.json");
        write(&resolved, &d)?;
        let origin = dataset::SourceRef {
            file: parent
                .canonicalize()?
                .join(a.out.file_name().context("Review directory")?)
                .join("decisions.json"),
            sha256: install::sha(&resolved)?,
        };
        for sample in &mut samples {
            sample.origin = Some(origin.clone());
            check_decision(&resolved, sample)?;
        }
        println!(
            "{} reviewed. {} held.",
            samples.len(),
            expected.len() - samples.len()
        );
        if !samples.is_empty() {
            let b = Batch { classes, samples };
            dataset::groups(&b)?;
            write(&out.join("reviewed.json"), &b)?;
        }
    } else {
        println!("{} frames awaiting review.", expected.len());
        write(
            &out.join("template.json"),
            &ReviewFile {
                unit_definition_sha256,
                location_sha256: location_sha256.clone(),
                match_id: idx.match_id,
                demo_sha256: idx.demo.clone(),
                split: a.split,
                decisions: expected,
            },
        )?;
    }
    write(
        &out.join("evidence.json"),
        &json!({"demo":idx.demo,"match_id":idx.match_id,"source":src,"names":roster.names,"location_sha256":location_sha256,"cross_check":a.cross_check,"visual_classes":registry.as_ref().map(|r|r.class_links()),"frames":traces}),
    )?;
    fs::rename(out, &a.out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use replay::Actor;
    fn actor(id: u32, hero: u32) -> Actor {
        Actor {
            hero_model: Some(replay::appearance::HeroModel {
                first: Some("0000000000000001".into()),
                current: Some("0000000000000001".into()),
            }),
            zipline_lane: None,
            entity: id,
            in_stream: Some(true),
            unit: None,
            trooper_history: None,
            helper_history: None,
            patron_phase: None,
            serial: 3,
            kind: "CCitadelPlayerPawn".into(),
            pos: [0.; 3],
            hero: Some(hero),
            controller: None,
            angles: None,
            team: Some(2),
            hp: Some(10),
            pickup: None,
            skull: None,
            orb: None,
        }
    }
    #[test]
    fn travel_metadata_does_not_decide_visibility() -> Result<()> {
        let old = serde_json::to_value(actor(80, 20))?;
        assert!(old.get("zipline_lane").is_none());
        let mut a: Actor = serde_json::from_value(old)?;
        assert!(a.zipline_lane.is_none());
        for v in [None, Some(0), Some(1), Some(6)] {
            a.zipline_lane = v;
            assert!(a.review_candidate());
            assert_eq!(actor_key(&a).as_deref(), Some("hero_20"));
            assert!(!a.transitioning_hero());
            a.hp = Some(0);
            assert!(!a.review_candidate());
            assert!(a.transitioning_hero());
            a.hp = Some(20);
        }
        Ok(())
    }
    #[test]
    fn zero_health_hero_can_cover_another_actor() {
        let mut a = actor(80, 50);
        assert!(!a.transitioning_hero());
        for v in [None, Some(0), Some(-1)] {
            a.hp = v;
            assert!(a.transitioning_hero());
            assert!(!a.review_candidate());
        }
        a.in_stream = Some(false);
        assert!(!a.transitioning_hero());
        a.in_stream = Some(true);
        a.hero = Some(0);
        assert!(!a.transitioning_hero());
    }
    #[test]
    fn stale_actor_cannot_be_a_positive_even_with_health() {
        let mut a = actor(42, 1);
        assert!(a.review_candidate());
        a.in_stream = Some(false);
        assert!(!a.review_candidate());
    }
    #[test]
    fn reject_unsupported_patron_forms_but_keep_them_for_visibility_review() {
        let mut a = actor(1, 0);
        a.kind = "CNPC_Boss_Tier3".into();
        a.hero = None;
        for phase in [None, Some(1), Some(2), Some(42)] {
            a.patron_phase = phase;
            assert!(!a.known_form());
            assert!(a.review_candidate());
        }
        a.patron_phase = Some(0);
        assert!(a.known_form());
        assert!(actor(2, 1).known_form());
    }
    #[test]
    fn health_exceptions_cannot_promote_dead_heroes_or_mismatched_units() {
        let mut a = actor(77, 2);
        a.hp = Some(0);
        assert!(!a.review_candidate());
        a.hero = None;
        a.kind = "CNPC_ChessPiece".into();
        a.unit = Some(npc::Unit {
            in_stream: true,
            token: Some(3894274471),
            model: Some("341fa539a48f8127".into()),
            definition: Some("citadel_chesspiece_bishop".into()),
            class: Some("summon_bishop_amber".into()),
            reason: None,
        });
        assert!(a.review_candidate());
        a.hp = None;
        assert!(!a.review_candidate());
        a.team = Some(4);
        a.kind = "CNPC_Neutral_Bug".into();
        assert!(!a.review_candidate());
        a.unit.as_mut().unwrap().definition = Some("npc_neutral_bug".into());
        a.unit.as_mut().unwrap().class = Some("neutral_bug".into());
        assert!(a.review_candidate());
        a.hp = Some(0);
        assert!(!a.review_candidate());
        a.hp = None;
        a.unit.as_mut().unwrap().in_stream = false;
        assert!(!a.review_candidate());
    }
    #[test]
    fn changed_and_unknown_models_stay_in_review_but_cannot_supply_a_label() -> Result<()> {
        let d = tempfile::tempdir()?;
        let path = d.path().join("frame.png");
        image::GrayImage::new(640, 360).save(&path)?;
        let mut frame = replay::Frame {
            tick: 1200,
            net: 2500,
            actors: vec![actor(1, 80)],
        };
        let expected = template(&frame, install::sha(&path)?, true);
        let mut r = template(&frame, install::sha(&path)?, true);
        r.disposition = "verified_full_frame".into();
        r.reviewed_sizes = vec![320, 640];
        r.actors[0].disposition = "visible".into();
        r.actors[0].bbox = Some([20, 20, 90, 90]);
        let apply = |f: &replay::Frame| conclude(&r, &expected, f, &path, "match-1", "train");
        assert!(apply(&frame)?.is_some());
        let ordinary = frame.actors[0].hero_model.clone();
        frame.actors[0].hero_model.as_mut().unwrap().current = Some("0000000000000002".into());
        for form in [
            frame.actors[0].hero_model.clone(),
            None,
            Some(Default::default()),
        ] {
            frame.actors[0].hero_model = form;
            assert!(frame.actors[0].review_candidate());
            assert!(!frame.actors[0].known_form());
            assert_eq!(
                template(&frame, String::new(), true).actors[0].class,
                "hero_80"
            );
            assert!(apply(&frame).is_err());
        }
        frame.actors[0].hero_model = ordinary;
        assert!(apply(&frame)?.is_some());
        Ok(())
    }
    #[test]
    fn verify_every_actor_and_ivy_exception() -> Result<()> {
        let d = tempfile::tempdir()?;
        let path = d.path().join("frame.png");
        image::GrayImage::new(640, 360).save(&path)?;
        let frame = replay::Frame {
            tick: 1200,
            net: 2500,
            actors: vec![actor(1, 80), actor(2, 20)],
        };
        let expected = Decision {
            tick: 1200,
            frame_sha256: install::sha(&path)?,
            disposition: "hold".into(),
            hud_view: viewport::HudView::Unconfirmed,
            reviewed_sizes: vec![],
            actors: vec![
                DecisionActor {
                    patron_phase: None,
                    id: 1,
                    class: "hero_80".into(),
                    disposition: "pending".into(),
                    bbox: None,
                },
                DecisionActor {
                    patron_phase: None,
                    id: 2,
                    class: "hero_20".into(),
                    disposition: "pending".into(),
                    bbox: None,
                },
            ],
        };
        let apply = |r: &Decision| conclude(r, &expected, &frame, &path, "match-1", "train");
        assert!(apply(&expected)?.is_none());
        let mut r: Decision = serde_json::from_value(serde_json::to_value(&expected)?)?;
        r.disposition = "verified_full_frame".into();
        r.reviewed_sizes = vec![320, 640];
        r.actors[0].disposition = "visible".into();
        r.actors[0].bbox = Some([0, 5, 50, 100]);
        assert!(apply(&r).is_err());
        let mut ivy = r.actors.pop().unwrap();
        assert!(apply(&r).is_err());
        ivy.disposition = "stone_form".into();
        r.actors.push(ivy);
        let sample = apply(&r)?.unwrap();
        assert_eq!(sample.objects.len(), 1);
        assert_eq!(sample.objects[0].class, "hero_80");
        r.actors[1].class = "hero_21".into();
        assert!(apply(&r).is_err());
        r.actors[1].class = "hero_20".into();
        r.actors[0].bbox = None;
        r.actors[0].disposition = "stone_form".into();
        assert!(apply(&r).is_err());
        r.actors[0].disposition = "not_visible".into();
        assert!(apply(&r).is_err());
        r.actors[1].disposition = "not_visible".into();
        r.disposition = "verified_empty_frame".into();
        assert!(apply(&r)?.unwrap().objects.is_empty());
        r.actors[0].disposition = "visible".into();
        r.actors[0].bbox = Some([0, 5, 50, 100]);
        assert!(apply(&r).is_err());
        Ok(())
    }
}

// A second, independent rejection test. Never derive any box edge or
// permission to label a frame from these rays. Designed for isolated QA.
fn cross_check(
    review: &Decision,
    objects: &[Item],
    points: &[plan::Projected],
    width: u32,
) -> Result<()> {
    for o in objects {
        let p = points
            .iter()
            .find(|p| p.id == u32::from(o.id))
            .with_context(|| format!("No projection for visible actor {}", o.id))?;
        ensure!(
            p.clear > 0
                && p.depth_m.is_finite()
                && p.depth_m > 0.
                && npc::visual(&p.class) == o.class,
            "Check identity or blocked actor {}",
            o.id
        );
        let [l, t, r, b] = o.bbox.map(|n| n as f32);
        // Allow one projected metre of origin uncertainty, capped at 18% of
        // width. Floating and jumping bodies can move relative to their pivot.
        let margin = (0.375 * width as f32 / p.depth_m).min(width as f32 * 0.18);
        let separation = (l - p.x).max(p.x - r).max(t - p.y).max(p.y - b);
        ensure!(
            p.x.is_finite() && p.y.is_finite() && separation <= margin,
            "Box far from actor {} at tick {}",
            o.id,
            review.tick
        );
    }
    for p in points {
        ensure!(
            !p.transitioning || p.clear == 0,
            "Check possible respawn at tick {} for actor {}. Hold this frame",
            review.tick,
            p.id
        );
        ensure!(
            !p.tip_only,
            "Check the upper edge of actor {} at tick {}. Hold this frame",
            p.id,
            review.tick
        );
        ensure!(
            !p.hand_only,
            "Check the hands of Base Guardian {} at tick {}. Hold this frame",
            p.id,
            review.tick
        );
        ensure!(
            !p.shrine_only,
            "Check the outer edge of Shrine {} at tick {}. Hold this frame",
            p.id,
            review.tick
        );
        // A Guardian partly behind a pillar showed its staff and body at
        // 15/35. Requiring a majority also missed 16/35 and 17/35.
        // Require a decision here, never infer an outline from these rays.
        if !p.primary && p.clear < 15 {
            continue;
        }
        let stone = review
            .actors
            .iter()
            .any(|a| a.id == p.id && a.class == "hero_20" && a.disposition == "stone_form");
        ensure!(
            stone || objects.iter().any(|o| u32::from(o.id) == p.id),
            "Check unlabelled actor {} at tick {} or hold this frame",
            p.id,
            review.tick
        );
    }
    Ok(())
}

#[test]
fn cross_check_catches_a_wrong_but_well_formed_box_and_missing_actor() -> Result<()> {
    let mut review = Decision {
        frame_sha256: String::new(),
        tick: 900,
        disposition: "verified_full_frame".into(),
        hud_view: viewport::HudView::Unconfirmed,
        reviewed_sizes: vec![640],
        actors: vec![],
    };
    let mut item = Item {
        id: 1,
        class: "hero_20".into(),
        bbox: [550, 300, 630, 500],
        pixels: 0,
        team: Some(2),
        relation: None,
    };
    let mut points = [plan::Projected {
        hero_model: None,
        zipline_lane: None,
        id: 1,
        class: "hero_20".into(),
        x: 595.,
        y: 390.,
        depth_m: 4.,
        clear: 35,
        on_screen: 35,
        surface_mask: 0,
        watch: true,
        edge_check: false,
        tip_only: false,
        hand_only: false,
        shrine_only: false,
        primary: true,
        transitioning: false,
    }];
    cross_check(&review, std::slice::from_ref(&item), &points, 1280)?;
    item.bbox = [20, 300, 100, 500];
    assert!(cross_check(&review, &[item], &points, 1280).is_err());
    assert!(cross_check(&review, &[], &points, 1280).is_err());
    points[0].primary = false;
    for clear in 15..=35 {
        points[0].clear = clear;
        assert!(cross_check(&review, &[], &points, 1280).is_err());
    }
    points[0].clear = 14;
    cross_check(&review, &[], &points, 1280)?;
    points[0].clear = 1;
    cross_check(&review, &[], &points, 1280)?;
    points[0].transitioning = true;
    assert!(cross_check(&review, &[], &points, 1280).is_err());
    points[0].clear = 0;
    cross_check(&review, &[], &points, 1280)?;
    points[0].transitioning = false;
    points[0].tip_only = true;
    assert!(cross_check(&review, &[], &points, 1280).is_err());
    points[0].tip_only = false;
    points[0].hand_only = true;
    assert!(cross_check(&review, &[], &points, 1280).is_err());
    points[0].hand_only = false;
    points[0].shrine_only = true;
    assert!(cross_check(&review, &[], &points, 1280).is_err());
    points[0].shrine_only = false;
    points[0].clear = 1;
    points[0].primary = true;
    review.actors.push(DecisionActor {
        patron_phase: None,
        id: 1,
        class: "hero_20".into(),
        bbox: None,
        disposition: "stone_form".into(),
    });
    cross_check(&review, &[], &points, 1280)?;
    Ok(())
}
