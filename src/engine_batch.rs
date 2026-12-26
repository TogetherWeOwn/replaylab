//! Keep a committed plan and render per match. A restart is local and never
//! expands the set of recordings or interprets a missing decision as approval.
use super::{Options, number, profile_digest};
use crate::replay::combat::Encounters;
use crate::{
    fetch,
    install::{self, Source, sha},
    plan::fights::{self, Clock, Participants, StudyMode, StudyPart, review},
    read, replay, write,
};
use anyhow::{Context, Result, ensure};
use clap::{ArgGroup, Args};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

#[path = "client_batch.rs"]
mod client;
pub(crate) use client::{ClientBatch, EventBatch, HeroArgs, PracticeCameras};

#[derive(Args)]
pub(crate) struct Batch {
    #[command(flatten)]
    input: Inputs,
    /// Compare each frame to an independent run that omits one actor at a time.
    #[arg(long, conflicts_with = "resume")]
    confirm: bool,
}

impl Batch {
    pub(crate) fn run(self, home: &Path) -> Result<()> {
        self.input.run(
            home,
            Product::Engine {
                confirm: self.confirm,
            },
        )
    }
}

enum Product {
    Engine { confirm: bool },
    Client(client::Options),
}

#[derive(Args)]
#[command(group(ArgGroup::new("input").args(["matches","plan","download","resume"]).required(true)))]
struct Inputs {
    /// New batch directory, or the same directory for --resume.
    out: PathBuf,
    /// Comma-separated completed match IDs in the verified local library.
    #[arg(long, value_delimiter = ',')]
    matches: Vec<u32>,
    /// Reuse an existing live offline-plan directory. Repeat for more recordings.
    #[arg(long)]
    plan: Vec<PathBuf>,
    /// Opt in to downloading at most this many compatible public matches.
    #[arg(long,value_parser=clap::value_parser!(u32).range(1..=100))]
    download: Option<u32>,
    /// Recheck finished matches and continue locally with the original inputs.
    #[arg(long)]
    resume: bool,
    /// Target families in a fresh plan. Default all eligible small targets.
    #[arg(long,value_enum,conflicts_with_all=["resume","plan"])]
    encounters: Option<Encounters>,
    /// Cameras per screen zone for a new plan. Default 1.
    #[arg(long,value_parser=clap::value_parser!(u8).range(1..=32),conflicts_with_all=["resume","plan"])]
    per_zone: Option<u8>,
    /// Check every Mth candidate tick starting at N for each fresh plan.
    #[arg(long, value_name = "N/M", conflicts_with_all = ["resume", "plan"])]
    study_part: Option<StudyPart>,
    /// Maximum match lookups for --download. Default 12.
    #[arg(long,requires="download",conflicts_with_all=["matches","plan","resume"],value_parser=clap::value_parser!(u32).range(1..=500))]
    max_lookups: Option<u32>,
    /// Maximum managed library size in GiB. Default 12.
    #[arg(long,requires="download",conflicts_with_all=["matches","plan","resume"],value_parser=clap::value_parser!(u32).range(1..))]
    budget_gib: Option<u32>,
    /// Prefer a released hero during recording selection.
    #[arg(long,requires="download",conflicts_with_all=["matches","plan","resume"],conflicts_with="fill_from")]
    hero: Option<u32>,
    /// Use one exported dataset's training counts to target an underrepresented hero.
    #[arg(long,requires="download",conflicts_with_all=["matches","plan","resume"])]
    fill_from: Option<PathBuf>,
    #[arg(long,requires="fill_from",conflicts_with_all=["matches","plan","resume","hero"],value_parser=clap::value_parser!(u64).range(1..))]
    image_goal: Option<u64>,
    #[arg(long,requires="fill_from",conflicts_with_all=["matches","plan","resume","hero"],value_parser=clap::value_parser!(u64).range(1..))]
    group_goal: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    schema: u32,
    source: Source,
    producer_sha256: String,
    profile: String,
    per_zone: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    study_part: Option<StudyPart>,
    #[serde(default)]
    confirm: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client: Option<client::Options>,
    encounters: Encounters,
    recordings: Vec<Recording>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recording {
    match_id: u32,
    demo: String,
    existing: Option<Plan>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    dir: PathBuf,
    queue_sha256: String,
}
#[derive(Serialize, Default)]
struct Stats {
    frames: usize,
    held: usize,
    classes: BTreeMap<String, Counts>,
    reasons: BTreeMap<String, usize>,
}
#[derive(Serialize, Default)]
struct Counts {
    instances: usize,
    images: usize,
    matches: BTreeSet<u32>,
}

fn persist(path: &Path, value: &impl Serialize) -> Result<()> {
    if path.exists() {
        ensure!(
            fs::read(path)? == serde_json::to_vec_pretty(value)?,
            "Batch record changed at {}",
            path.display()
        );
    } else {
        let file = tempfile::NamedTempFile::new_in(path.parent().context("Batch folder")?)?;
        write(file.path(), value)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path)?;
    }
    Ok(())
}

fn batch_parent(out: &Path) -> &Path {
    out.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn check_client_output(out: &Path, game: &Path) -> Result<()> {
    let target = if out.try_exists()? {
        out
    } else {
        ensure!(!out.is_symlink(), "Dangling batch folder link");
        batch_parent(out)
    };
    ensure!(
        !target.canonicalize()?.starts_with(game.canonicalize()?),
        "Keep the batch outside the game"
    );
    Ok(())
}

impl Inputs {
    fn select(
        &self,
        home: &Path,
        source: &Source,
        producer: &str,
        product: Product,
    ) -> Result<Selection> {
        let mut ids = self.matches.clone();
        if let Some(count) = self.download {
            ids = fetch::acquire(
                home,
                fetch::Fetch {
                    count,
                    npcs: true,
                    max_lookups: self.max_lookups.unwrap_or(12),
                    budget_gib: self.budget_gib.unwrap_or(12),
                    hero: self.hero,
                    fill_from: self.fill_from.clone(),
                    image_goal: self.image_goal.unwrap_or(1),
                    group_goal: self.group_goal.unwrap_or(1),
                    reviewed_only: false,
                    require_clock_proof: false,
                    ids: vec![],
                    stride: 640,
                },
                None,
            )?;
        }
        let mut existing = BTreeMap::new();
        for path in &self.plan {
            let dir = path.canonicalize()?;
            let queue = review::engine_queue(&dir)?;
            let id = number(&queue["match_id"])?;
            ensure!(
                queue["source"] == json!(source),
                "Plan {id} needs the current installed assets"
            );
            ids.push(id);
            existing.insert(
                id,
                Plan {
                    queue_sha256: sha(&dir.join("queue.json"))?,
                    dir,
                },
            );
        }
        ensure!(
            !ids.is_empty(),
            "No new compatible recordings selected. No batch created"
        );
        let mut seen = BTreeSet::new();
        let mut recordings = Vec::new();
        for mid in ids {
            ensure!(
                mid != 0 && seen.insert(mid),
                "Missing or repeated match {mid}"
            );
            let demo = replay::Recording::open(home, mid, source.client)?
                .digest()
                .to_string();
            recordings.push(Recording {
                match_id: mid,
                demo,
                existing: existing.remove(&mid),
            });
        }
        let (confirm, client) = match product {
            Product::Engine { confirm } => (confirm, None),
            Product::Client(options) => (false, Some(options)),
        };
        Ok(Selection {
            schema: if client.is_some() { 2 } else { 1 },
            source: source.clone(),
            producer_sha256: producer.to_owned(),
            profile: profile_digest(),
            per_zone: self.per_zone.unwrap_or(1),
            study_part: self.study_part,
            confirm,
            client,
            encounters: self.encounters.unwrap_or(Encounters::All),
            recordings,
        })
    }

    fn run(self, home: &Path, product: Product) -> Result<()> {
        ensure!(
            self.resume || !self.out.exists(),
            "Use a new folder or --resume"
        );
        let (game, source) = install::identity()?;
        let root = game.parent().context("Missing game root")?;
        let client_mode = matches!(product, Product::Client(_));
        if client_mode {
            check_client_output(&self.out, root)?;
        }
        super::compatible(root)?.check()?;
        let producer = sha(&std::env::current_exe()?)?;
        let path = self.out.join("batch.json");
        if !self.resume {
            let input = self.select(home, &source, &producer, product)?;
            ensure!(
                install::identity()?.1 == source,
                "Game changed during selection"
            );
            let stage = tempfile::tempdir_in(batch_parent(&self.out))?;
            let file = stage.path().join("batch.json");
            write(&file, &input)?;
            if client_mode {
                write(
                    &stage.path().join("inputs.json"),
                    &json!({"sha256":sha(&file)?}),
                )?;
            }
            fs::rename(stage.path(), &self.out)?;
        }
        let lock = fs::File::open(&path)?;
        FileExt::try_lock_exclusive(&lock).context("This batch is already running")?;
        let mut bytes = Vec::new();
        (&lock).read_to_end(&mut bytes)?;
        let input: Selection = serde_json::from_slice(&bytes)?;
        ensure!(
            input.schema == if client_mode { 2 } else { 1 }
                && input.client.is_some() == client_mode
                && (!client_mode || !input.confirm)
                && !input.recordings.is_empty()
                && (input.study_part.is_none()
                    || input.recordings.iter().all(|r| r.existing.is_none()))
                && (1..=32).contains(&input.per_zone)
                && source == input.source
                && input.producer_sha256 == producer
                && input.profile == profile_digest(),
            "Batch needs its original game and renderer"
        );
        if let Some(options) = &input.client {
            use sha2::{Digest, Sha256};
            let digest = format!("{:x}", Sha256::digest(&bytes));
            ensure!(
                read::<Value>(&self.out.join("inputs.json"))? == json!({"sha256":digest}),
                "Batch inputs changed"
            );
            return options.capture(home, &game, &self.out, &input, &digest);
        }
        let mut runs = Vec::new();
        let mut stats = Stats::default();
        let mut matches = BTreeSet::new();
        for job in &input.recordings {
            let mid = job.match_id;
            ensure!(mid > 0 && matches.insert(mid), "Repeated or zero match");
            let run = job
                .render(home, &self.out, &input, &mut stats)
                .with_context(|| {
                    format!("Match {mid}. Resume this batch after resolving the error")
                })?;
            runs.push(run);
        }
        ensure!(
            install::identity()?.1 == source,
            "Game changed during capture"
        );
        let review = json!({"schema":1,"reviewed_sizes":[320,640],"runs":runs});
        let summary = json!({"schema":1,"status":"review_required","labels_produced":0,"confirmation_requested":input.confirm,"masks":stats,"matches":matches,"source":source,
            "note":"Counts cover visible mask instances in all captured frames, including held frames. They are not approved samples."});
        persist(&self.out.join("review-template.json"), &review)?;
        persist(&self.out.join("summary.json"), &summary)?;
        println!(
            "{}",
            json!({"batch":self.out,"stills":stats.frames,"holds":stats.held,"mask_classes":stats.classes.len(),"labels_produced":0})
        );
        Ok(())
    }
}

struct Planned {
    demo: replay::Recording,
    root: PathBuf,
    plan: PathBuf,
    queue: Value,
    queue_hash: String,
}

impl Recording {
    fn plan(&self, home: &Path, out: &Path, input: &Selection) -> Result<Planned> {
        let mid = self.match_id;
        let demo = replay::Recording::open(home, mid, input.source.client)?;
        ensure!(demo.digest() == self.demo, "Recording changed");
        let root = out.join(mid.to_string());
        fs::create_dir_all(&root)?;
        let plan = if let Some(existing) = &self.existing {
            ensure!(
                sha(&existing.dir.join("queue.json"))? == existing.queue_sha256,
                "Provided camera queue changed"
            );
            existing.dir.clone()
        } else {
            let dir = root.join("plan");
            if !dir.exists() {
                fights::study(
                    home,
                    mid,
                    &dir,
                    Clock::Aligned(Participants::PairAndEligibleBystanders),
                    None,
                    StudyMode::Offline {
                        per_zone: input.per_zone,
                        encounters: input.encounters,
                        study_part: input.study_part,
                    },
                )?;
            }
            dir
        };
        let queue = review::engine_queue(&plan)?;
        let queue_hash = sha(&plan.join("queue.json"))?;
        ensure!(
            queue["match_id"] == mid
                && queue["demo"] == self.demo
                && queue["source"] == json!(input.source),
            "Study identity changed"
        );
        if self.existing.is_none() {
            ensure!(
                queue["per_zone"] == input.per_zone,
                "Study zone budget changed"
            );
            let study: Value = read(&plan.join("study.json"))?;
            let set = study
                .get("encounters")
                .map(|v| serde_json::from_value::<Encounters>(v.clone()))
                .transpose()?
                .unwrap_or_default();
            ensure!(set == input.encounters, "Study targets changed");
            ensure!(
                study.get("study_part") == input.study_part.map(|part| json!(part)).as_ref(),
                "Study part changed"
            );
        }
        persist(
            &root.join("planned.json"),
            &json!({"sha256":queue_hash,"study":queue["study_sha256"]}),
        )?;
        Ok(Planned {
            demo,
            root,
            plan,
            queue,
            queue_hash,
        })
    }

    fn render(
        &self,
        home: &Path,
        out: &Path,
        input: &Selection,
        stats: &mut Stats,
    ) -> Result<Value> {
        let mid = self.match_id;
        let Planned {
            demo,
            root,
            plan,
            queue,
            queue_hash,
        } = self.plan(home, out, input)?;
        let dir = root.join("stills");
        if !dir.exists() {
            Options {
                plan,
                out: dir.clone(),
                width: 2560,
                rows: Vec::new(),
                individual: false,
                confirm: input.confirm,
            }
            .run(home)?;
        }
        let file = dir.join("render.json");
        let digest = sha(&file)?;
        let report: Value = read(&file)?;
        ensure!(
            report["schema"] == 1
                && report["status"] == "native_review_only"
                && report["active_play"] == true
                && report["labels_produced"] == 0
                && report["capture_size"] == json!([2560, 1440])
                && report["profile"] == input.profile
                && report["confirmation_requested"] == input.confirm
                && report["producer_sha256"] == input.producer_sha256
                && report["match_id"] == mid
                && report["demo"] == self.demo
                && report["source"] == queue["source"]
                && report["queue_sha256"] == queue_hash
                && report["study_sha256"] == queue["study_sha256"],
            "Stale render"
        );
        let frames = report["frames"].as_array().context("Missing renders")?;
        let rows = queue["rows"]
            .as_array()
            .context("Missing camera selection")?;
        ensure!(
            !frames.is_empty() && frames.len() == rows.len(),
            "Partial render"
        );
        for (i, (frame, view)) in frames.iter().zip(rows).enumerate() {
            ensure!(
                frame["row"] == i
                    && frame["view"] == *view
                    && frame["confirmation"].is_object() == input.confirm,
                "Camera changed"
            );
            stats.observe(mid, &dir, i, frame)?;
        }
        demo.check()?;
        ensure!(
            digest == sha(&file)?,
            "Manifest changed during verification"
        );
        persist(
            &root.join("completed.json"),
            &json!({"sha256":digest,"frames":frames.len()}),
        )?;
        Ok(
            json!({"render":format!("{mid}/stills/render.json"),"sha256":digest,"split":"train","accepted":[],"ordinary_ivy":[]}),
        )
    }
}

impl Stats {
    fn observe(&mut self, mid: u32, dir: &Path, i: usize, frame: &Value) -> Result<()> {
        let name = format!("view-{i:04}");
        ensure!(
            frame["image"] == format!("{name}.png")
                && frame["mask"] == format!("{name}.ids.png")
                && frame["color_mask"] == format!("{name}.rgb-ids.png"),
            "Mismatched filenames"
        );
        for (ext, hash) in [
            ("png", &frame["image_sha256"]),
            ("ids.png", &frame["mask_sha256"]),
            ("rgb-ids.png", &frame["color_mask_sha256"]),
            ("320.png", &frame["review_views"]["320"]),
            ("640.png", &frame["review_views"]["640"]),
        ] {
            let file = dir.join(format!("{name}.{ext}"));
            ensure!(*hash == sha(&file)?, "Frame changed at {}", file.display());
        }
        self.frames += 1;
        let reasons = frame["holds"].as_array().context("Missing hold check")?;
        self.held += usize::from(!reasons.is_empty());
        for reason in reasons {
            *self
                .reasons
                .entry(reason.as_str().context("Expected hold reason")?.to_owned())
                .or_default() += 1;
        }
        let mut seen = BTreeSet::new();
        for actor in frame["actors"].as_array().context("Missing actors")? {
            if actor["pixels"].as_u64().context("Missing pixel count")? == 0 {
                continue;
            }
            if let Some(class) = actor["class"].as_str() {
                let item = self.classes.entry(class.to_owned()).or_default();
                item.instances += 1;
                item.images += usize::from(seen.insert(class));
                item.matches.insert(mid);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn client_batches_stay_outside_the_game_before_creation_and_on_resume() -> Result<()> {
        let root = tempfile::tempdir()?;
        let game = root.path().join("game");
        let sibling = root.path().join("game-results");
        fs::create_dir_all(game.join("citadel"))?;
        fs::create_dir(&sibling)?;
        for out in [
            game.clone(),
            game.join("citadel"),
            game.join("new"),
            sibling.join("../game/citadel/new"),
        ] {
            assert!(
                check_client_output(&out, &game).is_err(),
                "{}",
                out.display()
            );
        }
        check_client_output(&sibling, &game)?;
        check_client_output(&game.join("../game-results/new"), &game)?;
        assert!(!game.join("new").exists() && !sibling.join("new").exists());
        Ok(())
    }

    #[test]
    fn client_batches_follow_existing_directory_aliases_before_checking() -> Result<()> {
        let root = tempfile::tempdir()?;
        let game = root.path().join("game");
        let alias = root.path().join("alias");
        fs::create_dir(&game)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&game, &alias)?;
        #[cfg(windows)]
        {
            let junction = std::process::Command::new("cmd.exe")
                .current_dir(root.path())
                .args(["/D", "/C", "mklink", "/J", "alias", "game"])
                .output()?;
            ensure!(
                junction.status.success(),
                "Junction setup failed: {junction:?}"
            );
        }
        assert_eq!(alias.canonicalize()?, game.canonicalize()?);
        assert!(check_client_output(&alias, &game).is_err());
        assert!(check_client_output(&alias.join("new"), &game).is_err());
        Ok(())
    }

    #[test]
    fn client_batch_requires_one_input_and_locks_options_on_resume() {
        let parse = |args: &str| {
            crate::Args::try_parse_from(
                ["replaylab", "client-batch", "out"]
                    .into_iter()
                    .chain(args.split_whitespace()),
            )
        };
        for args in [
            "--matches 45,46 --no-spectator-glow",
            "--download 1 --max-lookups 2 --limit 3 --encounters neutrals",
            "--plan one --plan two --limit 1",
            "--plan one --views 0,10",
            "--plan one --varied",
            "--matches 45,46 --varied --limit 4 --no-spectator-glow",
            "--matches 45 --study-part 2/4 --varied --limit 2",
            "--download 1 --study-part 3/8",
            "--download 1 --varied",
            "--resume",
        ] {
            assert!(parse(args).is_ok(), "{args}");
        }
        for args in [
            "",
            "--matches 45 --download 1",
            "--resume --download 2",
            "--resume --no-spectator-glow",
            "--resume --limit 3",
            "--resume --views 0",
            "--resume --varied",
            "--resume --study-part 1/4",
            "--plan one --study-part 3/4",
            "--matches 45 --study-part 3/2",
            "--plan one --varied --views 0,10",
            "--plan one --limit 0",
            "--plan one --views 0,1 --limit 2",
            "--plan one --confirm",
            "--matches 45 --views 0",
            "--download 1 --views 0",
            "--plan one --hero 25",
        ] {
            assert!(parse(args).is_err(), "{args}");
        }
    }

    #[test]
    fn only_a_fresh_download_can_contact_the_recording_service() {
        let parse = |args: &[&str]| {
            crate::Args::try_parse_from(
                ["replaylab", "engine-batch", "out"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
        };
        for args in [
            "--resume",
            "--matches 100,200",
            "--plan foo --plan bar",
            "--plan foo --confirm",
            "--matches 100 --confirm",
            "--matches 100 --study-part 1/2 --confirm",
            "--download 1 --study-part 2/2",
            "--download 2 --max-lookups 6",
            "--download 2 --fill-from sample --group-goal 2",
        ] {
            assert!(
                parse(&args.split_whitespace().collect::<Vec<_>>()).is_ok(),
                "{args}"
            );
        }
        for args in [
            "",
            "--download 0",
            "--matches 8 --download 2",
            "--resume --download 1",
            "--resume --per-zone 2",
            "--resume --study-part 1/4",
            "--plan foo --study-part 2/2",
            "--download 1 --study-part 1/1",
            "--resume --confirm",
            "--matches 5 --varied",
            "--matches 5 --per-zone 33",
            "--plan foo --max-lookups 12",
            "--resume --hero 5",
            "--matches 1 --image-goal 2",
        ] {
            assert!(
                parse(&args.split_whitespace().collect::<Vec<_>>()).is_err(),
                "{args}"
            );
        }
    }
    #[test]
    fn a_restart_refuses_different_inputs_and_preserves_the_original() -> Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("planned.json");
        let first = json!({"sha256":"aaa"});
        persist(&file, &first)?;
        persist(&file, &first)?;
        assert!(persist(&file, &json!({"sha256":"bbb"})).is_err());
        assert_eq!(read::<Value>(&file)?, first);
        Ok(())
    }
    #[test]
    fn coverage_counts_images_and_groups_and_detects_changed_review_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        for ext in ["png", "ids.png", "rgb-ids.png", "320.png", "640.png"] {
            fs::write(dir.join(format!("view-0000.{ext}")), b"image")?;
        }
        let hash = sha(&dir.join("view-0000.png"))?;
        let frame = json!({"image":"view-0000.png","color_mask":"view-0000.rgb-ids.png","color_mask_sha256":hash,"mask":"view-0000.ids.png","image_sha256":hash,"mask_sha256":hash,
            "review_views":{"320":hash,"640":hash},"holds":["small"],"actors":[{"pixels":50,"class":"a"},{"pixels":10,"class":"a"},{"pixels":0,"class":"b"}]});
        let mut stats = Stats::default();
        for id in [42, 42, 43] {
            stats.observe(id, dir, 0, &frame)?;
        }
        let a = &stats.classes["a"];
        assert_eq!(
            (
                stats.frames,
                stats.held,
                a.instances,
                a.images,
                a.matches.len(),
                stats.classes.len()
            ),
            (3, 3, 6, 3, 2, 1)
        );
        for ext in ["png", "ids.png", "rgb-ids.png", "320.png", "640.png"] {
            let path = dir.join(format!("view-0000.{ext}"));
            fs::write(&path, b"wrong")?;
            assert!(stats.observe(42, dir, 0, &frame).is_err());
            fs::write(&path, b"image")?;
        }
        Ok(())
    }
}
