use anyhow::{Context, Result, ensure};
use std::path::Path;
mod data;
mod events;
#[path = "../../src/transient.rs"]
mod transient;
mod gui;
mod platform;
mod cloud;
mod cloud_gui;
mod platform_http;
mod studio;
mod library;
mod archive;
mod batch;
mod player;
mod desktop;
mod dataset;
mod ledger;
mod coverage;
mod targets;
#[path = "../../src/preview.rs"]
mod preview;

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
                    if f.confirmed { "confirmed" } else { "pending" },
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
