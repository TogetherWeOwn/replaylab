use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs,
    path::{Path, PathBuf},
};
mod capture;
mod dataset;
mod geo;
mod install;
mod plan;
mod replay;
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
    Doctor,
    Filter {
        classes: PathBuf,
        #[arg(long, value_delimiter = ',')]
        exclude: Vec<u32>,
    },
    Capture(capture::Capture),
    Pairs {
        frames: PathBuf,
        clean: PathBuf,
        out: PathBuf,
    },
    Export {
        manifest: PathBuf,
        out: PathBuf,
        #[arg(long, default_value_t = 640)]
        size: u32,
        /// Diagnostic export with a single 'hero' class. Original identities stay in the audit.
        #[arg(long)]
        pool_heroes: bool,
    },
    Plan {
        index: PathBuf,
        out: PathBuf,
        #[arg(long)]
        hero: Option<u32>,
        #[arg(long, default_value_t = 2)]
        fly: u32,
    },
    Index {
        input: PathBuf,
        out: PathBuf,
        #[arg(long, value_delimiter = ',')]
        ticks: Vec<u32>,
        #[arg(long, default_value_t = 640)]
        stride: u32,
    },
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
fn home() -> Result<PathBuf> {
    if let Some(h) = std::env::var_os("REPLAYLAB_HOME") {
        return Ok(h.into());
    }
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").context("Set REPLAYLAB_HOME")?)
            .join("ReplayLab"),
    )
}
fn main() -> Result<()> {
    let cmd = Args::parse().command;
    let dir = home()?;
    match cmd {
        Action::Index {
            input,
            out,
            ticks,
            stride,
        } => replay::run(&input, &out, ticks, stride, install::identity()?.1.client)?,
        Action::Plan {
            index,
            out,
            hero,
            fly,
        } => plan::run(&dir, &index, &out, hero, fly)?,
        Action::Pairs { frames, clean, out } => dataset::pairs(&frames, &clean, &out)?,
        Action::Export {
            manifest,
            out,
            size,
            pool_heroes,
        } => dataset::export(&manifest, &out, size, pool_heroes)?,
        Action::Capture(c) => capture::capture(c)?,
        Action::Filter { classes, exclude } => println!(
            "{}",
            serde_json::to_string(&dataset::filter(&classes, &exclude)?)?
        ),
        Action::Doctor => {
            let (g, s) = install::identity()?;
            println!(
                "Game {}\nCache {}\n{}",
                g.display(),
                dir.display(),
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
