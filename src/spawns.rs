//! Evidence about static neutral spawns in the installed map, never a pixel label.
use crate::*;
use anyhow::Context;
use std::collections::{BTreeMap as Map, BTreeSet as Set};

#[derive(Default, Serialize)]
pub(crate) struct MapSpawns {
    map_sha256: String,
    entity_files: Map<String, String>,
    entries: usize,
    by_definition: Map<String, usize>,
    by_visual_class: Map<String, usize>,
    pub no_static_spawn: Set<String>,
    scope: &'static str,
}

fn field<'a>(block: &'a str, key: &str) -> Result<&'a str> {
    let mut matches = block.lines().filter_map(|line| {
        let (k, v) = line.trim().split_once(char::is_whitespace)?;
        (k == key).then_some(v.trim())
    });
    let text = matches
        .next()
        .with_context(|| format!("Missing spawn field {key}"))?;
    ensure!(matches.next().is_none(), "Duplicate spawn field {key}");
    let value = text
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .context("Invalid spawn value")?;
    ensure!(!value.is_empty() && !value.contains('"'), "Invalid {key}");
    Ok(value)
}

impl MapSpawns {
    fn parse(&mut self, data: &str, ids: &mut Set<String>, classes: &Set<String>) -> Result<()> {
        for b in data.split("====").filter(|s| {
            s.contains("info_neutral_trooper_spawn")
                || s.lines()
                    .any(|l| l.split_whitespace().next() == Some("NeutralSubclass"))
        }) {
            ensure!(
                field(b, "classname")? == "info_neutral_trooper_spawn"
                    && field(b, "teamnumber")? == "4",
                "Unexpected neutral spawn type"
            );
            let name = field(b, "NeutralSubclass")?;
            let role = npc::identification(name, 4)
                .with_context(|| format!("Unknown neutral spawn {name}"))?;
            let class = npc::visual(&role);
            ensure!(
                classes.contains(class) && ids.insert(field(b, "hammerUniqueId")?.to_owned()),
                "Unmapped or repeated neutral spawn"
            );
            self.entries += 1;
            *self.by_definition.entry(name.to_string()).or_default() += 1;
            *self.by_visual_class.entry(class.to_string()).or_default() += 1;
        }
        Ok(())
    }

    fn finish(&mut self, classes: &Set<String>) -> Result<()> {
        ensure!(self.entries > 0, "No neutral spawn evidence");
        self.no_static_spawn = classes
            .iter()
            .filter(|k| k.starts_with("neutral_") && !self.by_visual_class.contains_key(*k))
            .cloned()
            .collect();
        Ok(())
    }
}

pub(crate) fn scan(home: &Path, registry: &npc::Catalog) -> Result<MapSpawns> {
    let (game, source) = install::identity()?;
    ensure!(
        source == registry.source,
        "Wrong recording build for map scan"
    );
    let classes = registry.visual_classes();
    let mut out = MapSpawns {
        map_sha256: source
            .hashes
            .get("maps/dl_midtown.vpk")
            .context("Missing map digest")?
            .clone(),
        scope: "Static neutral spawn entries only. Runtime actors and alternate maps may differ. No classes removed.",
        ..MapSpawns::default()
    };
    let tmp = tempfile::Builder::new()
        .prefix("spawn-check-")
        .tempdir_in(home)?;
    install::extract(
        &install::vrf()?,
        &game,
        "maps/dl_midtown.vpk",
        "maps/dl_midtown/entities/*.vents_c",
        tmp.path(),
        false,
    )?;
    let path = tmp.path().join("maps/dl_midtown/entities");
    let mut ids = Set::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let file = entry.path();
        ensure!(
            entry.file_type()?.is_file() && file.extension().is_some_and(|ext| ext == "vents"),
            "Unexpected entity output"
        );
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("Invalid map filename"))?;
        ensure!(
            out.entity_files
                .insert(name, install::sha(&file)?)
                .is_none(),
            "Repeated map file"
        );
        out.parse(&fs::read_to_string(file)?, &mut ids, &classes)?;
    }
    ensure!(
        out.entity_files.contains_key("default_ents.vents") && source == install::identity()?.1,
        "Map missing or changed during spawn scan"
    );
    out.finish(&classes)?;
    Ok(out)
}

#[test]
fn distinguishes_static_types_and_does_not_infer_summons_or_dynamic_rats() -> Result<()> {
    let classes: Set<String> = [
        "neutral_bookmoth",
        "neutral_library_watcher",
        "neutral_dock_creature",
        "rat",
        "summon_bishop",
        "guardian_amber",
    ]
    .map(String::from)
    .into();
    let mut m = MapSpawns::default();
    ensure!(m.finish(&classes).is_err());
    let mut ids = Set::new();
    let s = "====18====\nNeutralSubclass \"neutral_library_weak\"\nteamnumber \"4\"\nclassname \"info_neutral_trooper_spawn\"\nhammerUniqueId \"22:81\"\n";
    m.parse(s, &mut ids, &classes)?;
    for invalid in [
        s.to_owned(),
        s.replace("22:81", "t").replace("weak", "new"),
        s.replace("22:81", "u").replace("\"4\"", "\"3\""),
        s.replace("22:81", "v").replace("teamnumber", "other"),
        format!("{s}NeutralSubclass \"neutral_library_normal\"\n"),
    ] {
        ensure!(m.parse(&invalid, &mut ids, &classes).is_err());
    }
    m.parse(
        &s.replace("22:81", "22:82").replace("weak", "normal"),
        &mut ids,
        &classes,
    )?;
    m.finish(&classes)?;
    ensure!(
        m.entries == 2
            && m.by_visual_class.len() == 2
            && m.no_static_spawn == Set::from(["neutral_dock_creature".into()])
    );
    Ok(())
}
