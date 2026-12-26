use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs,
    path::{Path, PathBuf},
};
mod animation;
mod assets;
mod capture;
mod chain;
mod client_depth;
mod client_glass;
mod client_labels;
mod client_pairs;
mod client_receipt;
mod collect;
mod content;
mod dataset;
mod engine;
mod engine_pairs;
mod event_mask;
mod fetch;
mod geo;
mod graphs;
mod ingest;
mod install;
mod inventory;
mod keyframes;
mod locations;
mod npc;
mod offline;
mod orb_shell;
mod package;
mod plan;
mod playback;
mod pose;
mod preview;
mod proof;
mod propose;
mod quality;
mod readout;
mod recipe;
mod render_filter;
mod replay;
mod replay_types;
mod resource;
mod review;
mod rig;
mod roster;
mod screen;
mod sequence;
mod shape;
mod slots;
mod spawns;
mod transient;
mod viewport;
mod world;
fn write(p: &Path, v: &impl Serialize) -> Result<()> {
    fs::write(p, serde_json::to_vec_pretty(v)?)?;
    Ok(())
}
fn read<T: DeserializeOwned>(p: &Path) -> Result<T> {
    Ok(serde_json::from_reader(std::io::BufReader::new(
        fs::File::open(p)?,
    ))?)
}
#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Check the recording, installed client and planned views without rendering any frames.
    CheckCapture(offline::Request),
    #[command(hide = true)]
    RendererCheckWorker,
    /// Render a verified local replay to a new review folder.
    ReplayFrame(offline::CaptureJob),
    #[command(hide = true)]
    RenderFrameWorker,
    #[command(hide = true)]
    SceneWorker {
        folder: PathBuf,
        begin: usize,
        end: usize,
    },
    #[command(hide = true)]
    PracticeWorker,
    /// Trace active heroes and recorded aim from a verified local match.
    HeroTrack {
        match_id: u32,
        /// New JSON Lines file. Includes match boundaries and the recording digest.
        out: PathBuf,
        /// Sample every N replay ticks. One includes every eligible tick.
        #[arg(long, default_value_t = std::num::NonZeroU32::MIN)]
        stride: std::num::NonZeroU32,
        /// First tick in each stride, from zero to stride minus one.
        #[arg(long, default_value_t = 0)]
        offset: u32,
    },
    /// Count or capture native spectator views. Defaults to one sample per second per living hero.
    HeroBatch(offline::HeroBatch),
    #[command(hide = true)]
    HeroWorker,
    /// Plot hero movement with recorded aim or measured spectator cameras.
    HeroHeatmap(offline::HeroHeatmap),
    /// Record and review a verified local six-on-six practice match.
    #[command(subcommand)]
    Practice(offline::PracticeCommand),
    /// Place measured spectator angles behind the matching hero in a local practice replay.
    PracticeCameras(offline::PracticeCameras),
    /// Plan verified recordings, render HUD-free encounters and prepare an empty review.
    EngineBatch(engine::batch::Batch),
    /// Capture verified public recordings in the installed replay client for visual review.
    ClientBatch(engine::batch::ClientBatch),
    /// Capture isolated transient events for manual Studio review.
    EventBatch(engine::batch::EventBatch),
    /// Render selected HUD-free stills and depth masks with the installed engine components.
    EngineRender(engine::Options),
    /// Verify a measured client replay image and prepare both sizes for visual review.
    ClientReview {
        /// Directory produced with --measure from replay-frame or practice render.
        capture: PathBuf,
        /// New folder for the review images and the measured instance mask.
        out: PathBuf,
        /// Original match folder for a local practice recording.
        #[arg(long)]
        practice: Option<PathBuf>,
        #[command(flatten)]
        labels: client_pairs::LabelOptions,
    },
    /// Publish the approved client images and labels at 320 and 640.
    ClientPairs {
        /// Reviewed list of client.json files with hashes and splits.
        review: PathBuf,
        /// New destination for both datasets.
        out: PathBuf,
        /// Separate previews with boxes.
        #[arg(long)]
        preview: bool,
        #[command(flatten)]
        labels: client_pairs::LabelOptions,
    },
    /// Export verified, visually reviewed native stills at both training sizes.
    EnginePairs {
        /// Selection tied to the exact render manifests and both review sizes.
        review: PathBuf,
        /// New parent directory for both datasets.
        out: PathBuf,
        /// Accept only frames reproduced exactly with individual actor omissions.
        #[arg(long)]
        require_confirmation: bool,
        /// Draw class-colored box overlays in a separate folder at each size.
        #[arg(long, visible_alias = "previews")]
        preview: bool,
    },
    /// List an installed model's clips or measure one clip at an explicit time in seconds.
    Model {
        /// A 16 digit hexadecimal resource ID from a motion report or actor manifest.
        id: String,
        #[arg(long, requires = "seconds")]
        clip: Option<String>,
        #[arg(long, requires = "clip")]
        seconds: Option<f32>,
        /// Select exported full-detail mesh indices with the 16 digit replay mask.
        #[arg(long)]
        mask: Option<String>,
    },
    /// Prepare local model, material and animation data for the training roster.
    Actors,
    /// Read multiple actors and ticks from one verified demo in a single pass.
    MotionBatch {
        plan: PathBuf,
        out: PathBuf,
        /// Read only this sealed generation in the ReplayLab home, without querying Steam.
        #[arg(long, value_name = "GENERATION")]
        prepared: Option<install::Generation>,
        /// Measure supported clip poses and their selected meshes in glTF coordinates.
        #[arg(long)]
        measure: bool,
        /// Trace standard replay breakables at each camera tick. Requires map sightlines in the plan.
        #[arg(long, requires = "measure")]
        check_breakables: bool,
        /// Test the last enabled pose of neutral creatures that stayed still on every subsequent tick.
        #[arg(long, requires = "measure")]
        verify_idle: bool,
        /// Check whether all posed mesh bounds lie behind the camera or beyond one inset edge.
        #[arg(long, requires = "measure")]
        check_frustum: bool,
    },
    /// Save a recorded actor's animation inputs and the matching game resources.
    Motion {
        match_id: u32,
        entity: u32,
        serial: u32,
        out: PathBuf,
        #[arg(long, required=true, value_delimiter=',',num_args=1..)]
        ticks: Vec<u32>,
        /// Read only this sealed generation in the ReplayLab home, without querying Steam.
        #[arg(long, value_name = "GENERATION")]
        prepared: Option<install::Generation>,
        /// Measure supported clip poses and their selected meshes in glTF coordinates.
        #[arg(long)]
        measure: bool,
    },
    /// Inventory the local installation and trace packaged resources without starting the game.
    Content {
        /// Reread and check every payload even if the cached inventory is current.
        #[arg(long)]
        verify: bool,
    },
    /// List recorded hero and NPC damage for offline research.
    Combat {
        match_id: u32,
        out: PathBuf,
        /// Use the same sealed generation as a saved offline plan.
        #[arg(long, value_name = "GENERATION")]
        prepared: Option<install::Generation>,
    },
    /// Find actors missed by the first camera check in a saved study with bystanders.
    FightReview {
        study: PathBuf,
        out: PathBuf,
    },
    /// Explain missing and uncertain visibility in a motion report with breakable checks.
    ViewAudit {
        motion: PathBuf,
        out: PathBuf,
        /// Find alternate angles at the same tick using the matching fight study.
        #[arg(long)]
        study: Option<PathBuf>,
    },
    /// Select a balanced, numeric free-camera queue from a saved fight study.
    FightQueue(plan::fights::review::queue::Options),
    /// Resolve compiled Midtown files and verify their bytes on the installed build.
    World {
        /// New JSON file for the resource inventory.
        out: PathBuf,
        /// Trace references from a saved generation without opening the game files.
        #[arg(long, value_name = "GENERATION")]
        prepared: Option<install::Generation>,
    },
    /// Prepare assets and plan HUD-free replay views, including alternate angles. No game input.
    OfflinePlan {
        /// Verified match in the local library.
        match_id: u32,
        /// New folder for the study, camera queue and visibility audit.
        out: PathBuf,
        /// Use a sealed generation without Steam or repairs.
        #[arg(long, value_name = "GENERATION")]
        prepared: Option<install::Generation>,
        /// Choose target families. Neutral and trooper exchanges require a returning hit.
        #[arg(long, value_enum, default_value = "neutrals")]
        encounters: replay::combat::Encounters,
        /// Maximum encounters per screen zone, including the four edges.
        #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u8).range(1..=32))]
        per_zone: u8,
        /// Check every Mth candidate tick starting at N. Keep all its camera angles.
        #[arg(long, value_name = "N/M")]
        study_part: Option<plan::fights::StudyPart>,
    },
    /// Find and measure both participants in neutral counterattacks from one verified demo.
    FightStudy {
        match_id: u32,
        /// A new output directory for the evidence and numerical results.
        out: PathBuf,
        /// Read only this sealed generation in the ReplayLab home, without querying Steam.
        #[arg(long, value_name = "GENERATION")]
        prepared: Option<install::Generation>,
        /// Sample this many ticks before each counterattack, no earlier than the hero's shot.
        #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u32).range(0..=128))]
        lead_ticks: u32,
        /// Use the counterattack or one tick earlier when both recorded poses agree on that tick.
        #[arg(long, conflicts_with = "lead_ticks")]
        align_poses: bool,
        /// Measure eligible bystanders, including edge candidates, in every camera at their tick.
        #[arg(long, requires = "align_poses", conflicts_with = "lead_ticks")]
        with_bystanders: bool,
        /// Check for a byte-identical trooper or neutral animation on the preceding tick.
        #[arg(long, requires = "with_bystanders")]
        verify_repeats: bool,
        /// Trace standard breakables and use remaining front samples when selecting cameras.
        #[arg(long, requires = "with_bystanders")]
        check_breakables: bool,
    },
    /// Find offline free-camera views of neutral counterattacks.
    Fights {
        /// Re-evaluate only an existing offline poses-MATCH.json against the same saved inputs.
        #[arg(long, num_args=2, value_names=["BUILD","GENERATION"])]
        reference: Vec<u64>,
        index: PathBuf,
        pairs: PathBuf,
        out: PathBuf,
    },
    /// Combine compatible entity inventories into a catalogue without recording or player data.
    CompileTypes {
        out: PathBuf,
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Show selectable replay types and states, including non-drawable records.
    ReplayTypes {
        #[arg(long)]
        search: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List declared replay types, observed states, and evidence of bullet damage.
    EntityIndex {
        match_id: u32,
        out: PathBuf,
    },
    /// Display the installed game, data directory and extractor.
    Doctor {
        /// Check installed engine components without loading the game.
        #[arg(long)]
        engine: bool,
    },
    /// Hold complete low-support training scenes and preserve fixed evaluation.
    Screen(screen::Screen),
    /// Print the currently released hero IDs and display names.
    Roster {
        /// Include small units and print the stable joint training order.
        #[arg(long)]
        targets: bool,
    },
    /// Initialize the local hero order using a previous classes.json. Never renumber.
    PinClasses {
        seed: PathBuf,
    },
    /// Download and index recent completed public replays into the local library.
    Fetch(fetch::Fetch),
    /// Copy and verify a local, uncompressed .dem in the replay library offline.
    ImportReplay {
        file: PathBuf,
        /// Match a saved build-<build>-<generation> instead of the installed game.
        #[arg(long)]
        prepared: Option<install::Generation>,
        /// Storage ceiling for the managed library. Existing files stay untouched.
        #[arg(long, default_value_t = 12, value_parser = clap::value_parser!(u32).range(1..))]
        budget_gib: u32,
    },
    /// Rank unused recordings by training gaps and create a bounded review queue.
    Collect(collect::Collect),
    Filter {
        classes: PathBuf,
        #[arg(long, value_delimiter = ',')]
        exclude: Vec<u32>,
    },
    Capture(capture::Capture),
    /// Read exact clocks from the game console. Optionally propose/verify a fly step.
    Readout(readout::Readout),
    /// Verify a local sheet of raw console pairs, scene margins and photographs.
    VerifyFrames(proof::VerifyFrames),
    /// Create a resumable plan for a confirmed, paused replay. Never sends input.
    Sequence(sequence::Sequence),
    /// Request the next capture or submit a local image for the specified step.
    Next(sequence::Next),
    /// Import observations from a collection into separate pending folders.
    Ingest(ingest::Ingest),
    /// Suggest a hero box for review from a matching later background.
    Propose(propose::Propose),
    /// Choose other ticks for clean comparison at the same camera pose.
    Controls(plan::controls::Controls),
    /// Check recognition from actual box pixels without labels or map context.
    Lineup(quality::lineup::Lineup),
    /// Redraw whole frames without seeing the approved boxes and compare annotations.
    Remeasure(quality::remeasure::Remeasure),
    /// Find repeated-looking scenes and box crops across train and validation.
    Similar(quality::similar::Similar),
    /// Require explicit whole-frame review of verified fly captures.
    Review(review::Review),
    /// Recheck past decisions against the original recordings and current map.
    Recheck(review::recheck::Recheck),
    Pairs {
        frames: PathBuf,
        clean: PathBuf,
        out: PathBuf,
    },
    /// Verify a dataset written by this version and print coverage JSON.
    Stats {
        dataset: PathBuf,
        #[arg(long, default_value_t = 0)]
        min_train_images: usize,
        #[arg(long, default_value_t = 0)]
        min_train_groups: usize,
        /// Reject anything other than a reviewed, clock-verified replay.
        #[arg(long)]
        require_clock_proof: bool,
        /// Verify each frame against active play in the original library replay.
        #[arg(long)]
        require_active_play: bool,
    },
    Export {
        manifest: PathBuf,
        /// Treat the first argument as an ordered JSON list of manifests. Paths are relative to that list.
        #[arg(long)]
        manifest_list: bool,
        out: PathBuf,
        #[arg(long, default_value_t = 640)]
        size: u32,
        /// Diagnostic export with a single 'hero' class. Original identities stay in the audit.
        #[arg(long)]
        pool_heroes: bool,
        #[command(flatten)]
        report: quality::Options,
    },
    /// Rank clean free-camera review opportunities for specific classes or coverage gaps.
    Scout(plan::scout::Scout),
    /// Study orb timing and Deadhead states. This command produces no labels.
    Events(plan::events::Events),
    /// Re-index witnessed launch pairs that a fixed replay sampling interval can miss.
    OrbIndex(plan::events::orb_index::OrbIndex),
    /// Compare the last five projected positions in a verified event capture.
    EventMotion(plan::events::motion::Motion),
    /// Check fixed NPC locations using independent same-build replays.
    Locations(locations::Locations),
    Plan {
        index: PathBuf,
        out: PathBuf,
        #[arg(long)]
        hero: Option<u32>,
        /// Filter an index built with --npcs to one team or neutral class.
        #[arg(long, conflicts_with = "hero")]
        unit: Option<String>,
        #[arg(long, default_value_t = 2)]
        fly: u32,
    },
    Index {
        /// Resolve unit roles from this game's installed definitions for NPC views.
        #[arg(long)]
        npcs: bool,
        /// Match damage and currency messages to recorded orb launches and skulls. No labels.
        #[arg(long)]
        event_evidence: bool,
        input: PathBuf,
        out: PathBuf,
        #[arg(long, value_delimiter = ',')]
        ticks: Vec<u32>,
        #[arg(long, default_value_t = 640)]
        stride: u32,
    },
    /// Check all required files. Refresh changed or damaged game data.
    Prepare {
        #[arg(long)]
        force: bool,
        #[arg(long)]
        extract_only: bool,
    },
    Ray {
        #[arg(allow_hyphen_values = true, num_args = 6)]
        xyz: Vec<f32>,
    },
}
use replaylab::home;
#[test]
fn historical_client_views_require_a_named_generation() {
    for name in ["client-review", "client-pairs"] {
        let parse = |value: &str| {
            Args::try_parse_from(["replaylab", name, "in", "out", "--prepared", value])
        };
        assert!(parse("build-27660441-1798170426416775100").is_ok());
        for v in [
            "current",
            "",
            "build-1-0",
            "build-../old",
            "build-27660441",
            "build-00-2",
        ] {
            assert!(parse(v).is_err());
        }
    }
}

#[test]
fn import_replay_takes_one_local_file_and_a_positive_budget() {
    let parse = |args: &[&str]| {
        Args::try_parse_from(
            ["replaylab", "import-replay"]
                .into_iter()
                .chain(args.iter().copied()),
        )
    };
    assert!(matches!(
        parse(&["renamed match.dem"]).unwrap().command,
        Action::ImportReplay {file, budget_gib: 12, prepared: None} if file == Path::new("renamed match.dem")
    ));
    assert!(matches!(
        parse(&["match.dem", "--budget-gib", "3"]).unwrap().command,
        Action::ImportReplay { budget_gib: 3, .. }
    ));
    assert!(parse(&[]).is_err());
    assert!(parse(&["one.dem", "two.dem"]).is_err());
    assert!(parse(&["match.dem", "--budget-gib", "0"]).is_err());
    assert!(parse(&["match.dem", "--ids", "123"]).is_err());
    assert!(matches!(
        parse(&["match.dem", "--prepared", "build-133-2451"])
            .unwrap()
            .command,
        Action::ImportReplay {
            prepared: Some(_),
            ..
        }
    ));
    for bad in ["../build-13-24", "build-13-0", "build-13", "current"] {
        assert!(parse(&["match.dem", "--prepared", bad]).is_err());
    }
}

#[test]
fn breakable_measurement_requires_a_scene() {
    let parse = |command: &str, opts: &[&str]| {
        Args::try_parse_from(
            ["replaylab", command, "input", "out"]
                .into_iter()
                .chain(opts.iter().copied()),
        )
    };
    for (command, flag) in [
        ("motion-batch", "--measure"),
        ("verify-frames", "--fight-study"),
    ] {
        assert!(parse(command, &["--check-breakables"]).is_err());
        let mut args = vec!["--check-breakables", flag];
        if command == "verify-frames" {
            args.push("study");
        }
        assert!(parse(command, &args).is_ok());
    }
}

#[test]
fn timing_control_needs_a_study_and_a_positive_lag() {
    let parse = |extra: &[&str]| {
        Args::try_parse_from(
            ["replaylab", "verify-frames", "sheet.json", "out"]
                .into_iter()
                .chain(extra.iter().copied()),
        )
    };
    assert!(parse(&["--compare-neutral-lag", "6"]).is_err());
    for lag in ["0", "-1", "1.5", "4294967296"] {
        assert!(parse(&["--fight-study", "run", "--compare-neutral-lag", lag]).is_err());
    }
    assert!(
        matches!(parse(&["--fight-study","run","--compare-neutral-lag","6"]).unwrap().command,
    Action::VerifyFrames(proof::VerifyFrames{compare_neutral_lag:Some(lag),..}) if lag.get()==6)
    );
}

#[test]
fn prepared_studies_require_one_named_generation() {
    let parse = |command: &str, extra: &[&str]| {
        let inputs: &[&str] = if command == "motion" {
            &["123", "76", "625", "output", "--ticks", "8316,8317"]
        } else {
            &["123", "output"]
        };
        Args::try_parse_from(
            ["replaylab", command]
                .into_iter()
                .chain(inputs.iter().copied())
                .chain(extra.iter().copied()),
        )
    };
    let tag = "build-123-1700000000000000000";
    assert!(parse("verify-frames", &["--prepared", tag]).is_ok());
    assert!(parse("verify-frames", &["--prepared", "current"]).is_err());
    assert!(matches!(
        parse(
            "verify-frames",
            &["--fight-study", "run", "--prepared", tag]
        )
        .unwrap()
        .command,
        Action::VerifyFrames(proof::VerifyFrames {
            fight_study: Some(_),
            prepared: Some(_),
            ..
        })
    ));
    assert!(matches!(
        parse(
            "fight-study",
            &["--prepared", tag, "--align-poses", "--with-bystanders"]
        )
        .unwrap()
        .command,
        Action::FightStudy {
            prepared: Some(_),
            align_poses: true,
            with_bystanders: true,
            ..
        }
    ));
    assert!(matches!(
        parse("motion-batch", &["--prepared", tag, "--measure"])
            .unwrap()
            .command,
        Action::MotionBatch {
            prepared: Some(_),
            measure: true,
            ..
        }
    ));
    assert!(matches!(
        parse("motion-batch", &[]).unwrap().command,
        Action::MotionBatch {
            prepared: None,
            verify_idle: false,
            ..
        }
    ));
    assert!(matches!(
        parse(
            "motion-batch",
            &["--measure", "--verify-idle", "--check-breakables"]
        )
        .unwrap()
        .command,
        Action::MotionBatch {
            verify_idle: true,
            check_breakables: true,
            ..
        }
    ));
    assert!(parse("motion-batch", &["--verify-idle"]).is_err());
    assert!(parse("fight-study", &["--verify-idle"]).is_err());
    assert!(parse("motion-batch", &["--check-frustum"]).is_err());
    assert!(parse("motion-batch", &["--measure", "--check-frustum"]).is_ok());
    assert!(matches!(
        parse("motion", &["--prepared", tag, "--measure"]).unwrap().command,
        Action::Motion { prepared: Some(_), measure: true, ticks, .. } if ticks == [8316, 8317]
    ));
    for command in ["fight-study", "motion-batch", "motion"] {
        for bad in [
            "current",
            "build-1",
            "build-1-2-3",
            "build-+1-2",
            "../build-1-2",
            r"build-1-2\other",
        ] {
            assert!(parse(command, &["--prepared", bad]).is_err());
        }
        assert!(parse(command, &["--prepared", tag, "--prepared", tag]).is_err());
    }
}

#[test]
fn fight_study_clocks_are_mutually_exclusive_even_at_zero_lead() {
    let parse = |extra: &[&str]| {
        Args::try_parse_from(
            ["replaylab", "fight-study", "123", "output"]
                .into_iter()
                .chain(extra.iter().copied()),
        )
    };
    assert!(matches!(
        parse(&[]).unwrap().command,
        Action::FightStudy {
            prepared: None,
            lead_ticks: 0,
            align_poses: false,
            with_bystanders: false,
            ..
        }
    ));
    assert!(matches!(
        parse(&["--lead-ticks", "128"]).unwrap().command,
        Action::FightStudy {
            lead_ticks: 128,
            align_poses: false,
            with_bystanders: false,
            ..
        }
    ));
    assert!(matches!(
        parse(&["--align-poses"]).unwrap().command,
        Action::FightStudy {
            align_poses: true,
            with_bystanders: false,
            ..
        }
    ));
    assert!(matches!(
        parse(&["--with-bystanders", "--align-poses"])
            .unwrap()
            .command,
        Action::FightStudy {
            align_poses: true,
            with_bystanders: true,
            ..
        }
    ));
    assert_eq!(
        parse(&["--with-bystanders"]).err().unwrap().kind(),
        clap::error::ErrorKind::MissingRequiredArgument
    );
    assert!(parse(&["--check-breakables"]).is_err());
    assert!(parse(&["--check-breakables", "--align-poses"]).is_err());
    assert!(parse(&["--check-breakables", "--align-poses", "--with-bystanders"]).is_ok());
    assert!(parse(&["--verify-repeats"]).is_err());
    assert!(parse(&["--verify-repeats", "--align-poses"]).is_err());
    assert!(parse(&["--verify-repeats", "--with-bystanders"]).is_err());
    assert!(matches!(
        parse(&["--verify-repeats", "--align-poses", "--with-bystanders"])
            .unwrap()
            .command,
        Action::FightStudy {
            verify_repeats: true,
            ..
        }
    ));
    for lead in ["0", "1", "128"] {
        assert_eq!(
            parse(&["--align-poses", "--with-bystanders", "--lead-ticks", lead])
                .err()
                .unwrap()
                .kind(),
            clap::error::ErrorKind::ArgumentConflict
        );
        assert!(parse(&["--lead-ticks", lead, "--with-bystanders"]).is_err());
    }
    assert_eq!(
        parse(&["--align-poses", "--lead-ticks", "0"])
            .err()
            .unwrap()
            .kind(),
        clap::error::ErrorKind::ArgumentConflict
    );
    assert!(parse(&["--lead-ticks", "129"]).is_err());
}

fn main() -> Result<()> {
    let cmd = Args::parse().command;
    let dir = home()?;
    match cmd {
        Action::Model {
            id,
            clip,
            seconds,
            mask,
        } => rig::inspect(&dir, &id, clip.as_deref().zip(seconds), mask.as_deref())?,
        Action::Actors => rig::run(&dir)?,
        Action::MotionBatch {
            plan,
            out,
            measure,
            prepared,
            check_breakables,
            verify_idle,
            check_frustum,
        } => {
            let mut request: pose::Request = read(&plan)?;
            request.check_breakables |= check_breakables;
            request.verify_idle = verify_idle;
            request.check_frustum = check_frustum;
            pose::report(&dir, request, &out, measure, prepared)?;
        }
        Action::Motion {
            match_id,
            entity,
            serial,
            out,
            ticks,
            measure,
            prepared,
        } => pose::report(
            &dir,
            pose::Request {
                frame: viewport::StudyFrame::Inset,
                match_id,
                neutral_pose_lag: None,
                verify_repeats: false,
                verify_idle: false,
                check_frustum: false,
                cameras: vec![],
                map_sightlines: false,
                check_breakables: false,
                actors: vec![replay::motion::Selection {
                    entity,
                    serial,
                    ticks,
                }],
            },
            &out,
            measure,
            prepared,
        )?,
        Action::Content { verify } => content::run(&dir, verify)?,
        Action::Screen(a) => screen::run(a)?,
        Action::Sequence(a) => sequence::start(&dir, a)?,
        Action::Next(a) => sequence::next(a)?,
        Action::Collect(a) => collect::run(&dir, a)?,
        Action::Fetch(a) => fetch::run(&dir, a)?,
        Action::ImportReplay {
            file,
            budget_gib,
            prepared,
        } => fetch::import_replay(&dir, &file, budget_gib, prepared)?,
        Action::HeroTrack {
            match_id,
            out,
            stride,
            offset,
        } => {
            replay::hero_tracks::write(&dir, match_id, &out, stride, offset)?;
        }
        Action::HeroBatch(a) => a.run(&dir)?,
        Action::HeroWorker => offline::worker(offline::follow_worker)?,
        Action::HeroHeatmap(a) => a.run()?,
        Action::Practice(a) => a.run()?,
        Action::PracticeCameras(a) => a.run()?,
        Action::Index {
            input,
            out,
            ticks,
            stride,
            npcs,
            event_evidence,
        } => {
            let (client, units) = if npcs {
                let reg = npc::Catalog::current(&dir)?;
                (reg.source.client, Some(reg))
            } else {
                (install::identity()?.1.client, None)
            };
            replay::build_index(&input, &out, ticks, stride, client, units, event_evidence)?;
        }
        Action::Locations(a) => locations::run(&dir, a)?,
        Action::Scout(a) => plan::scout::run(&dir, a)?,
        Action::Events(a) => plan::events::run(&dir, a)?,
        Action::OrbIndex(a) => plan::events::orb_index::run(&dir, a)?,
        Action::EventMotion(a) => plan::events::motion::run(&dir, a)?,
        Action::Plan {
            index,
            out,
            hero,
            fly,
            unit,
        } => plan::run(&dir, &index, &out, hero, fly, unit.as_deref())?,
        Action::Pairs { frames, clean, out } => dataset::pairs(&frames, &clean, &out)?,
        Action::Export {
            manifest,
            manifest_list,
            out,
            size,
            pool_heroes,
            mut report,
        } => {
            let mut r = roster::Roster::current(&dir)?;
            r.pin(&dir, None)?;
            report.roster = Some(r);
            let manifest = if manifest_list {
                dataset::expand_list(&manifest, &mut report.add)?
            } else {
                manifest
            };
            dataset::export(&manifest, &out, size, pool_heroes, &report)?
        }
        Action::PinClasses { seed } => {
            let mut roster = roster::Roster::current(&dir)?;
            roster.pin(&dir, Some(&seed))?;
            println!("Pinned {} hero identities", roster.order.len());
        }
        Action::CompileTypes { out, files } => replay::entity_index::compile(&files, &out)?,
        Action::ReplayTypes { search, json } => {
            let find = search.unwrap_or_default().to_ascii_lowercase();
            let hits: Vec<_> = replay_types::catalog()
                .iter()
                .filter(|item| {
                    item.key.contains(&find) || item.name.to_ascii_lowercase().contains(&find)
                })
                .collect();
            if json {
                println!("{}", serde_json::to_string(&hits)?)
            } else {
                for row in hits {
                    println!("{}\t{}\t{}", row.key, row.name, row.class);
                }
            }
        }
        Action::EntityIndex { match_id, out } => replay::entity_index::scan(&dir, match_id, &out)?,
        Action::Roster { targets } => {
            let mut r = roster::Roster::current(&dir)?;
            if targets {
                let catalog = npc::Catalog::training(&dir)?;
                r.units(&dir, &catalog)?;
                r.pin_targets(&dir)?;
            }
            println!("{}", serde_json::to_string_pretty(&r)?);
        }
        Action::Stats {
            dataset,
            min_train_images,
            min_train_groups,
            require_clock_proof,
            require_active_play,
        } => quality::inspect(
            &dataset,
            &quality::Options {
                stats: true,
                preview: false,
                min_train_images,
                min_train_groups,
                roster: None,
                npcs: false,
                add: vec![],
                require_clock_proof,
                require_active_play,
            },
            false,
        )?,
        Action::Review(a) => review::run(&dir, a)?,
        Action::Recheck(a) => review::recheck::run(&dir, a)?,
        Action::Propose(a) => propose::run(&dir, a)?,
        Action::Controls(a) => plan::controls::run(&dir, a)?,
        Action::Lineup(a) => quality::lineup::run(a)?,
        Action::Remeasure(a) => quality::remeasure::run(a)?,
        Action::Similar(a) => quality::similar::run(a)?,
        Action::Capture(c) => capture::capture(c)?,
        Action::Readout(a) => readout::run(a)?,
        Action::VerifyFrames(a) => proof::run(&dir, a)?,
        Action::Ingest(i) => ingest::run(i)?,
        Action::Filter { classes, exclude } => println!(
            "{}",
            serde_json::to_string(&dataset::filter(&classes, &exclude)?)?
        ),
        Action::Combat {
            match_id,
            out,
            prepared,
        } => replay::combat::run(&dir, match_id, &out, prepared)?,
        Action::FightReview { study, out } => plan::fights::review::run(&study, &out)?,
        Action::ViewAudit { motion, out, study } => {
            plan::fights::review::audit::run(&motion, &out, study.as_deref())?
        }
        Action::EngineBatch(batch) => batch.run(&dir)?,
        Action::CheckCapture(request) => request.inspect()?,
        Action::RendererCheckWorker => offline::worker(offline::device_check)?,
        Action::ReplayFrame(job) => job.execute()?,
        Action::PracticeWorker => offline::worker(offline::record_worker)?,
        Action::RenderFrameWorker => offline::worker(offline::render_worker)?,
        Action::SceneWorker { folder, begin, end } => offline::scene_worker(folder, begin, end)?,
        Action::EventBatch(batch) => batch.run(&dir)?,
        Action::ClientBatch(batch) => batch.run(&dir)?,
        Action::EngineRender(options) => options.run(&dir)?,
        Action::ClientReview {
            capture,
            out,
            practice,
            labels,
        } => println!(
            "{}",
            client_pairs::prepare(&dir, &capture, &out, practice.as_deref(), labels)?
        ),
        Action::ClientPairs {
            review,
            out,
            preview,
            labels,
        } => client_pairs::export(&dir, &review, &out, preview, labels)?,
        Action::EnginePairs {
            review,
            out,
            preview,
            require_confirmation,
        } => engine_pairs::run(&dir, &review, &out, preview, require_confirmation)?,
        Action::World { out, prepared } => {
            let study = install::Study::open(&dir, prepared)?;
            world::write(&study, &out)?;
            println!(
                "{}",
                serde_json::json!({"world":out,"client":study.source.client})
            );
        }
        Action::FightQueue(options) => options.run()?,
        Action::OfflinePlan {
            match_id,
            out,
            prepared,
            per_zone,
            encounters,
            study_part,
        } => {
            use plan::fights::{Clock, Participants, StudyMode};
            plan::fights::study(
                &dir,
                match_id,
                &out,
                Clock::Aligned(Participants::PairAndEligibleBystanders),
                prepared,
                StudyMode::Offline {
                    per_zone,
                    encounters,
                    study_part,
                },
            )?;
        }
        Action::FightStudy {
            match_id,
            out,
            prepared,
            lead_ticks,
            align_poses,
            with_bystanders,
            verify_repeats,
            check_breakables,
        } => {
            use plan::fights::{Clock, Participants};
            let clock = if with_bystanders {
                Clock::Aligned(Participants::PairAndEligibleBystanders)
            } else if align_poses {
                Clock::Aligned(Participants::Pair)
            } else {
                Clock::Fixed(lead_ticks)
            };
            plan::fights::study(
                &dir,
                match_id,
                &out,
                clock,
                prepared,
                plan::fights::StudyMode::Standard {
                    verify_repeats,
                    check_breakables,
                },
            )?;
        }
        Action::Fights {
            index,
            pairs,
            out,
            reference,
        } => plan::fights::run(
            &dir,
            &index,
            &pairs,
            &out,
            if reference.is_empty() {
                None
            } else {
                Some(
                    reference
                        .try_into()
                        .map_err(|_| anyhow::anyhow!("Expected two reference values"))?,
                )
            },
        )?,
        Action::Doctor { engine } => {
            let (g, s) = install::identity()?;
            if engine {
                return engine::doctor(&g, &s);
            }
            println!(
                "Game {}\nCache {}\nExtractor {}\n{}",
                g.display(),
                dir.display(),
                install::vrf()?.display(),
                serde_json::to_string_pretty(&s)?
            );
        }
        Action::Prepare {
            force,
            extract_only,
        } => install::build(&dir, force, extract_only)?,
        Action::Ray { xyz } => {
            let s = install::identity()?.1;
            let map = geo::Map::open(&install::active(&dir, &s)?)?;
            ensure!(xyz.len() == 6 && xyz.iter().all(|v| v.is_finite()));
            println!(
                "{}",
                serde_json::to_string(&map.trace(
                    glam::Vec3::from_slice(&xyz),
                    glam::Vec3::from_slice(&xyz[3..])
                ))?
            );
        }
    }
    Ok(())
}

#[test]
fn offline_plan_requires_an_explicit_match_and_bounded_zone_budget() {
    let parse = |args: &[&str]| {
        Args::try_parse_from(
            ["replaylab", "offline-plan", "44", "out"]
                .into_iter()
                .chain(args.iter().copied()),
        )
    };
    assert!(matches!(
        parse(&[]).unwrap().command,
        Action::OfflinePlan {
            per_zone: 1,
            prepared: None,
            ..
        }
    ));
    assert!(matches!(
        parse(&["--prepared", "build-77-1", "--per-zone", "32"])
            .unwrap()
            .command,
        Action::OfflinePlan {
            per_zone: 32,
            prepared: Some(_),
            ..
        }
    ));
    assert!(parse(&["--encounters", "all"]).is_ok());
    assert!(parse(&["--study-part", "2/4", "--encounters", "all"]).is_ok());
    assert!(parse(&["--study-part", "0/2"]).is_err());
    assert!(parse(&["--encounters", "bosses"]).is_err());
    assert!(parse(&["--per-zone", "0"]).is_err());
    assert!(parse(&["--per-zone", "33"]).is_err());
    assert!(parse(&["--prepared", "current"]).is_err());
    assert!(parse(&["--pause-after", "2"]).is_err());
}
