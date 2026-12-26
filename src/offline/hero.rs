//! Render review-only spectator images. Each published chunk is sealed independently.
use super::{
    actors::Selection,
    boundary,
    capture::{check_entries, digest, save},
    document, files,
    follow::Task,
    plan::vector,
    run_isolated,
    tracks::{Event, Header, Sampling, Track, check_chunk},
    view::{Held, require_view},
};
use crate::{
    client_receipt::{recorded_world, valid_hash},
    install::{identity, sha},
};
use anyhow::{Context, Result, ensure};
use flate2::read::ZlibDecoder;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};
#[derive(
    Serialize, Deserialize, clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord,
)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    Visible,
    Hidden,
    Both,
}
impl Mode {
    pub fn passes(self) -> &'static [Mode] {
        match self {
            Self::Visible => &[Self::Visible],
            Self::Hidden => &[Self::Hidden],
            Self::Both => &[Self::Hidden, Self::Visible],
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Visible => "visible",
            Self::Hidden => "hidden",
            Self::Both => "both",
        }
    }
}
#[derive(clap::Args)]
pub(crate) struct HeroBatch {
    /// Local hero-track JSON Lines file.
    track: PathBuf,
    #[command(flatten)]
    sampling: Sampling,
    /// Compare the followed hero in the same view with and without their model.
    #[arg(long, value_enum, default_value = "visible")]
    visibility: Mode,
    /// 16:9 capture width, either 640 or 1280.
    #[arg(long, default_value_t = 1280)]
    width: u32,
    #[arg(long)]
    game: Option<PathBuf>,
    #[arg(long)]
    home: Option<PathBuf>,
    /// Review images and receipts outside the game directory.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Without this flag only count the requested views.
    #[arg(long, requires = "out")]
    render: bool,
    #[arg(long, requires = "render")]
    resume: bool,
    /// Apply the same ordered class selection as the dataset before drawing each preview.
    #[arg(long, requires = "render")]
    render_class_file: Option<PathBuf>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct Installation {
    pub build: u64,
    packages: BTreeMap<String, String>,
}
fn installed(game: &Path, h: &Header) -> Result<Installation> {
    let (active, source) = identity()?;
    ensure!(
        game.join("citadel").canonicalize()? == active.canonicalize()? && source.client == h.client,
        "Client does not match the recording. Only analysis is available"
    );
    let mut packages = source.hashes;
    packages.remove("extractor");
    Ok(Installation {
        build: source.build,
        packages,
    })
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct Config {
    pub schema: u32,
    pub header: Header,
    pub installation: Installation,
    pub width: u32,
    pub visibility: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render: Option<Selection>,
    track: String,
    code: String,
}
pub(super) fn check_install(game: &Path, config: &Config) -> Result<()> {
    ensure!(
        installed(game, &config.header)? == config.installation,
        "Game changed during capture"
    );
    Ok(())
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Job {
    #[serde(flatten)]
    pub config: Config,
    pub events: Vec<Event>,
}
impl Job {
    pub fn check(&self) -> Result<()> {
        let c = &self.config;
        if let Some(keys) = &c.render {
            keys.check()?;
            ensure!(
                c.visibility != Mode::Both,
                "Compare both passes without a class filter"
            );
        }
        ensure!(
            c.schema == 1
                && matches!(c.width, 640 | 1280)
                && valid_hash(&c.track)
                && valid_hash(&c.code),
            "Invalid follow batch"
        );
        check_chunk(&c.header, &self.events)
    }
    fn validate_frame(&self, frame: &Value, event: &Event) -> Result<()> {
        let subject = &frame["subjects"][0];
        let camera = vector::<7>(&frame["camera"])?;
        ensure!(
            frame["observer_mode"] == 2
                && frame["tick"] == event.tick
                && frame["engine_tick"] == event.engine_tick
                && frame["clocks"].as_array().is_some_and(|v| v.len() == 4
                    && v.iter()
                        .all(|n| n.as_f64() == Some(f64::from(event.engine_tick))))
                && frame["session_camera"] == frame["camera"]
                && camera[..3].iter().any(|&v| v != 0.)
                && camera[6] > 0.
                && camera[6] < 179.
                && frame["subjects"].as_array().is_some_and(|s| s.len() == 1)
                && subject["type"] == "player"
                && subject["entity"] == event.subject.entity
                && subject["serial"] == event.subject.serial
                && vector::<3>(&subject["packet_origin"])? == event.subject.origin,
            "Follow output changed on tick {}",
            event.tick
        );
        Ok(())
    }
    fn validate_pass(&self, dir: &Path, pass: Mode, modules: &Value) -> Result<Value> {
        let row = document(&dir.join("capture.json"))?;
        let c = &self.config;
        ensure!(
            row["modules"] == *modules
                && recorded_world(&row["groups"], Some(c.header.mid), c.installation.build)
                && row["mode"] == pass.name()
                && row["glow"] == false
                && row["endpoint_checks"]
                    .as_u64()
                    .is_some_and(|k| k >= 2 * self.events.len() as u64)
                && row["records"]
                    .as_array()
                    .is_some_and(|r| r.len() == self.events.len()),
            "Missing follow evidence"
        );
        let mut files = vec!["capture.json".to_string()];
        for (i, e) in self.events.iter().enumerate() {
            let item = &row["records"][i];
            self.validate_frame(&item["frame"], e)?;
            let name = format!("{}.png", e.tick);
            let path = dir.join(&name);
            ensure!(
                item["png"] == sha(&path)?
                    && image::image_dimensions(path)? == (c.width, c.width * 9 / 16),
                "Changed follow image"
            );
            files.push(name);
            if c.visibility == Mode::Both {
                files.push(format!("{}.z", e.tick));
            }
        }
        check_entries(dir, files)?;
        Ok(row)
    }
}
fn read_depth(path: &Path, width: u32, sha: &Value) -> Result<Vec<u8>> {
    let size = (width * width * 9 / 4) as u64;
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut z = ZlibDecoder::new(file);
    let mut bytes = Vec::with_capacity(size as usize);
    z.by_ref().take(size + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == size && z.total_in() == len && sha == &digest(&bytes),
        "Changed paired depth"
    );
    Ok(bytes)
}
fn compare_depth(visible: &[u8], hidden: &[u8]) -> Result<usize> {
    ensure!(
        visible.len() == hidden.len() && visible.len().is_multiple_of(4),
        "Mismatched depth buffers"
    );
    let d24 = |w: &[u8]| u32::from_le_bytes([w[0], w[1], w[2], 0]);
    let mut changed = 0;
    for (a, b) in visible.chunks_exact(4).zip(hidden.chunks_exact(4)) {
        let (first, second) = (d24(a), d24(b));
        require_view(
            first >= second,
            "A surface moved closer when the hero was hidden",
        )?;
        changed += usize::from(first != second);
    }
    require_view(changed > 0, "No measurable hero silhouette")?;
    Ok(changed)
}
pub(super) fn inspect(folder: &Path, job: &Job) -> Result<Value> {
    job.check()?;
    ensure!(
        !folder.is_symlink() && folder.is_dir(),
        "Unexpected batch path"
    );
    let path = folder.join("review.json");
    ensure!(
        document(&folder.join("seal.json"))? == sha(&path)?,
        "Changed review record"
    );
    let receipt = document(&path)?;
    ensure!(
        receipt["job"] == json!(job) && receipt["labels_produced"] == 0,
        "Different batch inputs"
    );
    let mut files = vec!["review.json".to_owned(), "seal.json".to_owned()];
    match receipt["status"].as_str() {
        Some("review") => {
            let frames = receipt["frames"]
                .as_array()
                .context("Missing review frames")?;
            ensure!(frames.len() == job.events.len(), "Incomplete batch");
            for (row, e) in frames.iter().zip(&job.events) {
                job.validate_frame(&row["frame"], e)?;
                for pass in job.config.visibility.passes() {
                    let name = format!("{}-{}.png", e.tick, pass.name());
                    ensure!(
                        sha(&folder.join(&name))? == row["images"][pass.name()],
                        "Image changed"
                    );
                    files.push(name);
                }
            }
        }
        Some("held") => ensure!(
            job.events.len() == 1 && receipt["reason"].as_str().is_some_and(|s| !s.is_empty()),
            "Invalid held view"
        ),
        _ => anyhow::bail!("Unknown capture status"),
    }
    check_entries(folder, files)?;
    Ok(receipt)
}
struct Batch<'a> {
    root: &'a Path,
    game: &'a Path,
    demo: &'a Path,
    modules: Value,
    totals: BTreeMap<String, usize>,
}
impl Batch<'_> {
    fn capture(&self, dir: &Path, job: &Job) -> Result<Value> {
        let c = &job.config;
        let mut results = BTreeMap::new();
        // Keep the hidden draw first. Separate processes prevent visible silhouettes on later ticks.
        let runs = if job.events.len() == 1 {
            std::slice::from_ref(&c.visibility)
        } else {
            c.visibility.passes()
        };
        for &mode in runs {
            let folder = dir.join(mode.name());
            let result = folder.join("result");
            fs::create_dir_all(&result)?;
            let task = Task {
                game: self.game.to_owned(),
                demo: self.demo.to_owned(),
                mode,
                job: job.clone(),
            };
            run_isolated(
                &folder,
                "hero-worker",
                &task,
                180 + 30 * job.events.len() as u32,
            )?;
            check_entries(&result, mode.passes().iter().map(|m| m.name().to_owned()))?;
            for &pass in mode.passes() {
                let name = pass.name();
                let base = result.join(name);
                let value = job.validate_pass(&base, pass, &self.modules)?;
                results.insert(pass, (base, value));
            }
        }
        let complete = dir.join("complete");
        fs::create_dir(&complete)?;
        let mut frames = Vec::new();
        let mut warnings = json!({});
        let mut missing = json!({});
        for (m, (_, r)) in &results {
            warnings[m.name()] = r["warnings"].clone();
            missing[m.name()] = r["missing"].clone();
        }
        for (index, e) in job.events.iter().enumerate() {
            let first = &results[&c.visibility.passes()[0]].1["records"][index]["frame"];
            let mut item = json!({"frame":first,"images":{},"depth":{}});
            let mut pair = BTreeMap::new();
            for (&mode, (root, record)) in &results {
                let row = &record["records"][index];
                require_view(&row["frame"] == first, "Mismatched paired views")?;
                let name = mode.name();
                let source = root.join(e.tick.to_string());
                if c.visibility == Mode::Both {
                    pair.insert(
                        mode,
                        read_depth(&source.with_extension("z"), c.width, &row["depth"])?,
                    );
                }
                fs::rename(
                    source.with_extension("png"),
                    complete.join(format!("{}-{name}.png", e.tick)),
                )?;
                item["images"][name] = row["png"].clone();
                item["depth"][name] = row["depth"].clone();
            }
            if c.visibility == Mode::Both {
                item["revealed_pixels"] =
                    json!(compare_depth(&pair[&Mode::Visible], &pair[&Mode::Hidden])?);
            }
            frames.push(item);
        }
        Ok(
            json!({"job":job,"labels_produced":0,"status":"review","warnings":warnings,"missing":missing,"modules":self.modules,"frames":frames}),
        )
    }
    fn render(&mut self, job: Job) -> Result<()> {
        job.check()?;
        let start = job.events[0];
        let name = format!(
            "{}-{}-{}",
            start.subject.entity,
            start.tick,
            job.events.last().unwrap().tick
        );
        let folder = self.root.join(&name);
        let split = folder.with_extension("split");
        ensure!(
            !folder.is_symlink()
                && !split.is_symlink()
                && !(folder.try_exists()? && split.try_exists()?),
            "Conflicting batch outputs"
        );
        if !folder.try_exists()? && !split.try_exists()? {
            let tmp = tempfile::Builder::new()
                .prefix(".follow-")
                .tempdir_in(self.root)?;
            let dir = tmp.path();
            let report = match self.capture(dir, &job) {
                Ok(receipt) => Some(receipt),
                Err(err) => {
                    let Some(Held(reason)) = err.downcast_ref::<Held>() else {
                        return Err(err);
                    };
                    if job.events.len() == 1 {
                        Some(json!({"job":job,"labels_produced":0,"status":"held","reason":reason}))
                    } else {
                        let path = dir.join("split");
                        save(
                            &path,
                            &json!({"digest":digest(&serde_json::to_vec(&job)?),"reason":reason}),
                        )?;
                        fs::rename(path, &split)?;
                        None
                    }
                }
            };
            if let Some(report) = report {
                let complete = if report["status"] == "held" {
                    let held = dir.join("held");
                    fs::create_dir(&held)?;
                    held
                } else {
                    dir.join("complete")
                };
                let review = complete.join("review.json");
                save(&review, &report)?;
                save(&complete.join("seal.json"), &sha(&review)?)?;
                inspect(&complete, &job)?;
                ensure!(
                    !folder.try_exists()? && !split.try_exists()?,
                    "Concurrent output"
                );
                fs::rename(complete, &folder)?;
            }
        }
        if split.try_exists()? {
            let entry = document(&split)?;
            ensure!(
                job.events.len() > 1
                    && entry["digest"] == digest(&serde_json::to_vec(&job)?)
                    && entry["reason"].as_str().is_some_and(|s| !s.is_empty()),
                "Changed split"
            );
            println!("{name} retrying individually {}", entry["reason"]);
            for event in job.events {
                self.render(Job {
                    config: job.config.clone(),
                    events: vec![event],
                })?;
            }
        } else {
            let receipt = inspect(&folder, &job)?;
            let status = receipt["status"].as_str().unwrap();
            *self.totals.entry(status.to_owned()).or_default() += job.events.len();
            println!(
                "{name} {status} {}",
                receipt["reason"].as_str().unwrap_or("")
            );
        }
        Ok(())
    }
}
impl HeroBatch {
    pub fn run(self, home: &Path) -> Result<()> {
        ensure!(
            matches!(self.width, 640 | 1280),
            "Expected 640 or 1280 pixels"
        );
        let track = Track::open(&self.track)?;
        let header = track.header.clone();
        let key = sha(&self.track)?;
        let mut jobs = 0usize;
        let mut heroes = BTreeMap::<u32, usize>::new();
        self.sampling.batches(track, |batch| {
            jobs += 1;
            *heroes.entry(batch[0].subject.hero).or_default() += batch.len();
            Ok(())
        })?;
        let count: usize = heroes.values().sum();
        println!(
            "{}",
            json!({"match":header.mid,"hero_samples":count,"heroes":heroes,"images_requested":count*self.visibility.passes().len(),"chunks":jobs})
        );
        if !self.render {
            return Ok(());
        }
        boundary::closed()?;
        let game = identity()?
            .0
            .parent()
            .context("Missing game root")?
            .to_owned();
        let canonical = game.canonicalize()?;
        if let Some(path) = self.game {
            ensure!(
                path.canonicalize()? == canonical,
                "Use the installed Steam game"
            );
        }
        let raw = self.out.context("Missing review destination")?;
        let out = std::path::absolute(&raw)?;
        let parent = out
            .parent()
            .context("Missing destination parent")?
            .canonicalize()?;
        ensure!(
            !out.is_symlink()
                && !parent.starts_with(&canonical)
                && parent.is_dir()
                && !out.canonicalize().is_ok_and(|p| p.starts_with(&canonical)),
            "Choose a folder outside the game"
        );
        let mid = header.mid.to_string();
        let base = self
            .home
            .as_deref()
            .unwrap_or(home)
            .join("library")
            .join(&mid);
        let demo = base.join(format!("{mid}.dem")).canonicalize()?;
        let receipt = document(&base.join("verified.json"))?;
        ensure!(
            receipt["match_id"] == header.mid
                && receipt["client"] == header.client
                && receipt["sha256"] == header.recording
                && sha(&demo)? == header.recording,
            "Wrong recording"
        );
        let installation = installed(&game, &header)?;
        let files = files::Installed::verify(&game, false)?;
        ensure!(
            files.extended,
            "Follow rendering requires a supported public replay client"
        );
        let render = if let Some(file) = &self.render_class_file {
            ensure!(
                self.visibility != Mode::Both,
                "Compare both passes without a class filter"
            );
            let classes = crate::render_filter::read_render_keys(file)?;
            let units = crate::npc::Catalog::current(home)?.render_units(&classes);
            Some(Selection {
                classes,
                units,
                states: Default::default(),
            })
        } else {
            None
        };
        let config = Config {
            schema: 1,
            header,
            installation,
            width: self.width,
            visibility: self.visibility,
            render,
            track: key,
            code: sha(&std::env::current_exe()?)?,
        };
        let mut plan = json!(&config);
        plan["selection"] = json!(self.sampling);
        if self.resume {
            ensure!(
                document(&out.join("batch.json"))? == plan,
                "Resume with the original inputs and options"
            );
        } else {
            ensure!(
                !out.try_exists()?,
                "Choose a new output folder or use --resume"
            );
            let stage = tempfile::tempdir_in(parent)?;
            let dir = stage.path().join("new");
            fs::create_dir(&dir)?;
            save(&dir.join("batch.json"), &plan)?;
            fs::rename(dir, &out)?;
        }
        let mut batch = Batch {
            root: &out,
            game: &game,
            demo: &demo,
            modules: json!(files.hashes),
            totals: BTreeMap::new(),
        };
        let track = Track::open(&self.track)?;
        ensure!(
            track.header == config.header && sha(&self.track)? == config.track,
            "Changed hero track"
        );
        self.sampling.batches(track, |events| {
            batch.render(Job {
                config: config.clone(),
                events: events.to_vec(),
            })
        })?;
        ensure!(
            sha(&self.track)? == config.track && sha(&demo)? == config.header.recording,
            "Source changed during capture"
        );
        check_install(&game, &config)?;
        println!("{}", json!({"totals":batch.totals,"labels_produced":0}));
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compare_reversed_depth_and_ignore_stencil() {
        assert_eq!(
            compare_depth(&[2, 0, 0, 3, 7, 0, 0, 1], &[1, 0, 0, 5, 7, 0, 0, 3]).unwrap(),
            1
        );
        assert!(compare_depth(&[1, 0, 0, 2], &[1, 0, 0, 7]).is_err());
        assert!(compare_depth(&[1, 0, 0, 2], &[2, 0, 0, 1]).is_err());
        assert!(compare_depth(&[0, 0, 1], &[1, 1]).is_err());
    }
    #[test]
    fn paired_camera_starts_hidden() {
        assert_eq!(Mode::Both.passes(), [Mode::Hidden, Mode::Visible]);
    }
}
