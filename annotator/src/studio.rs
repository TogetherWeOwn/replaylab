use crate::{data, gui, library::*, platform};
use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(
    name = "studio",
    about = "Manage local ReplayLab recordings and review clean frames"
)]
struct Cli {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    #[command(hide = true)]
    EventProof {
        dir: PathBuf,
        key: String,
    },
    Export {
        folder: PathBuf,
        output: PathBuf,
    },
    Browse {
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    Download {
        #[arg(required = true)]
        items: Vec<u32>,
        #[arg(long, default_value = "installed")]
        build: String,
        #[arg(long, default_value_t = 48)]
        budget_gib: u32,
    },
    #[command(hide = true)]
    CollectCount {
        count: usize,
        #[arg(long, default_value = "installed")]
        build: String,
        #[arg(long, default_value_t = 48)]
        budget_gib: u32,
    },
    States {
        #[arg(long)]
        preset: Option<String>,
        /// Filter the catalogue by display name or stable key.
        #[arg(long, conflicts_with = "preset")]
        search: Option<String>,
        #[arg(long, default_value_t = 6965)]
        client: u64,
        #[arg(long, default_value_t = 27678042)]
        build: u64,
    },
    Coverage {
        folder: PathBuf,
        #[command(flatten)]
        goals: crate::coverage::Goals,
    },
    Collect(crate::coverage::Collect),
    /// List the recording folders waiting for review, in match order.
    Reviews {
        folder: PathBuf,
    },
    Player(crate::player::Player),
    Gui(crate::desktop::Launch),
    Plan {
        profile: PathBuf,
    },
    Run {
        profile: PathBuf,
        output: PathBuf,
        #[arg(long)]
        no_previews: bool,
    },
    Filter {
        source: PathBuf,
        output: PathBuf,
        #[arg(required = true)]
        names: Vec<String>,
        #[arg(long)]
        no_previews: bool,
    },
    Verify {
        dataset: PathBuf,
        /// Recheck native ID masks and repeated depth captures in the original job folder.
        #[arg(long)]
        masks: bool,
        /// Require a specific hero to have been hidden in an original draw.
        #[arg(long, requires = "masks")]
        require_hidden: Option<String>,
    },
    #[command(alias = "preview")]
    Previews {
        dataset: PathBuf,
    },
    Expand {
        profile: PathBuf,
        job: PathBuf,
    },
    Entities,
    Local,
    Inspect {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    Init {
        profile: PathBuf,
        matches: Vec<u32>,
        /// Start with a preset from the states command.
        #[arg(long, conflicts_with = "classes")]
        preset: Option<String>,
        /// Select exact class or state keys.
        #[arg(long, value_delimiter = ',')]
        classes: Vec<String>,
        /// Omit specific keys from the starting selection.
        #[arg(long, value_delimiter = ',')]
        exclude: Vec<String>,
        /// Permit public replay downloads in collect. Does not fetch anything during init.
        #[arg(long)]
        download: bool,
        /// Maximum stored replay library size. Does not include generated training frames.
        #[arg(long, default_value_t=48, value_parser=clap::value_parser!(u32).range(1..))]
        budget_gib: u32,
        /// Free space to keep on the output and library drives.
        #[arg(long, default_value_t=5, value_parser=clap::value_parser!(u32).range(1..))]
        reserve_gib: u32,
    },
    Annotate {
        folder: Option<PathBuf>,
    },
    /// Connect to Ultralytics using the key saved by the Windows Platform panel.
    #[command(subcommand)]
    Cloud(crate::cloud_cli::Command),
    Platform {
        folder: PathBuf,
        zip: PathBuf,
    },
    Builds,
    SaveBuild,
    Classes {
        #[arg(long, default_value = "installed")]
        build: String,
    },
    Import {
        #[arg(required = true)]
        items: Vec<PathBuf>,
        #[arg(long, default_value = "installed")]
        build: String,
        #[arg(long, default_value_t = 48)]
        budget_gib: u32,
    },
}

pub fn defaults(matches: &[u32]) -> Value {
    json!({"matches":matches,"files":[],"build":"installed","download":false,"budget_gib":48,
        "classes":["*"],"encounters":"all","max_views":8,"study_stride":1,"share_scene":true,
        "min_gap":64,"start":0,"stop":u32::MAX,"size":640,"validation":[],"test":[],
        "views":{},"plans":{},"reserve_gib":5})
}

pub type Entity = (String, String, bool);
pub fn entities() -> &'static [Entity] {
    static ROWS: std::sync::LazyLock<Vec<Entity>> = std::sync::LazyLock::new(|| {
        let measured: std::collections::BTreeSet<String> =
            serde_json::from_value(crate::targets::contract()["measured"].clone())
                .expect("packaged measured classes");
        let extra: Value = serde_json::from_str(include_str!("../../studio/extra-classes.json"))
            .expect("packaged objectives");
        let mut rows: Vec<_> = data::catalogue()
            .expect("packaged entity catalogue")
            .into_iter()
            .map(|c| {
                let name = extra[&c.key].as_str().unwrap_or(&c.name);
                let name = crate::targets::label(&c.key, name);
                let auto = measured.contains(&c.key);
                (c.key, name, auto)
            })
            .collect();
        rows.sort_by_key(|r| !r.2);
        rows
    });
    &ROWS
}

fn builds(root: &Path) -> Result<()> {
    let profiles = profiles()?;
    let mut found = false;
    let mut show = |origin: &str, info: Result<Value>, key: Option<u64>| -> Result<()> {
        let info = info?;
        let build = info["build"].as_u64().context("Missing build")?;
        let client = info["client"].as_u64().context("Missing client")?;
        ensure!(
            client > 0 && key.is_none_or(|k| k == build),
            "Wrong manifest identity"
        );
        let supported = if profiles.contains(&(build, client)) {
            "capture profile available"
        } else {
            "no capture profile"
        };
        println!("{origin} Steam build {build} client {client} {supported}");
        found = true;
        Ok(())
    };
    if let Err(e) = show(
        "Installed",
        json_output(native(root, "installed")?.arg("doctor")),
        None,
    ) {
        eprintln!("Installed game unavailable. {e}");
    }
    let dir = root.join("Studio/builds");
    if dir.try_exists()? {
        let mut builds = Vec::new();
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if let Ok(key) = path.file_name().unwrap().to_string_lossy().parse::<u64>()
                && path.join("manifest.json").is_file()
            {
                builds.push((key, path));
            }
        }
        builds.sort_unstable();
        for (key, path) in builds.into_iter().rev() {
            let info = read(&path.join("manifest.json")).map(|v| v["source"].clone());
            if let Err(e) = show("Saved", info, Some(key)) {
                eprintln!("Saved build {key} unavailable. {e}");
            }
        }
    }
    ensure!(found, "No installed or saved game found");
    Ok(())
}

pub fn import(root: &Path, build: &str, items: &[PathBuf], budget: u32) -> Result<Vec<u32>> {
    if items.is_empty() {
        return Ok(vec![]);
    }
    let source = crate::archive::doctor(root, build)?.1;
    let mut known = local(root)?;
    let mut ids = Vec::new();
    for path in items {
        ensure!(
            source["client"] == header(path)?,
            "Replay needs a different client"
        );
        let digest = sha(path)?;
        if !known.iter().any(|r| r.sha256 == digest) {
            ensure!(
                native(root, build)?
                    .arg("import-replay")
                    .arg(path.canonicalize()?)
                    .arg("--budget-gib")
                    .arg(budget.to_string())
                    .status()?
                    .success(),
                "Import failed"
            );
            known = local(root)?;
        }
        ids.push(
            known
                .iter()
                .find(|r| r.sha256 == digest)
                .context("Replay did not enter the library")?
                .match_id,
        );
    }
    Ok(ids)
}

pub fn download(items: &[u32], build: &str, budget_gib: u32) -> Result<Vec<Recording>> {
    ensure!(
        !items.is_empty() && items.iter().all(|id| *id > 0) && budget_gib > 0,
        "Invalid match or budget"
    );
    let root = home()?;
    let known = local(&root)?;
    let pending = items
        .iter()
        .copied()
        .filter(|id| !known.iter().any(|r| r.match_id == *id))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    for ids in pending.chunks(100) {
        let names = ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        crate::batch::run(native(&root, build)?.args([
            "fetch",
            "--ids",
            &names,
            "--npcs",
            "--count",
            &ids.len().to_string(),
            "--max-lookups",
            &ids.len().to_string(),
            "--budget-gib",
            &budget_gib.to_string(),
        ]))?;
    }
    let records = local(&root)?;
    ensure!(
        items
            .iter()
            .all(|id| records.iter().any(|r| r.match_id == *id)),
        "Not downloaded or incompatible"
    );
    Ok(records)
}

pub fn run(args: &[OsString]) -> Result<()> {
    let mut args = args.to_vec();
    if args.first().is_some_and(|s| s == "collect")
        && args
            .get(1)
            .is_some_and(|s| s.to_string_lossy().parse::<usize>().is_ok())
        && args
            .get(2)
            .is_none_or(|s| s.to_string_lossy().starts_with("--"))
    {
        args[0] = "collect-count".into();
    }
    let cli = Cli::parse_from(std::iter::once(OsString::from("studio")).chain(args));
    match cli.action {
        Action::EventProof { dir, key } => {
            println!("{}", json!(crate::measurement::verify(&dir, &key)?))
        }
        Action::Export { folder, output } => println!(
            "Exported {} accepted frames",
            data::Project::open(&folder)?.export(&output)?
        ),
        Action::Browse { limit } => {
            for (id, duration) in crate::coverage::browse(limit)? {
                println!("{id} {duration} seconds");
            }
        }
        Action::Download {
            items,
            build,
            budget_gib,
        } => {
            download(&items, &build, budget_gib)?;
            println!("Available {items:?}");
        }
        Action::CollectCount {
            count,
            build,
            budget_gib,
        } => {
            ensure!(
                (1..=100).contains(&count) && budget_gib > 0,
                "Choose 1 to 100 matches and a positive budget"
            );
            let root = home()?;
            let before = local(&root)?;
            crate::batch::run(native(&root, &build)?.args([
                "fetch",
                "--count",
                &count.to_string(),
                "--npcs",
                "--budget-gib",
                &budget_gib.to_string(),
                "--max-lookups",
                &(count * 12).min(500).to_string(),
            ]))?;
            let mut ids = local(&root)?
                .into_iter()
                .filter(|r| !before.iter().any(|old| old.match_id == r.match_id))
                .map(|r| r.match_id)
                .collect::<Vec<_>>();
            ids.sort_unstable();
            println!("Downloaded {ids:?}");
            ensure!(
                ids.len() >= count,
                "Requested count unavailable in the public feed"
            );
        }

        Action::States {
            preset,
            search,
            client,
            build,
        } => {
            let mut result = crate::targets::describe(preset.as_deref(), client, build)?;
            if let Some(query) = search {
                result = json!(crate::targets::search(&query)?);
            }
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        Action::Coverage { folder, goals } => println!(
            "{}",
            serde_json::to_string_pretty(&crate::coverage::report(&folder, None, &goals)?)?
        ),
        Action::Reviews { folder } => println!(
            "{}",
            serde_json::to_string_pretty(&crate::coverage::review_folders(&folder)?)?
        ),
        Action::Collect(action) => {
            let state = action.run()?;
            println!("{}", serde_json::to_string_pretty(&state)?);
            if action.continuous && state["reason"] != "paused" {
                ensure!(
                    state["reason"] == "complete",
                    "Collection incomplete ({})",
                    state["reason"]
                );
            }
        }
        Action::Player(request) => request.render()?,
        Action::Gui(launch) => launch.open()?,
        Action::Plan { profile } => {
            crate::batch::execute(&profile, None, false)?;
        }
        Action::Run {
            profile,
            output,
            no_previews,
        } => {
            println!(
                "{}",
                crate::batch::execute(&profile, Some(&output), !no_previews)?.display()
            );
        }
        Action::Filter {
            source,
            output,
            names,
            no_previews,
        } => {
            ensure!(
                !crate::coverage::has_pending(&source)?,
                "Finish pending recording reviews before filtering"
            );
            crate::dataset::filter(&data::dataset(&source), &output, &names, !no_previews)?;
        }
        Action::Verify {
            dataset,
            masks,
            require_hidden,
        } => {
            let mut result = crate::ledger::inspect(&dataset, false)?;
            if masks {
                result["masks"] = crate::mask_check::verify(&dataset, require_hidden.as_deref())?;
            }
            println!("{result}");
        }
        Action::Previews { dataset } => {
            crate::ledger::inspect(&dataset, true)?;
        }
        Action::Local => {
            for r in local(&home()?)? {
                println!(
                    "{} client {} {} bytes {:?}",
                    r.match_id, r.client, r.bytes, r.hero_ids
                )
            }
        }
        Action::Inspect { files } => {
            let profiles = profiles()?;
            for path in files {
                let client = header(&path)?;
                let builds = profiles
                    .iter()
                    .filter(|(_, v)| *v == u64::from(client))
                    .map(|(b, _)| b.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                println!(
                    "{} client {client} known Steam build profiles {}",
                    path.display(),
                    if builds.is_empty() { "none" } else { &builds }
                );
            }
        }
        Action::Expand { profile, job } => {
            println!("{}", crate::ledger::expand(&profile, &job)?.display())
        }
        Action::Entities => {
            for (key, name, auto) in entities() {
                println!(
                    "{key} / {name} / {}",
                    if *auto { "automatic" } else { "review" }
                );
            }
        }
        Action::Init {
            profile,
            matches,
            preset,
            classes,
            exclude,
            download,
            budget_gib,
            reserve_gib,
        } => {
            let mut value = defaults(&matches);
            if preset.is_some() || !classes.is_empty() || !exclude.is_empty() {
                let mut keys = match preset {
                    Some(name) => crate::targets::preset(&name)?,
                    None if classes.is_empty() => crate::batch::selection(&["*".into()])?.requested,
                    None => crate::batch::selection(&classes)?.requested,
                };
                for key in exclude {
                    let index = keys
                        .iter()
                        .position(|k| k == &key)
                        .with_context(|| format!("Cannot exclude an unselected class {key}"))?;
                    keys.remove(index);
                }
                ensure!(!keys.is_empty(), "Select at least one class");
                value["classes"] = json!(keys);
            }
            value["download"] = json!(download);
            value["budget_gib"] = json!(budget_gib);
            value["reserve_gib"] = json!(reserve_gib);
            save(&profile, &value)?;
        }
        Action::Annotate { folder } => gui::gui(folder)?,
        Action::Cloud(action) => println!("{}", action.run()?),
        Action::Platform { folder, zip } => println!(
            "Packaged {} images for Ultralytics Platform.",
            platform::package(&folder, &zip)?
        ),
        Action::Builds => builds(&home()?)?,
        Action::SaveBuild => println!(
            "Verified saved bytes {}",
            crate::archive::archive(&home()?)?
        ),
        Action::Classes { build } => {
            let roster = json_output(native(&home()?, &build)?.args(["roster", "--targets"]))?;
            let base: Vec<String> =
                serde_json::from_str(include_str!("../../studio/classes.json"))?;
            ensure!(
                roster["order"] == json!(base)
                    && base.iter().all(|k| roster["names"][k].is_string()),
                "Class catalogue changed"
            );
            for (key, name, _) in entities().iter().filter(|r| r.2) {
                println!("{key} {}", roster["names"][key].as_str().unwrap_or(name));
            }
        }
        Action::Import {
            items,
            build,
            budget_gib,
        } => println!(
            "Available {:?}",
            import(&home()?, &build, &items, budget_gib)?
        ),
    }
    Ok(())
}

#[test]
fn init_offline_profile_and_explicit_public_collection() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let profile = dir.path().join("small.json");
    let args = [
        "init".into(),
        profile.clone().into_os_string(),
        "--preset".into(),
        "shootable-small-with-souls".into(),
        "--download".into(),
        "--exclude".into(),
        "hero_6".into(),
    ];
    run(&args)?;
    assert!(run(&args).is_err());
    let saved = read(&profile)?;
    assert_eq!(saved["download"], true);
    let keys: Vec<String> = serde_json::from_value(saved["classes"].clone())?;
    assert!(
        !keys
            .iter()
            .any(|key| key == "hero_6" || crate::targets::large(key))
    );
    assert!(keys.iter().any(|key| key == "soul_ready"));
    assert!(keys.iter().any(|key| key == "deadhead"));
    assert!(
        keys.iter()
            .any(|key| key == "net_ccitadel_priest_slidetrap")
    );
    let cmd = [
        "studio",
        "collect",
        "small.json",
        "job",
        "--continuous",
        "--until-covered",
        "--discover",
        "20",
    ];
    assert!(Cli::try_parse_from(cmd).is_ok());
    for name in ["--max-pages", "--max-downloads"] {
        assert!(Cli::try_parse_from(cmd.into_iter().chain([name, "10"])).is_err());
    }
    let file = dir.path().join("local.json");
    run(&[
        "init".into(),
        file.clone().into_os_string(),
        "160831735".into(),
        "--classes".into(),
        "trooper_medic_sapphire,trooper_ranged_sapphire".into(),
    ])?;
    let local = read(&file)?;
    assert_eq!(local["download"], false);
    assert_eq!(local["matches"], json!([160831735]));
    assert_eq!(
        local["classes"],
        json!(["trooper_medic_sapphire", "trooper_ranged_sapphire"])
    );
    Ok(())
}
