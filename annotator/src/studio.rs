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
    Player(crate::player::Player),
    Gui {
        #[arg(long)]
        profile: Option<PathBuf>,
        #[arg(long)]
        dataset: Option<PathBuf>,
    },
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
    },
    Annotate {
        folder: Option<PathBuf>,
    },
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
            ensure!(
                items.iter().all(|id| *id > 0) && budget_gib > 0,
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
                crate::batch::run(native(&root, &build)?.args([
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
        Action::Gui { profile, dataset } => crate::desktop::open(profile, dataset)?,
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
        } => crate::dataset::filter(&data::dataset(&source), &output, &names, !no_previews)?,
        Action::Verify { dataset } => println!(
            "{}",
            crate::dataset::verify(&data::dataset(&dataset), false)?
        ),
        Action::Previews { dataset } => {
            crate::dataset::verify(&data::dataset(&dataset), true)?;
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
        Action::Init { profile, matches } => save(&profile, &defaults(&matches))?,
        Action::Annotate { folder } => gui::gui(folder)?,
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
