//! Verified local practice commands. Raw captures remain review material.
use super::{
    CaptureJob, Request, Shot,
    angles::{Side, ranked},
    practice_plan::{CameraSet, ManualView, Practice},
};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::path::{Path, PathBuf};
#[derive(clap::Subcommand)]
pub(crate) enum PracticeCommand {
    /// Record six local bots per team in a fresh offline process.
    Record(Record),
    /// Verify the local demo, installed game and server audit.
    Inspect(Inputs),
    /// Render one or more review views from a practice recording.
    Render(Render),
}
#[derive(clap::Args)]
pub(crate) struct Inputs {
    /// Optional installed Steam game folder.
    #[arg(long)]
    game: Option<PathBuf>,
    /// Directory containing the match, practice demo and audit.
    #[arg(long = "match")]
    dir: PathBuf,
}
#[derive(clap::Args)]
pub(crate) struct Render {
    #[command(flatten)]
    input: Inputs,
    /// New review directory outside the game and inputs.
    #[arg(long)]
    output: PathBuf,
    /// Replay tick with lead-in at 64 Hz.
    #[arg(long, required_unless_present = "pick", conflicts_with = "pick")]
    tick: Option<u32>,
    /// Suggested camera rank starting at 1.
    #[arg(long, conflicts_with_all=["players","camera","also_view"])]
    pick: Option<usize>,
    #[arg(long, value_enum, default_value = "suggested")]
    side: Side,
    /// Pitch adjustment for --pick. Negative looks up.
    #[arg(long, default_value_t = 0., allow_negative_numbers = true)]
    tilt: f64,
    #[arg(long, num_args = 2)]
    players: Vec<u16>,
    #[arg(long, num_args = 5, allow_negative_numbers = true)]
    camera: Vec<f64>,
    /// Add a measured view at the same tick. Supply A B X Y Z PITCH YAW.
    #[arg(
        long,
        num_args = 7,
        allow_negative_numbers = true,
        requires = "measure"
    )]
    also_view: Vec<String>,
    #[arg(long)]
    measure: bool,
    #[arg(long, requires = "measure")]
    no_spectator_glow: bool,
    #[arg(long, default_value_t = 640)]
    width: u32,
}
pub(super) fn game_path(game: Option<&Path>) -> Result<PathBuf> {
    let active = crate::install::identity()?
        .0
        .parent()
        .context("Missing game root")?
        .to_owned();
    if let Some(game) = game {
        ensure!(
            game.canonicalize()? == active.canonicalize()?,
            "Use the installed Steam game"
        );
    }
    Ok(active)
}
pub(super) fn destination<'a>(out: &'a Path, inputs: &[&Path]) -> Result<&'a Path> {
    ensure!(
        out.file_name().is_some() && !out.try_exists()? && !out.is_symlink(),
        "Expected a new output directory"
    );
    let parent = out.parent().context("Invalid output folder")?;
    let mut anchor = parent;
    while !anchor.try_exists()? {
        ensure!(
            anchor.file_name().is_some() && !anchor.is_symlink(),
            "Ambiguous output directory"
        );
        anchor = anchor.parent().context("No output parent")?;
    }
    let existing = anchor.canonicalize()?;
    ensure!(existing.is_dir(), "Output parent is not a directory");
    for root in inputs {
        ensure!(
            !existing.starts_with(root.canonicalize()?),
            "Keep output outside the game and input folders"
        );
    }
    Ok(parent)
}
impl PracticeCommand {
    pub fn run(self) -> Result<()> {
        match self {
            Self::Record(r) => r.run(),
            Self::Render(r) => r.run(),
            Self::Inspect(i) => {
                let game = game_path(i.game.as_deref())?;
                let p = Practice::load(&i.dir, &game, None)?;
                println!("{}", p.inspect(&i.dir)?);
                Ok(())
            }
        }
    }
}
impl Practice {
    pub(super) fn inspect(&self, dir: &Path) -> Result<serde_json::Value> {
        let shot = self.request(self.last - 48, None, None)?;
        let demo = dir.join("practice.dem");
        self.recording(&demo, &shot)?;
        Ok(
            json!({"recording":demo,"engine":self.engine["version"],"sha256":self.audit.replay_sha256,
        "packets":self.last,"server_samples":self.audit.samples.len(),"example_tick":shot.tick,
        "players":[shot.hero.entity,shot.unit.entity]}),
        )
    }
    pub(super) fn job(
        &self,
        game: PathBuf,
        dir: PathBuf,
        output: PathBuf,
        shots: &[Shot],
    ) -> Result<CaptureJob> {
        let tick = shots.first().context("No practice camera")?.tick;
        ensure!(
            shots.iter().all(|s| s.tick == tick),
            "Use a single practice tick"
        );
        let local = CameraSet {
            tick,
            views: shots.iter().map(ManualView::from).collect(),
            receipt: self.receipt_hash.clone(),
        };
        Ok(CaptureJob {
            request: Request {
                game,
                demo: dir.join("practice.dem"),
                plan: dir,
                view: tick,
                also: vec![],
                rewrite: None,
                device: false,
            },
            output,
            width: 1280,
            measure: true,
            record_playback: false,
            effect_trial: Default::default(),
            no_spectator_glow: true,
            local: Some(local),
            render_set: None,
        })
    }
}
fn optional<T, const N: usize>(v: Vec<T>) -> Result<Option<[T; N]>> {
    if v.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        v.try_into()
            .ok()
            .context("Invalid practice camera arguments")?,
    ))
}
impl Render {
    fn run(self) -> Result<()> {
        let game = game_path(self.input.game.as_deref())?;
        let dir = self.input.dir;
        let p = Practice::load(&dir, &game, None)?;
        let shots = if let Some(rank) = self.pick {
            ensure!(
                self.side != Side::Both || self.measure,
                "Both sides require --measure"
            );
            ranked(&p, rank, self.side, self.tilt)?
        } else {
            ensure!(
                self.side == Side::Suggested && self.tilt == 0.,
                "Use --pick with --side or --tilt"
            );
            let tick = self.tick.context("Select --tick or --pick")?;
            let mut list =
                vec![p.request(tick, optional(self.players)?, optional(self.camera)?)?];
            for v in self.also_view.chunks_exact(7) {
                let ids = [v[0].parse()?, v[1].parse()?];
                let pose = v[2..]
                    .iter()
                    .map(|n| n.parse())
                    .collect::<Result<Vec<f64>, _>>()?;
                list.push(p.request(tick, Some(ids), optional(pose)?)?);
            }
            list
        };
        let mut job = p.job(game, dir, self.output, &shots)?;
        job.width = self.width;
        job.measure = self.measure;
        job.no_spectator_glow = self.no_spectator_glow;
        job.execute()
    }
}
#[derive(clap::Args)]
pub(crate) struct Record {
    /// Optional installed Steam game folder.
    #[arg(long)]
    game: Option<PathBuf>,
    /// New directory for the original recording and audit.
    #[arg(long)]
    output: PathBuf,
    /// Length of the local simulation in whole seconds.
    #[arg(long,default_value_t=24,value_parser=clap::value_parser!(u32).range(8..=300))]
    seconds: u32,
}
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    game: PathBuf,
    seconds: u32,
}
impl Record {
    fn run(self) -> Result<()> {
        super::boundary::closed()?;
        let game = game_path(self.game.as_deref())?;
        let out = std::path::absolute(self.output)?;
        let parent = destination(&out, &[&game])?;
        std::fs::create_dir_all(parent)?;
        let tmp = tempfile::Builder::new()
            .prefix("practice-")
            .tempdir_in(parent)?;
        let stage = tmp.path().join("result");
        std::fs::create_dir(&stage)?;
        let job = Job {
            game,
            seconds: self.seconds,
        };
        super::run_isolated(
            tmp.path(),
            "practice-worker",
            &job,
            240.max(2 * self.seconds),
        )?;
        super::boundary::closed()?;
        let p = Practice::load(&stage, &job.game, Some(job.seconds))?;
        let mut summary = p.inspect(&stage)?;
        summary["recording"] = json!(out.join("practice.dem"));
        destination(&out, &[&job.game])?;
        std::fs::rename(stage, out)?;
        println!("{summary}");
        Ok(())
    }
}
pub(crate) fn record_worker() -> Result<()> {
    use super::{
        capture::{check_entries, save},
        document,
        practice_plan::{
            RATE, SOURCE, UNAVAILABLE, build_identity, capture_options, profile, profiles, validate,
        },
        practice_server::simulate,
        with_client,
    };
    use crate::{client_receipt::Audit, install::sha};
    use std::fs;
    let job: Job = serde_json::from_value(document(Path::new("job.json"))?)?;
    let game = game_path(Some(&job.game))?;
    let working = std::env::current_dir()?;
    ensure!(
        !working.canonicalize()?.starts_with(game.canonicalize()?),
        "Keep recordings outside game files"
    );
    let dir = working.join("observer");
    let out = working.join("result");
    check_entries(&out, [])?;
    fs::create_dir(&dir)?;
    let seconds = job.seconds;
    ensure!(
        (8..=300).contains(&seconds),
        "Unsupported practice duration"
    );
    let engine = build_identity(&game)?;
    let settings = profile(&game)?;
    let boot = super::Launch::Practice;
    let (tick_zero, samples, loaded, checks) = with_client(&game, 640, boot, |rt, endpoints| {
        let run = simulate(rt, endpoints, &settings, &dir, seconds);
        let (first, samples) = match run {
            Ok(data) => data,
            Err(error) => {
                let _ = fs::write("error.txt", format!("{error:#}"));
                std::process::exit(38)
            }
        };
        let loaded = rt.host.verify_loaded()?;
        endpoints.check()?;
        Ok((first, samples, loaded, endpoints.checks))
    })?;
    ensure!(
        engine == build_identity(&game)? && settings == profile(&game)?,
        "Game changed while recording"
    );
    let demo = out.join("practice.dem");
    fs::rename(dir.join("practice.dem"), &demo)?;
    let replay_sha256 = sha(&demo)?;
    let audit = Audit {
        replay_sha256,
        tick_zero,
        samples,
    };
    validate(&audit, seconds)?;
    let path = out.join("audit.json");
    {
        use std::io::Write;
        let mut writer = std::io::BufWriter::new(fs::File::create_new(&path)?);
        serde_json::to_writer(&mut writer, &audit)?;
        writer.flush()?;
    }
    save(
        &out.join("match.json"),
        &json!({"schema":1,"source":SOURCE,"map":"dl_midtown","engine":engine,
            "seconds":seconds,"packets":seconds*RATE,"tick_rate":RATE,"tick_zero":tick_zero,
            "settings":settings,"profiles":profiles(),"recording_options":capture_options(),"unavailable":UNAVAILABLE,
            "endpoint_checks":checks,"loaded_modules":loaded,"replay_sha256":audit.replay_sha256,
            "audit_sha256":sha(&path)?,"labels_produced":false
        }),
    )?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn outputs_cannot_be_nested_under_sources() -> Result<()> {
        let t = tempfile::tempdir()?;
        let input = t.path().join("input");
        std::fs::create_dir(&input)?;
        assert!(destination(&input.join("new/output"), &[&input]).is_err());
        assert!(!input.join("new").exists());
        assert!(destination(&t.path().join("safe/output"), &[&input]).is_ok());
        Ok(())
    }
    #[test]
    fn missing_components_cannot_disguise_a_source_directory() -> Result<()> {
        let t = tempfile::tempdir()?;
        let input = t.path().join("input");
        std::fs::create_dir(&input)?;
        let path = t.path().join("missing/../input/new/out");
        assert!(destination(&path, &[&input]).is_err());
        assert!(!input.join("new").exists());
        assert!(!t.path().join("missing").exists());
        Ok(())
    }
    #[test]
    fn parent_components_work_when_the_real_parent_can_be_checked() -> Result<()> {
        let t = tempfile::tempdir()?;
        let first = t.path().join("game");
        let second = t.path().join("practice");
        std::fs::create_dir(&first)?;
        std::fs::create_dir(&second)?;
        let inputs = [&*first, &*second];
        assert!(destination(&first.join("../results/next"), &inputs).is_ok());
        assert!(destination(&first.join("../practice/results/next"), &inputs).is_err());
        assert!(destination(&t.path().join("practice"), &inputs).is_err());
        Ok(())
    }
}
