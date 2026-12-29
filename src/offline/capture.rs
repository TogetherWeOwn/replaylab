//! Publish a review frame only after validating the worker's result and input identities.
use super::practice_plan::CameraSet;
use super::{
    Request, Shot,
    diagnostics::Listener,
    document, files,
    frames::Sequence,
    history::{Playback, Trial},
    plan::{confirm_pose, vector},
    player::{WARMUP, World},
    run_isolated,
    view::Held,
    with_client,
};
use super::{
    actors::{Selection, rear},
    display::{Display, ReplayTiming},
    frames::Samples,
    probes::Probes,
};
use crate::install::sha;
use crate::{
    client_depth,
    client_receipt::{Actor, Proof},
};
use anyhow::{Context, Result, ensure};
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

pub(super) fn digest(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
pub(crate) fn check_orb_history(
    folder: &Path,
    row: &Value,
    proof: &Proof,
    start: u32,
) -> Result<()> {
    let number = super::plan::natural;
    let frame = &row["frame"];
    let end = number(&frame["tick"])?;
    let engine = number(&frame["engine_tick"])?;
    let first = number(&frame["orb_first_seen_engine_tick"])?;
    let arrival = folder.join("arrival.png");
    ensure!(
        row["source"]["unit"]["seek_tick"] == start
            && end.checked_sub(start) == Some(crate::sequence::SEEK_LEAD)
            && engine >= end
            && (engine - crate::sequence::SEEK_LEAD..=engine).contains(&first)
            && arrival.symlink_metadata()?.is_file()
            && row["arrival_sha256"] == sha(&arrival)?
            && image::image_dimensions(&arrival)?
                == (number(&row["width"])?, number(&row["height"])?),
        "Inconsistent orb playback or arrival image"
    );
    let checks = number(&row["endpoint_checks"])?;
    let measured = checks
        .checked_sub(2 * (crate::sequence::SEEK_LEAD - WARMUP))
        .context("Missing orb history checks")?;
    client_depth::check_timeline(proof.schema, &proof.passes, measured as usize)
}
pub(super) fn save(p: &Path, v: &impl serde::Serialize) -> Result<()> {
    serde_json::to_writer_pretty(File::create_new(p)?, v)?;
    Ok(())
}
pub(super) fn save_png(file: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<()> {
    ensure!(
        rgba.len() == width as usize * height as usize * 4
            && !rgba.is_empty()
            && (0..3).all(|c| rgba[c..].iter().step_by(4).any(|&v| v != rgba[c])),
        "Blank or incomplete frame"
    );
    PngEncoder::new(File::create_new(file)?).write_image(
        rgba,
        width,
        height,
        ExtendedColorType::Rgba8,
    )?;
    Ok(())
}
pub(super) fn check_entries(dir: &Path, expected: impl IntoIterator<Item = String>) -> Result<()> {
    let mut left: BTreeSet<_> = expected.into_iter().collect();
    for entry in dir.read_dir()? {
        let entry = entry?;
        ensure!(
            !entry.file_type()?.is_symlink()
                && left.remove(
                    entry
                        .file_name()
                        .to_str()
                        .context("Unsupported result filename")?
                ),
            "Unexpected worker output"
        );
    }
    ensure!(left.is_empty(), "Missing worker output");
    Ok(())
}
#[derive(clap::Args, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CaptureJob {
    #[command(flatten)]
    pub request: Request,
    #[arg(long)]
    pub output: PathBuf,
    #[arg(long, default_value_t = 1280)]
    pub width: u32,
    #[arg(long)]
    pub measure: bool,
    /// Record every simulation and presentation step in playback.json for one original view.
    #[arg(long)]
    #[serde(default)]
    pub record_playback: bool,
    /// Compare effect clock behavior on a single measured original view.
    #[arg(long, value_enum, default_value_t = Trial::Control)]
    #[serde(default)]
    pub effect_trial: Trial,
    #[arg(long)]
    pub no_spectator_glow: bool,
    #[arg(long)]
    pub render_set: Option<PathBuf>,
    #[arg(skip)]
    #[serde(default)]
    pub(crate) local: Option<CameraSet>,
}
fn target(dir: &Path, shots: &[Shot], index: usize) -> Result<PathBuf> {
    Ok(if shots.len() == 1 {
        dir.to_owned()
    } else {
        if shots[index].match_id.is_none() {
            dir.join(format!("view-{index:03}"))
        } else {
            dir.join(
                shots[index]
                    .view
                    .context("Missing camera number")?
                    .to_string(),
            )
        }
    })
}
impl CaptureJob {
    fn validate(&self) -> Result<()> {
        let req = &self.request;
        ensure!(
            self.effect_trial == Trial::Control
                || self.record_playback
                    && self.measure
                    && self.no_spectator_glow
                    && self.render_set.is_none()
                    && self.width == 1280,
            "Clock trials require a traced full scene at 720p"
        );
        ensure!(
            !self.record_playback
                || (self.local.is_none() && req.also.is_empty() && req.rewrite.is_none()),
            "Playback history requires a single original replay view"
        );
        ensure!(
            !req.device
                && req.demo.is_file()
                && req
                    .demo
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("dem")),
            "Expected a .dem recording"
        );
        ensure!(
            matches!(self.width, 640 | 1280)
                && (!self.no_spectator_glow || self.measure && req.rewrite.is_none()),
            "Invalid dimensions or capture settings"
        );
        ensure!(
            req.also.is_empty()
                || (req.also.len() <= 5
                    && self.width == 1280
                    && self.measure
                    && self.no_spectator_glow),
            "Shared views require measured original 1280px images"
        );
        ensure!(
            self.render_set.is_none() || self.measure,
            "Selection requires measurement"
        );
        Ok(())
    }
    fn selection(&self) -> Result<Option<Selection>> {
        let Some(file) = &self.render_set else {
            return Ok(None);
        };
        let sel: Selection = serde_json::from_value(document(file)?)?;
        sel.check()?;
        let catalog = crate::npc::Catalog::current(&crate::home()?)?;
        ensure!(
            sel.units == catalog.render_units(&sel.classes),
            "Render keys and selected unit teams disagree"
        );
        Ok(Some(sel))
    }
    pub fn execute(&self) -> Result<()> {
        match self.run() {
            Ok(()) => println!(
                "{}",
                json!({"status":"review_only","output":self.output,"views":self.local.as_ref().map_or_else(||1+self.request.also.len(), |c|c.views.len())})
            ),
            Err(e) => {
                if let Some(reason) = e.downcast_ref::<Held>() {
                    println!("{}", json!({"status":"held","reason":reason.0}));
                    std::process::exit(3)
                }
                return Err(e);
            }
        }
        Ok(())
    }
    fn output_parent<'a>(&self, out: &'a Path) -> Result<&'a Path> {
        let req = &self.request;
        if self.local.is_some() {
            super::practice::destination(out, &[&req.game, &req.plan])
        } else {
            super::practice::destination(out, &[&req.game])
        }
    }
    pub fn run(&self) -> Result<()> {
        self.validate()?;
        super::boundary::closed()?;
        let req = self.request.resolved()?;
        let local = self
            .local
            .as_ref()
            .map(|plan| plan.load(&req, self.measure))
            .transpose()?;
        let shots = match &local {
            Some((_, shots)) => shots.clone(),
            None => req.shots(
                &req.game,
                req.rewrite.as_deref().map(document).transpose()?.as_ref(),
            )?,
        };
        let out = std::path::absolute(&self.output)?;
        let parent = self.output_parent(&out)?;
        fs::create_dir_all(parent)?;
        let scratch = tempfile::Builder::new()
            .prefix("replay-")
            .tempdir_in(parent)?;
        let root = scratch.path().join("result");
        fs::create_dir(&root)?;
        let job = Self {
            request: req,
            render_set: self
                .render_set
                .as_ref()
                .map(std::path::absolute)
                .transpose()?,
            output: out.clone(),
            ..self.clone()
        };
        let mut selection = job.selection()?;
        if let Some(selected) = &mut selection {
            selected.resolve(&job.request.demo, &shots)?;
        }
        let finished = run_isolated(
            scratch.path(),
            "render-frame-worker",
            &job,
            match self.effect_trial {
                Trial::DemoTimerFull => 865,
                Trial::Whole
                | Trial::HoldSingles
                | Trial::HoldReverse
                | Trial::HoldFull
                | Trial::HoldGameFull
                | Trial::HoldFlowFull
                | Trial::HoldMatchFull
                | Trial::HoldLocalFull
                | Trial::HoldIntervalFull
                | Trial::HoldInspectFull => 810,
                Trial::Longer => 360,
                _ => 210 + (if local.is_some() { 180 } else { 60 }) * (shots.len() - 1) as u32,
            },
        );
        super::boundary::closed()?;
        if let Err(failure) = finished {
            if self.record_playback
                && self.effect_trial.held_clock()
                && std::env::var_os("REPLAYLAB_DIAGNOSTICS").is_some()
                && failure.downcast_ref::<Held>().is_some()
                && root.join("incomplete.json").try_exists()?
            {
                let review = tempfile::Builder::new()
                    .prefix("stopped-")
                    .tempdir_in(parent)?;
                for part in ["incomplete.json", "unstable.json", "depth", "held.rgba"] {
                    if root.join(part).try_exists()? {
                        fs::rename(root.join(part), review.path().join(part))?;
                    }
                }
                save(
                    &review.path().join("unusable.json"),
                    &json!({
                        "outcome":"held","reason":format!("{failure:#}"),"trial":self.effect_trial,
                        "job":out.file_name().and_then(|n|n.to_str()),"labels_produced":false,
                        "state_sha256":sha(&review.path().join("incomplete.json"))?
                    }),
                )?;
                eprintln!("Stopped playback {}", review.keep().display());
            }
            return Err(failure);
        }
        let installed = files::Installed::verify(&job.request.game, false)?;
        ensure!(
            sha(&job.request.demo)? == shots[0].recording,
            "Recording changed during rendering"
        );
        if let Some((source, _)) = &local {
            let (after, again) = job
                .local
                .as_ref()
                .unwrap()
                .load(&job.request, job.measure)?;
            ensure!(
                again == shots && source.receipt_hash == after.receipt_hash,
                "Practice data changed while drawing"
            );
        } else {
            ensure!(
                shots
                    == job.request.shots(
                        &job.request.game,
                        job.request
                            .rewrite
                            .as_deref()
                            .map(document)
                            .transpose()?
                            .as_ref()
                    )?,
                "Recording or plan changed during rendering"
            );
        }
        if shots.len() > 1 {
            check_entries(
                &root,
                shots.iter().enumerate().map(|(i, s)| {
                    s.view
                        .map_or_else(|| format!("view-{i:03}"), |n| n.to_string())
                }),
            )?;
        }
        let mut repeats: BTreeMap<[u64; 6], Value> = BTreeMap::new();
        for (i, shot) in shots.iter().enumerate() {
            let folder = target(&root, &shots, i)?;
            if local.is_none() && shot != &shots[0] && folder.join("retry.json").try_exists()? {
                check_entries(&folder, ["retry.json".into()])?;
                ensure!(
                    document(&folder.join("retry.json"))? == json!({"view":shot.view}),
                    "Mismatched retry camera"
                );
            } else {
                if let Err(failure) = self.verify(&folder, shot, &installed, selection.as_ref()) {
                    if self.record_playback
                        && self.effect_trial.opening_frames() != 0
                        && std::env::var_os("REPLAYLAB_DIAGNOSTICS").is_some()
                    {
                        let rejected = tempfile::Builder::new()
                            .prefix("rejected-")
                            .tempdir_in(parent)?;
                        for part in [
                            "frame.json",
                            "playback.json",
                            "visibility.json",
                            "depth",
                            "frame.png",
                        ] {
                            let path = folder.join(part);
                            if path.try_exists()? {
                                fs::rename(path, rejected.path().join(format!("check-{part}")))?;
                            }
                        }
                        save(
                            &rejected.path().join("rejected.json"),
                            &json!({
                                "outcome":"rejected","reason":format!("{failure:#}"),"trial":self.effect_trial,
                                "job":out.file_name().and_then(|n|n.to_str()),"labels_produced":false
                            }),
                        )?;
                        let saved = rejected.keep();
                        eprintln!("Rejected diagnostics {}", saved.display());
                    }
                    return Err(failure);
                }
                if let Some((source, _)) = &local {
                    let row = document(&folder.join("frame.json"))?;
                    ensure!(
                        row["index"]["practice"] == source.summary(shot, &row["frame"])?
                            && row["index"]["last_tick"] == source.last,
                        "Mismatched practice capture"
                    );
                    if shots.len() > 1 {
                        let digest = row["visibility_sha256"].clone();
                        ensure!(
                            repeats
                                .insert(shot.pose.map(f64::to_bits), digest.clone())
                                .is_none_or(|old| old == digest),
                            "Repeated camera produced different visibility evidence"
                        );
                    }
                }
            }
        }
        job.output_parent(&out)?;
        fs::rename(root, out)?;
        Ok(())
    }
    fn verify(
        &self,
        folder: &Path,
        shot: &Shot,
        installed: &files::Installed,
        selection: Option<&Selection>,
    ) -> Result<()> {
        let row = document(&folder.join("frame.json"))?;
        let frame = &row["frame"];
        let image = folder.join("frame.png");
        ensure!(
            row.get("effect_trial").cloned()
                == (self.effect_trial != Trial::Control).then(|| json!(self.effect_trial)),
            "Wrong experimental condition"
        );
        let width = self.width;
        let height = width * 9 / 16;
        ensure!(
            row["schema"] == 1
                && row["labels_produced"] == false
                && row["pipeline"] == "Citadel"
                && row["use"] == "review_only"
                && row["width"] == width
                && row["height"] == height
                && row["source"] == json!(shot)
                && row["client_profile"] == digest(files::PROFILES)
                && row["render_profile"] == digest(files::CORE)
                && row["png_sha256"] == sha(&image)?,
            "Inconsistent camera receipt"
        );
        ensure!(
            installed.build == shot.build
                && installed.version == shot.version
                && row["loaded_modules"] == json!(installed.hashes),
            "Installed modules differ from receipt"
        );
        let png = image::open(&image)?.into_rgba8();
        ensure!(
            png.dimensions() == (width, height) && row["rgba_sha256"] == digest(&png),
            "Image does not match the recorded pixels"
        );
        let entities = frame["entities"].as_u64().context("Missing entity count")?;
        ensure!(
            (2..=16384).contains(&entities)
                && frame["identity_sha256"]
                    .as_str()
                    .is_some_and(crate::client_receipt::valid_hash)
                && crate::client_receipt::recorded_world(
                    &row["index"]["groups"],
                    shot.match_id,
                    shot.build
                ),
            "Invalid recorded entities or world groups"
        );
        confirm_pose(&vector(&frame["camera"])?, &shot.pose)?;
        ensure!(
            frame["session_camera"] == frame["camera"]
                && frame["observer_mode"] == 4
                && frame["tick"] == shot.tick
                && frame["engine_tick"] == shot.engine_tick
                && frame["clocks"].as_array().is_some_and(|a| a.len() == 4
                    && a.iter()
                        .all(|v| v.as_f64() == Some(shot.engine_tick.into()))),
            "Camera or recorded clock mismatch"
        );
        let subjects = frame["subjects"]
            .as_array()
            .filter(|v| v.len() == 2)
            .context("Missing recorded subjects")?;
        for (actor, requested) in subjects.iter().zip([&shot.hero, &shot.unit]) {
            ensure!(
                actor["entity"] == requested.entity
                    && actor["serial"] == requested.serial
                    && actor["packet_origin"] == json!(requested.origin)
                    && actor["type"].as_str().is_some_and(|k| !k.is_empty()),
                "Subject mismatch"
            );
            vector::<3>(&actor["scene_origin"])?;
        }
        let mut files = vec!["frame.json".to_owned(), "frame.png".to_owned()];
        if self.record_playback {
            Playback::check_file(folder, shot, &row, self.measure)?;
            files.push("playback.json".into());
        }
        if self.measure {
            let path = folder.join("visibility.json");
            ensure!(
                row["visibility_sha256"] == sha(&path)?,
                "Changed depth evidence"
            );
            let raw = document(&path)?;
            let proof: Proof = serde_json::from_value(raw.clone())?;
            proof.check_color_patches(width, height)?;
            if let Some(start) = shot.unit.event.as_ref().and_then(|e| e.seek_tick) {
                check_orb_history(folder, &row, &proof, start)?;
                files.push("arrival.png".into());
            } else if self.effect_trial.long() {
                let path = folder.join("arrival.png");
                ensure!(
                    path.symlink_metadata()?.is_file()
                        && sha(&path)? == row["arrival_sha256"]
                        && image::image_dimensions(&path)? == (width, height),
                    "Invalid trial arrival frame"
                );
                let checks: u32 = serde_json::from_value(row["endpoint_checks"].clone())?;
                let measured = checks
                    .checked_sub(
                        2 * (self.effect_trial.arrival(crate::sequence::SEEK_LEAD) - WARMUP),
                    )
                    .context("Incomplete trial")?;
                client_depth::check_timeline(proof.schema, &proof.passes, measured as usize)?;
                files.push("arrival.png".into());
            } else {
                client_depth::check_timeline(
                    proof.schema,
                    &proof.passes,
                    serde_json::from_value(row["endpoint_checks"].clone())?,
                )?;
            }
            let public =
                self.local.is_none() && installed.extended && self.request.rewrite.is_none();
            if self.local.is_some() && self.no_spectator_glow {
                ensure!(proof.schema == 9, "Missing practice display settings");
            }
            if public {
                ensure!(
                    proof.schema == if self.no_spectator_glow { 8 } else { 7 },
                    "Missing requested display settings"
                );
            }
            ensure!(
                (12..=1024).contains(&proof.actors.len())
                    && proof.actors.len() as u64 <= entities
                    && proof
                        .actors
                        .windows(2)
                        .all(|pair| pair[0].entity < pair[1].entity)
                    && proof
                        .actors
                        .iter()
                        .all(|actor| (1..16384).contains(&actor.entity) && actor.serial < 131072)
                    && proof.actors.iter().filter(|a| a.hero.is_some()).count() == 12
                    && proof.actors.iter().all(|a| a.drawable
                        || a.model.is_none()
                        || (public && rear(a, &shot.pose))),
                "Invalid actor inventory"
            );
            for (shown, requested) in subjects.iter().zip([&shot.hero, &shot.unit]) {
                let orb = requested.event.as_ref().is_some_and(|event| {
                    matches!(event.identity.as_str(), "orb_window" | "orb_closed")
                });
                if orb {
                    ensure!(
                        !proof.actors.iter().any(|a| a.entity == requested.entity)
                            && matches!(
                                shown["event_class"].as_str(),
                                Some("CItemXP@@" | "C_ItemXP@@")
                            ),
                        "Orb identity overlaps a measured actor"
                    );
                    continue;
                }
                let actor = proof
                    .actors
                    .iter()
                    .find(|a| a.entity == requested.entity)
                    .context("Missing measured subject")?;
                ensure!(
                    actor.serial == requested.serial
                        && actor.origin.map(f64::from) == vector::<3>(&shown["scene_origin"])?
                        && actor.hero.is_some() == (shown["type"] == "player")
                        && if requested.event.is_some() {
                            actor.kind == "CNecro_HauntingSkullEntity"
                        } else {
                            actor.drawable
                        },
                    "Measured subject identity or position changed"
                );
            }
            let actors: Vec<_> = proof.actors.iter().filter(|a| a.drawable).collect();
            let ids: Vec<_> = actors.iter().map(|a| a.entity).collect();
            let expected = selection.map(|s| {
                let filter = s.filter();
                actors
                    .iter()
                    .filter(|a| !filter.actor(a, s.hits(shot.tick)))
                    .map(|a| a.entity)
                    .collect::<Vec<_>>()
            });
            ensure!(
                proof.selection.as_ref().map(|r| &r.classes) == selection.map(|s| &s.classes)
                    && proof.selection.as_ref().map(|r| &r.excluded) == expected.as_ref(),
                "Changed actor selection"
            );
            if let (Some(proof), Some(selected)) = (&proof.selection, selection) {
                ensure!(
                    &proof.states == selected.hits(shot.tick),
                    "Recorded state selection changed"
                );
                proof.check_items(&selected.filter(), &ids)?;
            }
            let mut owners =
                client_depth::restore(&folder.join("depth"), &proof.passes, &ids, width, height)?;
            crate::client_glass::restore(folder, &proof, &png, &mut owners)?;
            if let Some(excluded) = expected {
                ensure!(
                    owners
                        .as_raw()
                        .iter()
                        .all(|id| excluded.binary_search(id).is_err()),
                    "Unselected actor appears in the visibility output"
                );
            }
            files.extend(["depth".into(), "visibility.json".into()]);
            if let Some(clips) = raw["glass"].as_array() {
                for item in clips {
                    files.push(format!(
                        "glass-{}.rgba",
                        item["entity"]
                            .as_u64()
                            .context("No actor for glass sample")?
                    ));
                }
            }
        } else {
            ensure!(
                row["endpoint_checks"] == 4 + 2 * (shot.lead() + 1)
                    && row.get("visibility_sha256").is_none(),
                "Incorrect offline checks"
            );
        }
        check_entries(folder, files)
    }
    fn worker(&self) -> Result<()> {
        self.validate()?;
        let root = Path::new("result");
        check_entries(root, [])?;
        let req = &self.request;
        let local = self
            .local
            .as_ref()
            .map(|plan| plan.load(req, self.measure))
            .transpose()?;
        let (shots, path, recording) = if let Some((source, views)) = &local {
            let path = std::env::current_dir()?.join("playback.dem");
            std::io::copy(&mut File::open(&req.demo)?, &mut File::create_new(&path)?)?;
            let recording = source.recording(&path, &views[0])?;
            (views.clone(), path, recording)
        } else {
            req.scene()?
        };
        let first = &shots[0];
        ensure!(
            self.effect_trial == Trial::Control
                || (first.unit.event.is_none()
                    && first.build == 27678042
                    && first.version == 6965
                    && first.tick > self.effect_trial.lead(first) + 1
                    && shots.len() == 1),
            "Unsupported clock trial"
        );
        let width = self.width;
        let height = width * 9 / 16;
        let mut selection = self.selection()?;
        if let Some(selected) = &mut selection {
            selected.resolve(&path, &shots)?;
        }
        let mode = if self.effect_trial.game_modes() {
            super::Launch::GameModes
        } else {
            super::Launch::Replay
        };
        let pending = with_client(&req.game, width, mode, |rt, endpoints| {
            ensure!(
                first.build == rt.host.files.build && first.version == rt.host.files.version,
                "Recording targets another game build"
            );
            let log = Listener::start(rt)?;
            let public = local.is_none() && rt.host.files.extended && req.rewrite.is_none();
            ensure!(
                !self.no_spectator_glow || public || (local.is_some() && rt.host.files.extended),
                "Unsupported original recording"
            );
            let mut timing = if first.lead() > WARMUP || self.effect_trial.rate() {
                ensure!(
                    public && shots.len() == 1,
                    "Orb timing requires one original view"
                );
                Some(ReplayTiming::from_game(rt)?)
            } else {
                None
            };
            let mut rows = World::playback(
                rt,
                &path,
                &recording,
                first,
                super::player::Entry {
                    lead: self.effect_trial.lead(first),
                    trace: self.record_playback,
                    trial: self.effect_trial,
                },
                |world| {
                    Display::with(rt, self.no_spectator_glow, |display| {
                        let mut meta = world.player.metadata.clone();
                        meta["groups"] = json!(world.groups);
                        meta["signon_packets"] = json!(recording.signon);
                        meta["last_tick"] = json!(recording.last_tick);
                        let mut rows = Vec::new();
                        let mut held = None;
                        let mut draw_checks = 0;
                        if self.effect_trial.draw_history() {
                            let sequence = Sequence {
                                world,
                                shot: first,
                                messages: &log,
                                held: None,
                                follow: None,
                                advance_free: false,
                            };
                            let start = endpoints.checks;
                            let (times, info) = sequence.approach(endpoints, self.effect_trial)?;
                            ensure!(
                                times.len() == 2 * first.tick as usize + 1
                                    && meta["jump"]["opening"] == json!([]),
                                "Incomplete pre-roll"
                            );
                            meta["jump"]["opening"] = json!(times);
                            meta["approach"] = info;
                            draw_checks += endpoints.checks - start;
                        }
                        let mut inventory: Option<Vec<Actor>> = None;
                        endpoints.check()?;
                        if let Some((source, _)) = &local {
                            source.verify_players(&world.player)?;
                        }
                        for (i, shot) in shots.iter().enumerate() {
                            let folder = target(root, &shots, i)?;
                            if folder != root {
                                fs::create_dir(&folder)?;
                            }
                            if public
                                && inventory.as_ref().is_some_and(|cast| {
                                    cast.iter().any(|a| {
                                        !a.drawable && a.model.is_some() && !rear(a, &shot.pose)
                                    })
                                })
                            {
                                save(&folder.join("retry.json"), &json!({"view":shot.view}))?;
                                continue;
                            }
                            let sequence = Sequence {
                                world,
                                shot,
                                messages: &log,
                                held: held.as_ref(),
                                follow: None,
                                advance_free: false,
                            };
                            let start = endpoints.checks;
                            let mut probes = self
                                .measure
                                .then(|| {
                                    Probes::new(
                                        &world.player,
                                        &folder,
                                        display,
                                        selection.as_ref(),
                                        public.then_some(&shot.pose),
                                        local.is_some(),
                                        self.effect_trial,
                                    )
                                })
                                .transpose()?;
                            let mut history = self.record_playback.then(Playback::default);
                            let result = sequence.capture(
                                endpoints,
                                probes.as_mut().map(|p| p as &mut dyn Samples),
                                history.as_mut(),
                                self.effect_trial,
                            );
                            if let Err(failure) = &result
                                && self.effect_trial.held_clock()
                                && self.record_playback
                                && std::env::var_os("REPLAYLAB_DIAGNOSTICS").is_some()
                                && failure.downcast_ref::<Held>().is_some()
                            {
                                let launch = std::env::current_dir()?;
                                if let (Some(trace), Some(pixels)) = (
                                    history.as_ref(),
                                    probes.as_ref().and_then(Probes::source_pixels),
                                ) {
                                    trace.save_held_image(&folder, pixels)?;
                                }
                                save(
                                    &folder.join("incomplete.json"),
                                    &json!({
                                        "status":"held","trial":self.effect_trial,"source":shot,
                                        "launch":launch.file_name().and_then(|n|n.to_str()),
                                        "worker":std::process::id(),"playback":history,
                                        "program_sha256":sha(&std::env::current_exe()?)?,
                                        "client_calls":world.monitor.value()?, "labels_produced":false
                                    }),
                                )?;
                            }
                            let result = result?;
                            log.check()?;
                            held = Some(result.held);
                            draw_checks += endpoints.checks - start;
                            if let Some((source, _)) = &local {
                                meta["practice"] = source.summary(shot, &result.frame)?;
                            }
                            let image = folder.join("frame.png");
                            save_png(&image, width, height, &result.pixels)?;
                            let mut row = json!({"schema":1,"use":"review_only","source":shot,"frame":result.frame,"index":meta,"endpoint_checks":endpoints.checks-start+4,
                      "rgba_sha256":digest(&result.pixels),"png_sha256":sha(&image)?,"labels_produced":false,"width":width,"height":height,
                      "pipeline":"Citadel","client_profile":digest(files::PROFILES),"render_profile":digest(files::CORE)});
                            if self.record_playback {
                                row["client_calls"] = world.monitor.value()?;
                            }
                            if self.effect_trial != Trial::Control {
                                row["effect_trial"] = json!(self.effect_trial);
                            }
                            if let Some(arrival) = result.arrival {
                                let path = folder.join("arrival.png");
                                save_png(&path, width, height, &arrival)?;
                                row["arrival_sha256"] = json!(sha(&path)?);
                                if shot.unit.event.is_some() {
                                    row["orb_files_readable"] = json!(rt.host.orb_files()?);
                                }
                            }
                            if let Some(probes) = probes {
                                row["visibility_sha256"] = json!(probes.write(width as usize)?);
                                ensure!(
                                    inventory.as_ref().is_none_or(|a| *a == probes.inventory),
                                    "Actors changed between cameras"
                                );
                                inventory = Some(probes.inventory);
                            }
                            rows.push((folder, row, history));
                        }
                        endpoints.check()?;
                        ensure!(
                            endpoints.checks == draw_checks + 3,
                            "Missing shared playback checks"
                        );
                        Ok(rows)
                    })
                },
            )?;
            if let Some(timing) = &mut timing {
                timing.restore()?;
            }
            let modules = rt.host.verify_loaded()?;
            let errors = log.snapshot()?;
            for (_, row, _) in &mut rows {
                row["loaded_modules"] = json!(modules);
                row["warnings"] = json!(errors.warnings);
                row["missing_resources"] = json!(errors.missing);
            }
            Ok(rows)
        })?;
        ensure!(
            files::steam_build(&req.game)? == first.build
                && sha(&path)? == first.recording
                && sha(&req.demo)? == first.recording,
            "Recording or client changed during capture"
        );
        for (folder, row, history) in pending {
            save(&folder.join("frame.json"), &row)?;
            if let Some(history) = history {
                history.save(&folder)?;
            }
        }
        Ok(())
    }
}
pub(crate) fn render_worker() -> Result<()> {
    let job: CaptureJob = serde_json::from_value(document(Path::new("job.json"))?)?;
    job.worker()
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn request() -> CaptureJob {
        CaptureJob {
            request: Request {
                game: "game".into(),
                plan: "plan".into(),
                demo: "match.dem".into(),
                view: 36,
                also: vec![],
                rewrite: None,
                device: false,
            },
            output: "new".into(),
            width: 1280,
            measure: true,
            record_playback: false,
            effect_trial: Trial::Control,
            no_spectator_glow: true,
            render_set: None,
            local: None,
        }
    }

    #[test]
    fn refuse_game_output_before_creating_a_parent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut job = request();
        job.request.game = dir.path().join("game");
        fs::create_dir(&job.request.game)?;
        assert!(job.output_parent(&dir.path().join("safe/result")).is_ok());
        assert!(
            job.output_parent(&job.request.game.join("nested/result"))
                .is_err()
        );
        assert!(!job.request.game.join("nested").exists());
        Ok(())
    }

    include!("capture_checks.rs");

    #[test]
    fn selected_actors_require_measured_captures() -> Result<()> {
        let mut job = request();
        let scratch = tempfile::tempdir()?;
        job.request.demo = scratch.path().join("match.dem");
        File::create_new(&job.request.demo)?;
        job.measure = false;
        job.no_spectator_glow = false;
        assert!(job.validate().is_ok());
        job.render_set = Some("troopers.json".into());
        assert!(job.validate().is_err());
        job.measure = true;
        assert!(job.validate().is_ok());
        job.request.also = vec![40];
        assert!(job.validate().is_err());
        job.no_spectator_glow = true;
        assert!(job.validate().is_ok());
        job.request.also = vec![40, 41, 42, 43, 44, 45];
        assert!(job.validate().is_err());
        Ok(())
    }

    #[test]
    fn ambiguous_output_is_never_published() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let path = scratch.path();
        let expected = || ["frame.json".to_string(), "frame.png".to_string()];
        File::create_new(path.join("frame.png"))?;
        assert!(check_entries(path, expected()).is_err());
        File::create_new(path.join("frame.json"))?;
        check_entries(path, expected())?;
        File::create_new(path.join("unverified.png"))?;
        assert!(check_entries(path, expected()).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires the local two-trooper GPU capture, its original plan and the installed client"]
    fn original_trooper_camera_rejects_replaced_keys_or_pixels() -> Result<()> {
        let folder = PathBuf::from(std::env::var("REPLAYLAB_SELECTED_CAPTURE")?);
        let mut job = request();
        let (citadel, _) = crate::install::identity()?;
        job.request.game = citadel.parent().unwrap().into();
        job.request.plan = std::env::var("REPLAYLAB_SELECTED_PLAN")?.into();
        let home = crate::home()?;
        job.request.demo = home.join("library/160831735/160831735.dem");
        let installed = files::Installed::verify(&job.request.game, false)?;
        let shot = job.request.shots(&job.request.game, None)?.remove(0);
        let classes = vec![
            "trooper_medic_sapphire".to_owned(),
            "trooper_ranged_sapphire".to_owned(),
        ];
        let scratch = tempfile::tempdir()?;
        let key = scratch.path().join("render-set.json");
        job.render_set = Some(key.clone());
        save(&key, &json!({"classes": classes, "units":{}}))?;
        assert!(job.selection().is_err());
        let units = crate::npc::Catalog::current(&home)?.render_units(&classes);
        let mut selection = Selection {
            classes,
            units,
            states: Default::default(),
        };
        job.verify(&folder, &shot, &installed, Some(&selection))?;
        selection.classes.push("hero_6".into());
        assert!(
            job.verify(&folder, &shot, &installed, Some(&selection))
                .is_err()
        );
        selection.classes.pop();
        let copy = scratch.path().join("changed");
        fs::create_dir(&copy)?;
        fs::copy(folder.join("frame.json"), copy.join("frame.json"))?;
        fs::write(copy.join("frame.png"), b"changed")?;
        let err = job
            .verify(&copy, &shot, &installed, Some(&selection))
            .unwrap_err();
        assert_eq!(err.to_string(), "Inconsistent camera receipt");
        Ok(())
    }
}
