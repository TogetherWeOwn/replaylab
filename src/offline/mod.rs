//! Validate an offline replay and its requested cameras before opening the client.
#[macro_use]
mod ffi;
mod actors;
mod angles;
mod practice;
mod practice_plan;
mod practice_server;
pub(crate) use practice::PracticeCommand;
pub(crate) use practice::record_worker;
mod boundary;
mod calls;
mod capture;
mod color;
mod demo_timer;
mod diagnostics;
mod display;
mod effect_report;
mod events;
mod files;
mod follow;
mod frames;
mod heatmap;
mod hero;
mod history;
mod host;
mod scene;
pub(crate) use scene::run as scene_worker;
mod tracks;
mod transfer;
pub(crate) use follow::follow_worker;
pub(crate) use heatmap::HeroHeatmap;
pub(crate) use hero::HeroBatch;
pub(crate) use transfer::PracticeCameras;
mod plan;
mod player;
mod probes;
mod recording;
mod start;
mod surface;
mod view;
pub(crate) use capture::{CaptureJob, check_orb_history, render_worker};
pub(crate) use plan::{orb_seek, prepare_orbs};
pub(crate) use view::Held;
fn stage(task: &str, key: &str) {
    if std::env::var_os("REPLAYLAB_DIAGNOSTICS").is_some() {
        use std::{fs::OpenOptions, io::Write};
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open("renderer-stages.txt")
        {
            let _ = writeln!(file, "{task} {key}");
        }
    }
}
use anyhow::{Context, Result, ensure};
use plan::{Shot, Study};
use recording::Recording;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

struct Document(Value);
struct Json;
impl<'de> Visitor<'de> for Json {
    type Value = Document;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON without duplicate keys")
    }
    fn visit_bool<E: serde::de::Error>(self, b: bool) -> Result<Self::Value, E> {
        Ok(Document(Value::Bool(b)))
    }
    fn visit_i64<E: serde::de::Error>(self, x: i64) -> Result<Self::Value, E> {
        Ok(Document(x.into()))
    }
    fn visit_u64<E: serde::de::Error>(self, x: u64) -> Result<Self::Value, E> {
        Ok(Document(x.into()))
    }
    fn visit_f64<E: serde::de::Error>(self, x: f64) -> Result<Self::Value, E> {
        Ok(Document(x.into()))
    }
    fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<Self::Value, E> {
        Ok(Document(s.into()))
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(Document(Value::Null))
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut items: S) -> Result<Self::Value, S::Error> {
        let mut a = vec![];
        while let Some(Document(x)) = items.next_element()? {
            a.push(x);
        }
        Ok(Document(Value::Array(a)))
    }
    fn visit_map<M: MapAccess<'de>>(self, mut pairs: M) -> Result<Self::Value, M::Error> {
        let mut obj = serde_json::Map::new();
        while let Some((k, Document(v))) = pairs.next_entry::<String, Document>()? {
            if obj.insert(k, v).is_some() {
                return Err(serde::de::Error::custom("Duplicate JSON key"));
            }
        }
        Ok(Document(Value::Object(obj)))
    }
}
impl<'de> Deserialize<'de> for Document {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Json)
    }
}
fn document(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice::<Document>(&std::fs::read(path)?)
        .with_context(|| path.display().to_string())?
        .0)
}

#[derive(clap::Args, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    /// Also load the recorded map and seek to the pre-roll in an isolated client.
    #[arg(long)]
    pub device: bool,
    /// Installed game directory, containing the citadel and bin folders.
    #[arg(long)]
    pub game: PathBuf,
    /// Original offline recording.
    #[arg(long)]
    pub demo: PathBuf,
    /// Camera study or isolated event plan.
    #[arg(long)]
    pub plan: PathBuf,
    #[arg(long)]
    pub view: u32,
    #[arg(long,num_args=1..=5)]
    pub also: Vec<u32>,
    #[arg(long)]
    pub rewrite: Option<PathBuf>,
}

impl Request {
    fn shots(&self, game: &Path, audit: Option<&Value>) -> Result<Vec<Shot>> {
        let study = Study::open(&self.plan, game, &self.demo, audit)?;
        let first = study.shot(self.view)?;
        ensure!(
            self.also.is_empty() || first.lead() == player::WARMUP,
            "Orb history requires a fresh replay for each view"
        );
        let mut views = vec![first];
        for &n in &self.also {
            let v = study.shot(n)?;
            ensure!(
                v.tick == views[0].tick
                    && v.engine_tick == views[0].engine_tick
                    && !views.iter().any(|s| s.view == Some(n)),
                "Expected unique cameras for the same instant"
            );
            views.push(v);
        }
        Ok(views)
    }
    pub fn inspect(&self) -> Result<()> {
        let game = std::path::absolute(&self.game)?;
        let audit = self.rewrite.as_deref().map(document).transpose()?;
        let shots = self.shots(&game, audit.as_ref())?;
        let shot = &shots[0];
        let files = files::Installed::verify(&game, false)?;
        ensure!(
            files.build == shot.build && files.version == shot.version,
            "Recording targets another game build"
        );
        let index = Recording::inspect(&self.demo, shot, audit.as_ref(), None)?;
        if self.device {
            let scratch = tempfile::tempdir()?;
            let request = self.resolved()?;
            run_isolated(scratch.path(), "renderer-check-worker", &request, 210)?;
            ensure!(
                scratch.path().join("renderer-ok").is_file(),
                "Worker failed to finish"
            );
        }
        println!(
            "{}",
            json!({"source":shots,"index":index,"modules":files.hashes.len(),"profile":files.extended,"status":"verified_inputs","labels_produced":0})
        );
        Ok(())
    }
    fn resolved(&self) -> Result<Self> {
        Ok(Self {
            game: std::path::absolute(&self.game)?,
            demo: std::path::absolute(&self.demo)?,
            plan: std::path::absolute(&self.plan)?,
            rewrite: self.rewrite.as_ref().map(std::path::absolute).transpose()?,
            ..self.clone()
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Launch {
    Replay,
    Practice,
    GameModes,
}

fn with_client<T>(
    game: &Path,
    width: u32,
    mode: Launch,
    action: impl FnOnce(&start::Runtime, &mut boundary::Offline) -> Result<T>,
) -> Result<T> {
    with_renderer(game, mode, |host, offline| {
        let mut rt = start::Runtime::bind(host)?;
        stage("starting", "playback");
        let session = rt.start(width as usize).and_then(|_| {
            offline.offline()?;
            host.verify_loaded()?;
            action(&rt, offline)
        });
        stage("closing", "playback");
        let cleanup = rt.finish();
        let value = session?;
        cleanup?;
        Ok(value)
    })
}

pub(crate) fn check_scene_files(game: &Path, source: &crate::install::Source) -> Result<()> {
    verified_installation(game, false, source).map(drop)
}

fn verified_installation(
    game: &Path,
    practice: bool,
    source: &crate::install::Source,
) -> Result<files::Installed> {
    let files = files::Installed::verify(game, practice)?;
    ensure!(
        source.build == files.build && source.client == files.version,
        "Build changed"
    );
    Ok(files)
}

fn with_renderer<T>(
    game: &Path,
    mode: Launch,
    action: impl FnOnce(&'static host::Host, &mut boundary::Offline) -> Result<T>,
) -> Result<T> {
    use ffi::*;
    let _guard = boundary::Guard::acquire()?;
    let (active, source) = crate::install::identity()?;
    ensure!(
        active.canonicalize()? == game.join("citadel").canonicalize()?,
        "Use the installed Steam game"
    );
    let mut offline = boundary::Offline::new()?;
    let files = verified_installation(game, mode == Launch::Practice, &source)?;
    stage("starting", "renderer");
    let host = host::Host::new(files, mode == Launch::GameModes)?;
    let sdl = host.load("SDL3")?;
    let tier = host.load("tier0")?;
    ensure!(
        call!(tier.symbol(c"Plat_LoadSDL")?, P) != 0
            && call!(tier.symbol(c"Plat_GetModuleSDL")?, P) == sdl.base,
        "Incorrect SDL3 library"
    );
    offline.offline()?;
    let result = host.initialize().and_then(|_| {
        offline.offline()?;
        stage("checking", "loaded game files");
        host.verify_loaded()?;
        action(host, &mut offline)
    });
    stage("closing", "renderer");
    let finish = host.finish();
    let value = result?;
    finish?;
    offline.check()?;
    boundary::closed()?;
    stage("finished", "renderer");
    Ok(value)
}
fn run_isolated(
    folder: &Path,
    mode: &str,
    request: &impl serde::Serialize,
    seconds: u32,
) -> Result<()> {
    use std::{
        fs::File,
        os::windows::io::AsRawHandle,
        process::{Command, Stdio},
    };
    use windows_sys::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject};
    serde_json::to_writer(File::create_new(folder.join("job.json"))?, request)?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg(mode)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let wait = unsafe { WaitForSingleObject(child.as_raw_handle(), seconds.saturating_mul(1000)) };
    if wait != WAIT_OBJECT_0 {
        let _ = child.kill();
        child.wait()?;
        anyhow::bail!(
            "The isolated replay worker exceeded its time limit or stopped unexpectedly ({wait})"
        );
    }
    let status = child.wait()?;
    ensure!(
        status.code() != Some(51) && !folder.join("offline-stop").try_exists()?,
        "Offline playback stopped after a network endpoint was observed"
    );
    if status.code() == Some(3) && folder.join("held.json").is_file() {
        let held = document(&folder.join("held.json"))?;
        let message = held["reason"]
            .as_str()
            .filter(|s| (1..=240).contains(&s.len()))
            .context("Invalid held reason")?;
        return Err(view::Held(message.to_owned()).into());
    }
    if !status.success() {
        let stage = std::fs::read_to_string(folder.join("renderer-stages.txt")).unwrap_or_default();
        let error = std::fs::read_to_string(folder.join("error.txt")).unwrap_or_default();
        anyhow::bail!(
            "Offline renderer failed {status} {} {error}",
            stage.lines().last().unwrap_or_default()
        );
    }
    Ok(())
}
pub(crate) fn worker(action: impl FnOnce() -> Result<()>) -> Result<()> {
    if let Err(e) = action() {
        if let Some(reason) = e.downcast_ref::<Held>() {
            capture::save(
                Path::new("held.json"),
                &json!({"status":"held","reason":reason.0}),
            )?;
            std::process::exit(3)
        }
        use std::io::Write;
        if let Ok(mut file) = std::fs::File::create_new("error.txt") {
            let _ = writeln!(file, "{e:#}");
        }
        return Err(e);
    }
    Ok(())
}

impl Request {
    fn scene(&self) -> Result<(Vec<Shot>, PathBuf, Recording)> {
        use std::{fs::File, io::copy};
        let audit = self.rewrite.as_deref().map(document).transpose()?;
        let shots = self.shots(&self.game, audit.as_ref())?;
        let replay = std::env::current_dir()?.join("playback.dem");
        copy(
            &mut File::open(&self.demo)?,
            &mut File::create_new(&replay)?,
        )?;
        let recording = Recording::inspect(&replay, &shots[0], audit.as_ref(), None)?;
        Ok((shots, replay, recording))
    }
}
pub(crate) fn device_check() -> Result<()> {
    let request: Request = serde_json::from_value(document(Path::new("job.json"))?)?;
    let (shots, path, recording) = request.scene()?;
    with_client(&request.game, 1280, Launch::Replay, |rt, endpoints| {
        let shot = &shots[0];
        ensure!(
            rt.host.files.build == shot.build && rt.host.files.version == shot.version,
            "Client does not match the recording"
        );
        let entry = player::Entry {
            lead: shot.lead(),
            trace: false,
            trial: Default::default(),
        };
        player::World::playback(rt, &path, &recording, shot, entry, |world| {
            endpoints.check()?;
            world.player.verify()?;
            ensure!(
                world.player.relative().checked_add(shot.lead()) == Some(shot.tick),
                "Unexpected pre-roll clock"
            );
            Ok(())
        })
    })?;
    std::fs::File::create_new("renderer-ok")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_fields_cannot_override_the_earlier_value() {
        assert!(serde_json::from_str::<Document>(r#"[{"tick":100,"tick":101}]"#).is_err());
    }
    #[test]
    fn pose_rounding_cannot_change_camera() {
        let pose = [0., 0., 1., 0., 0., 0.];
        assert!(plan::confirm_pose(&[0., 0., 1., 0., 360., 0., 90.], &pose).is_ok());
        assert!(plan::confirm_pose(&[0., 0., 1.031, 0., 0., 0., 90.], &pose).is_err());
    }
}
