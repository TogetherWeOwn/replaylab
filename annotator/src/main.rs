use anyhow::{Context, Result, ensure};
use std::path::Path;
mod data;
mod events;
mod measurement;
// Reuse the engine's exact depth decoder without linking the capture runtime.
#[cfg(test)]
mod install {
    pub(crate) use crate::library::sha;
}
mod archive;
mod batch;
#[path = "../../src/client_depth.rs"]
mod client_depth;
mod cloud;
mod cloud_cli;
mod cloud_gui;
mod coverage;
mod dataset;
mod desktop;
mod gui;
mod ledger;
mod library;
mod mask_check;
mod platform;
mod platform_http;
mod player;
#[path = "../../src/preview.rs"]
mod preview;
#[path = "../../src/replay_types.rs"]
mod replay_types;
mod studio;
mod targets;
#[path = "../../src/transient.rs"]
mod transient;

fn main() -> Result<()> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [cmd, rest @ ..] if cmd == "studio" => studio::run(rest),
        [] => gui::gui(None),
        [cmd] if cmd == "classes" => {
            for c in data::catalogue()? {
                println!("{}\t{}\t{}", c.key, c.name, c.group)
            }
            Ok(())
        }
        [folder] => gui::gui(Some(folder.into())),
        [cmd, folder] if cmd == "inspect" || cmd == "suggest" => {
            let mut p = data::Project::open(Path::new(folder))?;
            for i in 0..p.frames.len() {
                p.current = i;
                if cmd == "suggest" {
                    p.suggest()?;
                }
                let f = &p.frames[i];
                println!(
                    "{} {} {} {} boxes {} {}",
                    i + 1,
                    f.path.display(),
                    f.split,
                    f.boxes
                        .iter()
                        .filter(|b| p.selected.contains(&b.key))
                        .count(),
                    match f.decision() {
                        data::Decision::Confirmed => "confirmed",
                        data::Decision::Excluded => "excluded",
                        data::Decision::Pending => "pending",
                    },
                    events::review_hint(&f.path)?.unwrap_or_default()
                );
            }
            if cmd == "suggest" {
                p.current = 0;
                p.save()?;
            }
            Ok(())
        }
        [cmd, folder, out] if cmd == "platform" => {
            println!(
                "Packaged {} images for Ultralytics Platform.",
                platform::package(Path::new(folder), Path::new(out))?
            );
            Ok(())
        }
        [cmd, folder, out] if cmd == "export" => {
            let p = data::Project::open(Path::new(folder))?;
            println!("Exported {} confirmed frames", p.export(Path::new(out))?);
            Ok(())
        }
        _ => anyhow::bail!(
            "Expected a folder, classes, inspect FOLDER, suggest FOLDER, export FOLDER OUTPUT or platform DATASET FILE.zip"
        ),
    }
}
