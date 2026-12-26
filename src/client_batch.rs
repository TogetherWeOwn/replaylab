use super::{Inputs, Planned, Product, Selection, number, persist, review};
use crate::{
    client_pairs::{self, BatchReview},
    install::{self, sha},
    read, replay,
};
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Args)]
pub(crate) struct ClientBatch {
    #[command(flatten)]
    input: Inputs,
    #[command(flatten)]
    options: Options,
}

#[derive(Args, Serialize, Deserialize, Debug, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct Options {
    /// Maximum camera attempts per match. Defaults to three.
    #[arg(long, conflicts_with_all=["resume","views"],value_parser=clap::value_parser!(u8).range(1..=32))]
    limit: Option<u8>,
    /// Study view numbers from a single --plan, starting at zero. Overrides the queue.
    #[arg(
        long,
        requires = "plan",
        conflicts_with_all = ["matches", "download", "resume"],
        value_delimiter = ','
    )]
    views: Vec<u32>,
    /// Pick from all eligible study views, favoring different classes and clear subjects.
    #[arg(long, conflicts_with_all = ["resume", "views"])]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    varied: bool,
    /// Disable the spectator's player and trooper highlights in the measured worker.
    #[arg(long, conflicts_with = "resume")]
    no_spectator_glow: bool,
    /// Reuse a frozen scene for up to six measured cameras on the same tick.
    #[arg(long, requires = "no_spectator_glow", conflicts_with = "resume")]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    share_scene: bool,
    /// Additional measured objectives to include in Studio reviews.
    #[arg(
        long,
        requires = "no_spectator_glow",
        conflicts_with = "resume",
        value_delimiter = ','
    )]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    extra_targets: Vec<String>,
    /// Only draw actors in these resolved Studio classes, including on depth passes.
    #[arg(
        long,
        requires = "no_spectator_glow",
        conflicts_with = "resume",
        value_delimiter = ','
    )]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    render_classes: Vec<String>,
}

impl ClientBatch {
    pub(crate) fn run(self, home: &Path) -> Result<()> {
        self.options.validate(self.input.plan.len())?;
        self.input.run(home, Product::Client(self.options))
    }
}

#[derive(Clone, Deserialize, Serialize, Debug, PartialEq)]
struct Camera {
    tick: u32,
    engine: u32,
    pose: [f64; 6],
    hero: [u32; 2],
    unit: [u32; 2],
}

type Cameras = Vec<(u32, Camera)>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rejection {
    status: String,
    reason: String,
}

struct Worker {
    scripts: tempfile::TempDir,
    game: PathBuf,
    selection: Option<PathBuf>,
}

enum CaptureMode {
    Open(Worker),
    Finished,
}

impl CaptureMode {
    fn open(out: &Path, game: &Path, home: &Path, classes: &[String]) -> Result<Self> {
        for marker in ["summary.json", "review-template.json"] {
            let path = out.join(marker);
            ensure!(!path.is_symlink(), "Unexpected link in the batch");
            if path.try_exists()? {
                return Ok(Self::Finished);
            }
        }
        Ok(Self::Open(Worker::new(game, home, classes)?))
    }
}

fn check_render_keys(keys: &[String]) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let mut known: BTreeSet<String> = serde_json::from_str(include_str!("../studio/classes.json"))?;
    let catalog: Vec<Value> = serde_json::from_str(include_str!("../studio/catalog.json"))?;
    for row in catalog {
        known.insert(
            row["key"]
                .as_str()
                .context("Missing entity key")?
                .to_owned(),
        );
    }
    ensure!(
        keys.iter().all(|k| known.remove(k)),
        "Unknown or repeated render class"
    );
    Ok(())
}

fn check_render_selection(proof: &Value, keys: &[String]) -> Result<()> {
    ensure!(
        if keys.is_empty() {
            proof.get("selection").is_none()
        } else {
            proof["selection"]["classes"] == json!(keys)
                && proof["selection"]["excluded"].is_array()
        },
        "Frame belongs to a different render selection"
    );
    Ok(())
}

macro_rules! scripts {
    ($($name:literal),+ $(,)?) => {
        &[$(($name, include_bytes!(concat!("../native_replay/", $name)) as &[u8])),+]
    };
}

const FILES: &[(&str, &[u8])] = scripts!(
    "play.py",
    "client_color.py",
    "client_demo.py",
    "client_depth.py",
    "client_frames.py",
    "client_glass.py",
    "client_instances.py",
    "client_layout.py",
    "client_plan.py",
    "client_probes.py",
    "client_start.py",
    "client_view.py",
    "engine_host.py",
    "practice_config.py",
    "practice_plan.py",
    "profile.json",
    "client_modules.json",
);

const HERO_FILES: &[(&str, &[u8])] = scripts!(
    "hero_batch.py",
    "hero_worker.py",
    "hero_plan.py",
    "hero_heatmap.py",
);

#[derive(Args)]
pub(crate) struct PracticeCameras {
    /// Local practice folder with a server audit and recording.
    practice: PathBuf,
    /// Map folder generated with hero-heatmap --captures.
    map: PathBuf,
    /// New review directory outside the game and input folders.
    out: PathBuf,
    /// Also capture the given one-based rank twice at the same tick.
    #[arg(long, value_name = "RANK")]
    render: Option<std::num::NonZeroU32>,
}

impl PracticeCameras {
    pub(crate) fn run(self) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let extra = scripts!("practice.py", "practice_cameras.py", "hero_plan.py");
        for (name, data) in FILES.iter().chain(extra) {
            fs::write(dir.path().join(name), data)?;
        }
        let game = install::identity()?.0;
        let aim = dir.path().join("aim.json");
        replay::hero_tracks::practice_aim(&self.practice, &aim)?;
        let status = Command::new("python")
            .args(["-I", "-B"])
            .arg(dir.path().join("practice_cameras.py"))
            .arg(game.parent().context("Missing game root")?)
            .arg(self.practice)
            .arg(self.map)
            .arg(aim)
            .arg(self.out)
            .arg(self.render.map_or(0, |k| k.get()).to_string())
            .stdin(Stdio::null())
            .status()
            .context("Start the practice planner with Python 3.11 or newer")?;
        ensure!(status.success(), "Practice planner exited with {status}");
        Ok(())
    }
}

#[derive(Args)]
pub(crate) struct HeroArgs {
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<OsString>,
}

impl HeroArgs {
    pub(crate) fn batch(self, home: &Path) -> Result<()> {
        let render = self.args.iter().any(|a| a == "--render");
        self.run(home, "hero_batch.py", render)
    }

    pub(crate) fn heatmap(self, home: &Path) -> Result<()> {
        self.run(home, "hero_heatmap.py", false)
    }

    fn run(self, home: &Path, script: &str, render: bool) -> Result<()> {
        let dir = tempfile::tempdir()?;
        for (name, data) in FILES.iter().chain(HERO_FILES) {
            fs::write(dir.path().join(name), data)?;
        }
        let mut command = Command::new("python");
        command
            .args(["-I", "-B"])
            .arg(dir.path().join(script))
            .env("REPLAYLAB_HOME", home);
        if render {
            let game = install::identity()?.0;
            command
                .arg("--game")
                .arg(game.parent().context("Missing game root")?);
        }
        let result = command
            .args(self.args)
            .stdin(Stdio::null())
            .status()
            .context("Start the replay helper with Python 3.11 or newer")?;
        ensure!(result.success(), "Replay helper exited with {result}");
        Ok(())
    }
}

impl Worker {
    fn new(game: &Path, home: &Path, classes: &[String]) -> Result<Self> {
        let scripts = tempfile::tempdir()?;
        for (name, data) in FILES {
            fs::write(scripts.path().join(name), data)?;
        }
        let selection = if classes.is_empty() {
            None
        } else {
            let file = scripts.path().join("render-set.json");
            let units = crate::npc::Catalog::current(home)?.render_units(classes);
            crate::write(&file, &json!({"classes": classes, "units": units}))?;
            Some(file)
        };
        Ok(Self {
            scripts,
            game: game.to_owned(),
            selection,
        })
    }

    fn draw(
        &self,
        plan: &Path,
        demo: &Path,
        view: u32,
        also: &[u32],
        capture: &Path,
        no_glow: bool,
    ) -> Result<Option<Rejection>> {
        let mut cmd = Command::new("python");
        cmd.args(["-I", "-B"])
            .arg(self.scripts.path().join("play.py"))
            .arg("--game")
            .arg(&self.game)
            .arg("--demo")
            .arg(demo)
            .arg("--plan")
            .arg(plan)
            .arg("--view")
            .arg(view.to_string())
            .args(["--width", "1280", "--measure", "--output"])
            .arg(capture)
            .stdin(Stdio::null());
        if no_glow {
            cmd.arg("--no-spectator-glow");
        }
        if let Some(path) = &self.selection {
            cmd.arg("--render-set").arg(path);
        }
        if !also.is_empty() {
            cmd.arg("--also").args(also.iter().map(u32::to_string));
        }
        let result = cmd
            .output()
            .context("Start the replay client worker with Python 3.11 or newer")?;
        if result.status.success() {
            ensure!(capture.is_dir(), "Worker omitted its capture");
            return Ok(None);
        }
        if result.status.code() == Some(3) && !capture.try_exists()? {
            let rejection: Rejection =
                serde_json::from_slice(&result.stdout).context("Missing camera rejection")?;
            rejection.check()?;
            return Ok(Some(rejection));
        }
        bail!(
            "Client worker {}. {}",
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        )
    }

    fn shared_captures(&self, job: &Planned, views: &Cameras) -> Result<()> {
        for indices in fresh_scenes(&job.root, views)?.values() {
            for group in indices.chunks(6).filter(|group| group.len() > 1) {
                let staging = tempfile::tempdir_in(&job.root)?;
                let output = staging.path().join("group");
                eprintln!("Sharing scene for cameras {group:?}");
                if let Some(rejection) = self.draw(
                    &job.plan,
                    &job.demo.path,
                    group[0],
                    &group[1..],
                    &output,
                    true,
                )? {
                    eprintln!(
                        "Retrying separately after a held view. {}",
                        rejection.reason
                    );
                    continue;
                }
                for index in group {
                    let stage = output.join(index.to_string());
                    if stage.join("retry.json").try_exists()? {
                        eprintln!("Using a fresh scene for view {index}");
                        continue;
                    }
                    let dir = job.root.join(format!("view-{index:06}"));
                    fs::create_dir(&dir)?;
                    fs::rename(stage, dir.join("capture"))?;
                }
            }
        }
        Ok(())
    }
}

fn fresh_scenes(root: &Path, views: &Cameras) -> Result<BTreeMap<(u32, u32), Vec<u32>>> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (index, camera) in views {
        let dir = root.join(format!("view-{index:06}"));
        ensure!(!dir.is_symlink(), "Unexpected link in the batch");
        if !dir.try_exists()? {
            groups
                .entry((camera.tick, camera.engine))
                .or_default()
                .push(*index);
        }
    }
    Ok(groups)
}

impl Rejection {
    fn check(&self) -> Result<()> {
        ensure!(
            self.status == "held" && (1..=240).contains(&self.reason.len()),
            "Invalid view rejection"
        );
        Ok(())
    }
}

impl Options {
    fn validate(&self, plans: usize) -> Result<()> {
        check_render_keys(&self.render_classes)?;
        ensure!(
            self.render_classes.is_empty()
                || self.no_spectator_glow
                    && self
                        .extra_targets
                        .iter()
                        .all(|k| self.render_classes.contains(k)),
            "Render selection needs measured display controls and all requested objectives"
        );
        ensure!(
            !self.share_scene || self.no_spectator_glow,
            "Shared scenes require measured cameras without glow"
        );
        ensure!(
            matches!(self.limit, None | Some(1..=32)),
            "Expected a camera limit from 1 to 32"
        );
        if !self.extra_targets.is_empty() {
            let allowed: BTreeMap<String, String> =
                serde_json::from_str(include_str!("../studio/extra-classes.json"))?;
            ensure!(
                self.no_spectator_glow
                    && self.extra_targets.iter().all(|k| allowed.contains_key(k))
                    && self.extra_targets.iter().collect::<BTreeSet<_>>().len()
                        == self.extra_targets.len(),
                "Select distinct additional Studio classes and disable spectator glow"
            );
        }
        if !self.views.is_empty() {
            ensure!(
                plans == 1 && self.limit.is_none() && !self.varied,
                "Use --views with one --plan and no --limit or --varied"
            );
            ensure!(
                self.views.len() <= 32
                    && self.views.iter().collect::<BTreeSet<_>>().len() == self.views.len(),
                "Expected up to 32 distinct study views"
            );
        }
        Ok(())
    }

    fn cameras(&self, job: &Planned) -> Result<(replay::play::Play, Cameras)> {
        let study: Value = read(&job.plan.join("study.json"))?;
        ensure!(
            study["schema"] == 6
                && study["viewport"]
                    == json!({"offset":[0,0],"size":[2560,1440],"source":[2560,1440]}),
            "Expected a native, HUD-free offline plan using the installed game"
        );
        let all: Vec<Camera> = read(&job.plan.join("views.json"))?;
        let limit = self.limit.unwrap_or(3);
        let (ids, play) = if self.varied {
            let (play, positions) =
                replay::play::with_camps(&job.demo, all.iter().map(|camera| camera.tick))?;
            let ids = review::queue::varied_views(&job.plan, &job.queue, &positions, limit)?;
            (ids, Some(play))
        } else if self.views.is_empty() {
            let ids = job.queue["rows"]
                .as_array()
                .context("Missing camera queue")?
                .iter()
                .take(usize::from(limit))
                .map(|r| number(&r["study_view"]))
                .collect::<Result<Vec<_>>>()?;
            (ids, None)
        } else {
            (self.views.clone(), None)
        };
        let mut views = Vec::new();
        for index in ids {
            let view = all
                .get(index as usize)
                .context("View outside the camera study")?;
            ensure!(
                !views.iter().any(|(_, v)| v == view),
                "Repeated camera at one tick"
            );
            views.push((index, view.clone()));
        }
        persist(&job.root.join("cameras.json"), &views)?;
        let play = match play {
            Some(play) => play,
            None => replay::play::scan(&job.demo.path, job.demo.match_id(), job.demo.client())?,
        };
        Ok((play, views))
    }

    pub(super) fn capture(
        &self,
        home: &Path,
        citadel: &Path,
        out: &Path,
        input: &Selection,
        batch: &str,
    ) -> Result<()> {
        self.validate(
            input
                .recordings
                .iter()
                .filter(|r| r.existing.is_some())
                .count(),
        )?;
        ensure!(
            self.views.is_empty() || input.recordings.len() == 1,
            "Explicit cameras require one recording"
        );
        let game = citadel.parent().context("Game root")?;
        super::check_client_output(out, game)?;
        let mode = CaptureMode::open(out, game, home, &self.render_classes)?;
        ensure!(
            self.extra_targets.is_empty()
                || (input.source.client == 6965 && input.source.build == 27678042),
            "Additional objectives need the verified 6965 build"
        );
        let mut reviews = BatchReview::new(home, &input.source, &self.extra_targets);
        let mut matches = BTreeSet::new();
        let mut results = Vec::new();
        let mut counts = BTreeMap::<String, usize>::new();
        for entry in &input.recordings {
            let mid = entry.match_id;
            ensure!(mid > 0 && matches.insert(mid), "Repeated or zero match");
            if matches!(mode, CaptureMode::Finished) {
                let root = out.join(mid.to_string());
                ensure!(
                    root.is_dir(),
                    "Missing previously captured view for match {mid}"
                );
                ensure!(
                    entry.existing.is_some() || root.join("plan").is_dir(),
                    "Missing camera plan for finished match {mid}"
                );
            }
            let job = entry.plan(home, out, input)?;
            let (play, views) = self.cameras(&job)?;
            for (_, camera) in &views {
                play.check(camera.tick)?;
            }
            if self.share_scene
                && let CaptureMode::Open(worker) = &mode
            {
                worker.shared_captures(&job, &views)?;
            }
            for (index, camera) in views {
                let result = camera
                    .process(&mut reviews, &job, &mode, index, self)
                    .with_context(|| {
                        format!(
                            "Match {mid}, study view {index}. Resolve the error and use --resume"
                        )
                    })?;
                let status = result["status"].as_str().context("Review status")?;
                *counts.entry(status.into()).or_default() += 1;
                eprintln!("Match {mid}, view {index}, tick {}. {status}", camera.tick);
                results.push(result);
            }
            job.demo.check()?;
            ensure!(
                sha(&job.plan.join("queue.json"))? == job.queue_hash,
                "Camera queue changed"
            );
            super::review::verify_files(
                &job.plan,
                &read(&job.plan.join("study.json"))?,
                job.queue["study_sha256"].as_str().context("Study digest")?,
            )?;
        }
        ensure!(
            install::identity()?.1 == input.source,
            "Game changed during capture"
        );
        let summary = json!({
            "schema":1,"status":"review_required","labels_produced":0,"batch_sha256":batch,
            "source":input.source,"matches":matches,"counts":counts,"views":results,
        });
        persist(&out.join("summary.json"), &summary)?;
        persist(
            &out.join("review-template.json"),
            &json!({"schema":1,"reviewed_sizes":[320,640],"frames":[]}),
        )?;
        println!(
            "{}",
            json!({"batch":out,"matches":matches.len(),"views":results.len(),"counts":counts,"labels_produced":0})
        );
        Ok(())
    }
}

impl Camera {
    fn check(
        &self,
        frame: &Value,
        mid: u32,
        demo: &str,
        index: u32,
        no_glow: bool,
        schema: u32,
    ) -> Result<()> {
        let source = &frame["source"];
        let identity = |name: &str| json!([source[name]["entity"], source[name]["serial"]]);
        ensure!(
            frame["width"] == 1280
                && frame["height"] == 720
                && source["match"] == mid
                && source["view"] == index
                && source["original"] == demo
                && source["recording"] == demo
                && source["tick"] == self.tick
                && source["engine_tick"] == self.engine
                && source["pose"] == json!(self.pose)
                && identity("hero") == json!(self.hero)
                && identity("unit") == json!(self.unit)
                && (if no_glow {
                    schema == 8
                } else {
                    matches!(schema, 4 | 6 | 7)
                }),
            "Wrong match, view, time, subjects or spectator settings"
        );
        Ok(())
    }

    fn process(
        &self,
        reviews: &mut BatchReview<'_>,
        job: &Planned,
        mode: &CaptureMode,
        index: u32,
        options: &Options,
    ) -> Result<Value> {
        let no_glow = options.no_spectator_glow;
        let mid = job.demo.match_id();
        let name = format!("view-{index:06}");
        let dir = job.root.join(&name);
        let done = dir.join("result.json");
        let rejection = dir.join("rejection.json");
        let capture = dir.join("capture");
        let review = dir.join("review");
        for path in [&dir, &done, &rejection, &capture, &review] {
            ensure!(!path.is_symlink(), "Unexpected link in the batch");
        }
        let complete = done.try_exists()?;
        if !capture.try_exists()? && !rejection.try_exists()? {
            let CaptureMode::Open(worker) = mode else {
                bail!("Missing previously captured view");
            };
            ensure!(
                !complete && !review.try_exists()?,
                "Missing previously captured view"
            );
            fs::create_dir_all(&dir)?;
            if let Some(reason) =
                worker.draw(&job.plan, &job.demo.path, index, &[], &capture, no_glow)?
            {
                persist(&rejection, &reason)?;
            }
        }
        let mut outcome = if rejection.try_exists()? {
            ensure!(
                !capture.try_exists()? && !review.try_exists()?,
                "Declined camera also has output"
            );
            let saved: Rejection = read(&rejection)?;
            saved.check()?;
            json!(saved)
        } else {
            let original = fs::read(capture.join("frame.json"))?;
            let digest = format!("{:x}", Sha256::digest(&original));
            let frame: Value = serde_json::from_slice(&original)?;
            let visibility = fs::read(capture.join("visibility.json"))?;
            let proof: Value = serde_json::from_slice(&visibility)?;
            check_render_selection(&proof, &options.render_classes)?;
            let proof_digest = format!("{:x}", Sha256::digest(&visibility));
            ensure!(
                frame["visibility_sha256"] == proof_digest,
                "Changed client visibility evidence"
            );
            self.check(
                &frame,
                mid,
                job.demo.digest(),
                index,
                no_glow,
                number(&proof["schema"])?,
            )?;
            let mut item =
                prepare_review(reviews, &capture, &review, complete, &digest, &proof_digest)?;
            item["capture_sha256"] = json!(digest);
            if item.get("selection").is_some() {
                item["selection"] = json!(format!("{mid}/{name}/review/client.json"));
            }
            item
        };
        outcome["match"] = json!(mid);
        outcome["view"] = json!(index);
        outcome["tick"] = json!(self.tick);
        persist(&done, &outcome)?;
        Ok(outcome)
    }
}

fn prepare_review(
    reviews: &mut BatchReview<'_>,
    capture: &Path,
    review: &Path,
    complete: bool,
    digest: &str,
    proof_digest: &str,
) -> Result<Value> {
    let prior = review.try_exists()?;
    let result = reviews.stage(capture, review);
    ensure!(
        sha(&capture.join("frame.json"))? == digest
            && sha(&capture.join("visibility.json"))? == proof_digest,
        "Take changed while preparing review"
    );
    let (check, summary) = match result {
        Err(err) if !prior && err.is::<client_pairs::UnusableView>() => {
            return Ok(json!({"status":"held","reason":err.to_string()}));
        }
        other => other?,
    };
    if prior || complete {
        for name in [
            "frame.png",
            "ids.png",
            "frame.320.png",
            "frame.640.png",
            "client.json",
        ] {
            let saved = review.join(name);
            ensure!(
                fs::symlink_metadata(&saved)?.is_file()
                    && sha(&saved)? == sha(&check.path().join(name))?,
                "Changed review file {}",
                saved.display()
            );
        }
    } else {
        fs::rename(check.path(), review)?;
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_is_part_of_capture_identity() -> Result<()> {
        let keys = vec![
            "trooper_medic_sapphire".to_owned(),
            "trooper_ranged_sapphire".to_owned(),
        ];
        let mut options = Options {
            render_classes: keys.clone(),
            ..Default::default()
        };
        assert!(options.validate(1).is_err());
        options.no_spectator_glow = true;
        serde_json::from_value::<Options>(json!(options))?.validate(1)?;
        let proof = json!({"selection":{"classes":keys,"excluded":[95]}});
        check_render_selection(&proof, &keys)?;
        assert!(check_render_selection(&proof, &[]).is_err());
        assert!(check_render_selection(&json!({}), &keys).is_err());
        options.render_classes.push("hero_6".into());
        options.validate(1)?;
        assert!(check_render_selection(&proof, &options.render_classes).is_err());
        options.render_classes.push("hero_6".into());
        assert!(options.validate(1).is_err());
        options.render_classes = vec!["not_a_class".into()];
        assert!(options.validate(1).is_err());
        Ok(())
    }

    #[test]
    fn share_only_new_views_with_both_clocks_matching() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::create_dir(dir.path().join("view-000003"))?;
        let cam = |tick, engine| Camera {
            tick,
            engine,
            pose: [2., 1., 0., 0., 5., 0.],
            hero: [1, 70],
            unit: [4, 14],
        };
        let views = vec![
            (1, cam(40, 70)),
            (3, cam(40, 70)),
            (4, cam(40, 71)),
            (5, cam(41, 70)),
            (8, cam(40, 70)),
        ];
        let groups = fresh_scenes(dir.path(), &views)?;
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[&(40, 70)], [1, 8]);
        let mut options = Options {
            share_scene: true,
            ..Default::default()
        };
        assert!(options.validate(1).is_err());
        options.no_spectator_glow = true;
        serde_json::from_value::<Options>(json!(options))?.validate(1)?;
        Ok(())
    }

    #[test]
    fn finished_batches_never_recreate_lost_views_but_recover_a_saved_hold() -> Result<()> {
        let home = tempfile::tempdir()?;
        let library = home.path().join("library/7");
        fs::create_dir_all(&library)?;
        let demo = library.join("7.dem");
        fs::write(&demo, b"recorded")?;
        persist(
            &library.join("verified.json"),
            &json!({"match_id":7,"client":6959,"sha256":sha(&demo)?}),
        )?;
        let game = home.path().join("game");
        let camera = Camera {
            tick: 42,
            engine: 55,
            pose: [2., 1., 0., 0., 5., 0.],
            hero: [1, 70],
            unit: [4, 14],
        };
        for marker in ["summary.json", "review-template.json"] {
            let batch = tempfile::tempdir()?;
            let out = batch.path();
            persist(&out.join(marker), &json!({}))?;
            let job = Planned {
                demo: replay::Recording::open(home.path(), 7, 6959)?,
                root: out.join("7"),
                plan: out.join("7/plan"),
                queue: Value::Null,
                queue_hash: String::new(),
            };
            fs::create_dir_all(&job.plan)?;
            let mode = CaptureMode::open(out, &game, home.path(), &[])?;
            let source = install::Source {
                build: 1,
                client: 6959,
                revision: 1,
                hashes: BTreeMap::new(),
            };
            let mut reviews = BatchReview::new(home.path(), &source, &[]);
            let mut run = || camera.process(&mut reviews, &job, &mode, 2, &Options::default());
            let dir = job.root.join("view-000002");
            let err = run().unwrap_err();
            assert!(!dir.exists(), "{marker}: {err:#}");
            assert!(err.to_string().contains("Missing previously captured view"));

            fs::create_dir(&dir)?;
            persist(
                &dir.join("rejection.json"),
                &json!({"status":"held","reason":"Unsettled actor"}),
            )?;
            assert_eq!(run()?["status"], "held");
            assert_eq!(read::<Value>(&dir.join("result.json"))?["tick"], 42);
            assert!(!dir.join("capture").exists());
        }
        Ok(())
    }

    #[test]
    fn resume_preserves_the_original_selection_mode_and_rejects_mixed_inputs() -> Result<()> {
        let original = json!({"limit":null,"views":[],"no_spectator_glow":false});
        let old: Options = serde_json::from_value(original.clone())?;
        old.validate(1)?;
        assert!(!old.varied);
        assert_eq!(json!(old), original);

        let varied = Options {
            varied: true,
            limit: Some(4),
            ..Default::default()
        };
        let saved = json!(varied);
        let resumed: Options = serde_json::from_value(saved.clone())?;
        resumed.validate(1)?;
        assert!(resumed.varied);
        assert_eq!(resumed.limit, Some(4));
        let mut mixed = saved;
        mixed["limit"] = Value::Null;
        mixed["views"] = json!([0]);
        assert!(
            serde_json::from_value::<Options>(mixed)?
                .validate(1)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn extra_objectives_are_opt_in_and_checked_on_resume() -> Result<()> {
        let default = Options::default();
        assert!(json!(default).get("extra_targets").is_none());
        let mut options = Options {
            extra_targets: vec!["guardian_amber".into(), "walker".into()],
            ..Default::default()
        };
        assert!(options.validate(1).is_err());
        options.no_spectator_glow = true;
        let saved: Options = serde_json::from_value(json!(options))?;
        saved.validate(1)?;
        assert_eq!(saved.extra_targets, options.extra_targets);
        for bad in [
            "walker",
            "summon_bishop",
            "neutral_sinners_sacrifice",
            "unknown",
        ] {
            options.extra_targets[0] = bad.into();
            assert!(options.validate(1).is_err());
        }
        Ok(())
    }

    #[test]
    fn explicit_choices_must_be_unique_and_unambiguous() {
        let options = Options {
            views: vec![0, 1],
            ..Default::default()
        };
        assert!(options.validate(1).is_ok());
        assert!(options.validate(2).is_err());
        assert!(
            Options {
                views: vec![0, 0],
                ..Default::default()
            }
            .validate(1)
            .is_err()
        );
    }

    #[test]
    fn a_completed_view_must_belong_to_the_requested_camera() -> Result<()> {
        let camera = Camera {
            tick: 42,
            engine: 55,
            pose: [2., 1., 0., 0., 5., 0.],
            hero: [1, 70],
            unit: [4, 14],
        };
        let frame = json!({"width":1280,"height":720,"source":{"match":17,"view":2,
            "original":"demo","recording":"demo","tick":42,"engine_tick":55,"pose":camera.pose,
            "hero":{"entity":1,"serial":70},"unit":{"entity":4,"serial":14}}});
        let check = |data: &Value, glow, schema| camera.check(data, 17, "demo", 2, glow, schema);
        check(&frame, true, 8)?;
        check(&frame, false, 7)?;
        assert!(check(&frame, true, 7).is_err());
        assert!(check(&frame, false, 8).is_err());
        for key in [
            "match",
            "view",
            "tick",
            "engine_tick",
            "pose",
            "hero",
            "unit",
            "recording",
            "original",
        ] {
            let mut other = frame.clone();
            other["source"][key] = Value::Null;
            assert!(check(&other, true, 8).is_err(), "{key}");
        }
        Ok(())
    }
}

#[derive(Args)]
pub(crate) struct EventBatch {
    /// Sample the intact soul shell before it can be shot.
    #[arg(long)]
    before: bool,
    /// Limit an orb capture to one launch subclass.
    #[arg(long)]
    subclass: Option<u32>,
    /// Draw only these resolved Studio classes.
    #[arg(long, value_delimiter = ',')]
    render_classes: Vec<String>,
    #[arg(long)]
    plan_only: bool,
    index: PathBuf,
    out: PathBuf,
    #[arg(long)]
    match_id: u32,
    #[arg(long, value_enum)]
    kind: crate::plan::events::Kind,
    #[arg(long, default_value_t = 0)]
    start: u32,
    #[arg(long, default_value_t = u32::MAX)]
    stop: u32,
    #[arg(long, default_value_t = 8)]
    limit: usize,
}

impl EventBatch {
    pub(crate) fn run(self, home: &Path) -> Result<()> {
        use crate::plan::events::{self, Kind};
        use crate::transient::Target;
        let expected = match (self.kind, self.before, self.subclass) {
            (Kind::Orb, true, _) => Target::OrbClosed,
            (Kind::Orb, false, _) => Target::OrbWindow,
            (Kind::Deadhead, false, None) => Target::Deadhead,
            _ => bail!("Use --before and --subclass only for an orb capture"),
        };
        check_render_keys(&self.render_classes)?;
        ensure!(
            self.render_classes.is_empty()
                || self.render_classes.iter().any(|k| k == expected.key()),
            "Event target is missing from render selection"
        );
        ensure!(
            self.kind != Kind::Pickup && self.start < self.stop,
            "Expected an orb or Deadhead interval"
        );
        let (citadel, source) = install::identity()?;
        let game = citadel.parent().context("Game root")?;
        super::check_client_output(&self.out, game)?;
        let demo = home
            .join("library")
            .join(self.match_id.to_string())
            .join(format!("{}.dem", self.match_id));
        let digest = sha(&demo)?;
        let args = events::Events {
            index: self.index,
            out: PathBuf::new(),
            kind: self.kind,
            isolated: true,
            limit: self.limit,
            before: self.before,
            paired: false,
            from_study: false,
            subclass: self.subclass,
            state: None,
            tick: None,
            actor: None,
        };
        let mut plan = events::sample(home, &args, None, Some(self.start..self.stop))?;
        ensure!(
            plan["match_id"] == self.match_id
                && plan["source"] == json!(source)
                && plan["demo"] == digest,
            "Event index changed"
        );
        plan["status"] = json!("studio_event_review");
        plan["interval"] = json!([self.start, self.stop]);
        plan["producer_sha256"] = json!(sha(&std::env::current_exe()?)?);
        if !self.render_classes.is_empty() {
            plan["render_classes"] = json!(self.render_classes);
        }
        fs::create_dir_all(&self.out)?;
        let file = self.out.join("event-plan.json");
        persist(&file, &plan)?;
        if self.plan_only {
            return Ok(());
        }
        let queue = sha(&file)?;
        let mode = CaptureMode::open(&self.out, game, home, &self.render_classes)?;
        let skull_units = (self.kind == Kind::Deadhead)
            .then(|| crate::npc::Catalog::current(home))
            .transpose()?;
        let mut results = Vec::new();
        for (i, row) in plan["rows"]
            .as_array()
            .context("Missing event rows")?
            .iter()
            .enumerate()
        {
            let view = i as u32;
            let dir = self.out.join(format!("view-{view:06}"));
            let capture = dir.join("capture");
            let result = dir.join("result.json");
            let rejection = dir.join("rejection.json");
            for path in [&dir, &capture, &result, &rejection] {
                ensure!(!path.is_symlink(), "Unexpected link in event batch");
            }
            if !capture.exists() && !rejection.exists() {
                let CaptureMode::Open(worker) = &mode else {
                    bail!("Missing event capture")
                };
                ensure!(!result.exists(), "Lost event capture");
                fs::create_dir_all(&dir)?;
                if let Some(reason) = worker.draw(&self.out, &demo, view, &[], &capture, true)? {
                    persist(&rejection, &reason)?;
                }
            }
            let mut item =
                json!({"view":view,"match":self.match_id,"tick":row["tick"],"queue":queue});
            if rejection.exists() {
                ensure!(!capture.exists(), "Rejected event has a capture");
                let held: Rejection = read(&rejection)?;
                held.check()?;
                item["status"] = json!("held");
                item["reason"] = json!(format!(
                    "Match {} tick {} target #{} serial {}: {}",
                    self.match_id, row["tick"], row["target"], row["serial"], held.reason
                ));
                eprintln!("{}", item["reason"]);
            } else {
                let frame: Value = read(&capture.join("frame.json"))?;
                let proof: Value = read(&capture.join("visibility.json"))?;
                check_render_selection(&proof, &self.render_classes)?;
                let image = sha(&capture.join("frame.png"))?;
                let data = &frame["source"];
                let target: crate::transient::Target =
                    serde_json::from_value(row["identity"].clone())?;
                ensure!(target == expected, "Captured the wrong event state");
                let runtime = &frame["frame"]["subjects"][1];
                let expected_class = match target {
                    Target::OrbWindow | Target::OrbClosed => ["CItemXP@@", "C_ItemXP@@"],
                    Target::Deadhead => [
                        "CNecro_HauntingSkullEntity@@",
                        "C_Necro_HauntingSkullEntity@@",
                    ],
                };
                let pose = json!([
                    row["position"][0],
                    row["position"][1],
                    row["position"][2],
                    row["angles"][0],
                    row["angles"][1],
                    0
                ]);
                let camera: Camera = serde_json::from_value(
                    json!({"tick":row["tick"],"engine":row["engine"],"pose":pose,
                    "hero":[row["event"]["snapshots"][0]["entity"],row["event"]["snapshots"][0]["serial"]],
                    "unit":[row["target"],row["serial"]]}),
                )?;
                camera.check(
                    &frame,
                    self.match_id,
                    &digest,
                    view,
                    true,
                    number(&proof["schema"])?,
                )?;
                ensure!(
                    frame["png_sha256"] == image
                        && frame["visibility_sha256"] == sha(&capture.join("visibility.json"))?
                        && data["build"] == source.build
                        && data["version"] == source.client
                        && frame["frame"]["tick"] == row["tick"]
                        && frame["frame"]["engine_tick"] == row["engine"]
                        && frame["frame"]["observer_mode"] == 4
                        && data["unit"]["identity"] == row["identity"]
                        && data["unit"]["tick"] == row["tick"]
                        && data["unit"]["engine_tick"] == row["engine"]
                        && frame["frame"]["subjects"][1]["identity"] == row["identity"]
                        && runtime["event_class"]
                            .as_str()
                            .is_some_and(|s| expected_class.contains(&s))
                        && frame["frame"]["subjects"][1]["entity"] == row["target"]
                        && frame["frame"]["subjects"][1]["serial"] == row["serial"]
                        && proof["display"]["citadel_player_glow_disabled"] == true
                        && proof["display"]["citadel_trooper_glow_disabled"] == true,
                    "Event receipt changed"
                );
                item["status"] = json!("proposal");
                item["class"] = json!(target.key());
                item["receipt"] = json!({"requested":row,"runtime":frame["frame"]["subjects"][1],"png_hash":image,"match_id":self.match_id,"demo_sha256":digest,
                    "reported_demo_tick":camera.tick,"reported_engine_tick":camera.engine,"dimensions":[1280,720],"view":"clean",
                    "evidence":crate::transient::Evidence::Proposal{queue:queue.clone(),capture:sha(&capture.join("frame.json"))?}});
                if let Some(units) = &skull_units {
                    let proof = serde_json::from_value(proof)?;
                    if let Some(measured) =
                        crate::event_mask::deadhead(&capture, &frame, &proof, row, units)?
                    {
                        item["receipt"]["measurement"] = measured;
                    } else {
                        item["status"] = json!("held");
                        item["reason"] =
                            json!("No isolated, measurable Deadhead body at this tick");
                        item.as_object_mut().unwrap().remove("receipt");
                    }
                }
            }
            persist(&result, &item)?;
            results.push(item);
        }
        ensure!(
            sha(&demo)? == digest && sha(&file)? == queue && install::identity()?.1 == source,
            "Changed event inputs"
        );
        persist(
            &self.out.join("summary.json"),
            &json!({"source":source,"matches":[self.match_id],"demo":digest,"views":results,"labels_produced":0}),
        )
    }
}
