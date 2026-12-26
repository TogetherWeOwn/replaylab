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
    States {
        #[arg(long)]
        preset: Option<String>,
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

pub fn entities() -> Result<Vec<(String, String, bool)>> {
    let mut keys: Vec<String> = serde_json::from_str(include_str!("../../studio/classes.json"))?;
    let extra: Value = serde_json::from_str(include_str!("../../studio/extra-classes.json"))?;
    let catalog = data::catalogue()?;
    let mut rows = Vec::new();
    for c in &catalog {
        if extra.get(&c.key).is_some() {
            keys.push(c.key.clone());
        }
    }
    for key in keys {
        let c = catalog
            .iter()
            .find(|c| c.key == key)
            .context("Unknown entity")?;
        rows.push((key, extra[&c.key].as_str().unwrap_or(&c.name).into(), true));
    }
    for c in catalog {
        if !rows.iter().any(|(key, _, _)| key == &c.key) {
            rows.push((c.key, c.name, false));
        }
    }
    Ok(rows)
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
    let cli =
        Cli::parse_from(std::iter::once(OsString::from("studio")).chain(args.iter().cloned()));
    match cli.action {
        Action::States {
            preset,
            client,
            build,
        } => println!(
            "{}",
            serde_json::to_string_pretty(&crate::targets::describe(
                preset.as_deref(),
                client,
                build
            )?)?
        ),
        Action::Coverage { folder, goals } => println!(
            "{}",
            serde_json::to_string_pretty(&crate::coverage::report(&folder, None, &goals)?)?
        ),
        Action::Collect(action) => println!("{}", serde_json::to_string_pretty(&action.run()?)?),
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
        } => crate::dataset::filter(&source, &output, &names, !no_previews)?,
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
            for (key, name, auto) in entities()? {
                println!(
                    "{key} / {name} / {}",
                    if auto { "automatic" } else { "review" }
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
            for (key, name, _) in entities()?.into_iter().filter(|r| r.2) {
                println!("{key} {}", roster["names"][&key].as_str().unwrap_or(&name));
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
