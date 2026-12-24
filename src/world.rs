use crate::{content, install, package};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

const PACKAGES: [&str; 3] = [
    "citadel/maps/dl_midtown.vpk",
    "citadel/pak01_dir.vpk",
    "core/pak01_dir.vpk",
];

#[derive(Deserialize)]
struct Row {
    package: String,
    #[serde(flatten)]
    entry: package::Entry,
    resource: Option<Links>,
}

#[derive(Deserialize)]
struct Links {
    references: Vec<String>,
}

#[derive(Serialize)]
struct Resource {
    package: &'static str,
    #[serde(flatten)]
    entry: package::Entry,
    references: BTreeSet<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

#[derive(Default, Serialize)]
struct World {
    files: BTreeMap<String, Resource>,
    unresolved: BTreeSet<String>,
    shadowed: BTreeSet<String>,
    bytes: u64,
    sha256_files: Option<String>,
}

fn select(rows: impl Iterator<Item = Result<Row>>) -> Result<World> {
    let mut available = BTreeMap::new();
    let mut pending = BTreeSet::new();
    for row in rows {
        let row = row?;
        let Some(rank) = PACKAGES.iter().position(|p| *p == row.package) else {
            continue;
        };
        let Some(links) = row.resource else { continue };
        let name = row.entry.path.to_ascii_lowercase();
        if rank == 0 {
            pending.insert(name.clone());
        }
        let record = Resource {
            package: PACKAGES[rank],
            entry: row.entry,
            references: links
                .references
                .into_iter()
                .map(|s| format!("{}_c", s.replace('\\', "/").to_ascii_lowercase()))
                .collect(),
            sha256: None,
        };
        let slot = available.entry(name.clone()).or_insert_with(BTreeMap::new);
        ensure!(
            slot.insert(rank, record).is_none(),
            "Duplicate resource {name} in {}",
            row.package
        );
    }
    ensure!(!pending.is_empty(), "No compiled Midtown resources");
    let mut world = World::default();
    while let Some(key) = pending.pop_first() {
        if world.files.contains_key(&key) || world.unresolved.contains(&key) {
            continue;
        }
        let Some(mut sources) = available.remove(&key) else {
            world.unresolved.insert(key);
            continue;
        };
        let (_, file) = sources.pop_first().context("Missing resource")?;
        if !sources.is_empty() {
            world.shadowed.insert(key.clone());
        }
        pending.extend(file.references.iter().cloned());
        world.bytes += u64::from(file.entry.size) + u64::from(file.entry.preload);
        world.files.insert(key, file);
    }
    Ok(world)
}

fn verify(world: &mut World, root: &Path) -> Result<()> {
    let mut opened = BTreeMap::new();
    let mut digest = Sha256::new();
    let mut bytes = Vec::new();
    for (name, resource) in &mut world.files {
        let file = &resource.entry;
        let index = root.join(resource.package);
        bytes.clear();
        for (path, offset, len) in [
            (index.clone(), file.preload_offset, u64::from(file.preload)),
            (
                package::part(&index, file.archive)?,
                file.offset,
                u64::from(file.size),
            ),
        ] {
            if len == 0 {
                continue;
            }
            let stream = match opened.entry(path) {
                std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::btree_map::Entry::Vacant(e) => {
                    let f = File::open(e.key())?;
                    e.insert(f)
                }
            };
            content::copy_from(stream, offset, len, &mut bytes)
                .with_context(|| format!("Read {name}"))?;
        }
        ensure!(
            crc32fast::hash(&bytes) == file.crc32,
            "CRC mismatch for {name}"
        );
        let hash = Sha256::digest(&bytes);
        digest.update(name.as_bytes());
        digest.update([0]);
        digest.update(hash);
        resource.sha256 = Some(format!("{hash:x}"));
    }
    world.sha256_files = Some(format!("{:x}", digest.finalize()));
    Ok(())
}

fn read_world(index: &content::Index) -> Result<World> {
    let path = index.dir.join("entries.jsonl");
    let lines = BufReader::new(File::open(&path)?).lines();
    let world = select(lines.map(|line| Ok(serde_json::from_str(&line?)?)))?;
    for name in [
        "maps/dl_midtown.vmap_c",
        "maps/dl_midtown/world.vrman_c",
        "maps/dl_midtown/world.vwrld_c",
        "maps/dl_midtown/world_visibility.vvis_c",
    ] {
        ensure!(
            world
                .files
                .get(name)
                .is_some_and(|r| r.package == PACKAGES[0]),
            "Missing Midtown input {name}"
        );
    }
    ensure!(
        install::sha(&path)? == index.summary.ledger_sha256,
        "Package ledger changed"
    );
    Ok(world)
}

impl World {
    fn same_assets(&self, other: &Self) -> bool {
        self.unresolved == other.unresolved
            && self.shadowed == other.shadowed
            && self.files.len() == other.files.len()
            && self.files.iter().all(|(name, a)| {
                other.files.get(name).is_some_and(|b| {
                    a.package == b.package
                        && a.entry.path == b.entry.path
                        && a.entry.size == b.entry.size
                        && a.entry.preload == b.entry.preload
                        && a.entry.crc32 == b.entry.crc32
                        && a.references == b.references
                })
            })
    }
}

pub(crate) fn same_map(
    home: &Path,
    game: &Path,
    before: &install::Source,
    after: &install::Source,
) -> Result<bool> {
    let new = content::prepare(home, game, after, false)?;
    let old = content::prepared(home, before)?;
    if !old.index.same_search_paths(&new) {
        return Ok(false);
    }
    let previous = read_world(&old.index)?;
    let current = read_world(&new)?;
    Ok(previous.same_assets(&current))
}

pub(crate) fn write(study: &install::Study<'_>, out: &Path) -> Result<()> {
    ensure!(!out.exists(), "Choose a new world report");
    let active;
    let (index, root) = match &study.origin {
        install::Origin::Installed(game) => {
            active = content::prepare(study.home, game, &study.source, false)?;
            (&active, Some(game.parent().context("Missing game root")?))
        }
        install::Origin::Prepared(saved) => (&saved.inventory.index, None),
    };
    let mut world = read_world(index)?;
    if let Some(root) = root {
        verify(&mut world, root)?;
    }
    let report = serde_json::json!({
        "schema":1,"source":study.source,"ledger":index.summary.ledger_sha256,
        "package_order":PACKAGES,"verified_payloads":root.is_some(),"world":world,
        "scope":"Compiled Midtown entries and explicit resource references only. Dynamic paths and final pixels are unverified."
    });
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut tmp, &report)?;
    tmp.as_file().sync_all()?;
    study.check()?;
    tmp.persist_noclobber(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(pkg: usize, name: &str, links: &[&str]) -> Result<Row> {
        Ok(Row {
            package: PACKAGES[pkg].to_string(),
            entry: package::Entry {
                path: format!("{name}_c"),
                crc32: 0,
                archive: 0x7fff,
                offset: 0,
                size: 0,
                preload: 0,
                preload_offset: 0,
            },
            resource: Some(Links {
                references: links.iter().map(|s| s.to_string()).collect(),
            }),
        })
    }

    #[test]
    fn include_unlinked_map_entries_and_resolve_cycles_in_mount_order() -> Result<()> {
        let w = select(
            [
                row(2, "tex", &["wrong"]),
                row(0, "world", &["Tex", "missing"]),
                row(0, "cubemap", &[]),
                row(1, "tex", &["world"]),
                row(1, "unused", &["unused_ref"]),
            ]
            .into_iter(),
        )?;
        assert_eq!(w.files.len(), 3);
        assert!(w.files.contains_key("cubemap_c"));
        assert_eq!(w.files["tex_c"].package, PACKAGES[1]);
        assert_eq!(w.shadowed, BTreeSet::from(["tex_c".to_string()]));
        assert_eq!(w.unresolved, BTreeSet::from(["missing_c".to_string()]));
        Ok(())
    }

    #[test]
    fn only_a_change_to_a_mounted_dependency_invalidates_geometry() -> Result<()> {
        let scene = || {
            select(
                [
                    row(0, "world", &["material", "fallback"]),
                    row(1, "material", &["texture"]),
                    row(2, "texture", &[]),
                ]
                .into_iter(),
            )
        };
        let before = scene()?;
        let mut shifted = scene()?;
        let texture = shifted.files.get_mut("texture_c").unwrap();
        texture.entry.archive = 2;
        texture.entry.offset = 88;
        assert!(before.same_assets(&shifted));
        shifted.files.get_mut("texture_c").unwrap().entry.crc32 = 1;
        assert!(!before.same_assets(&shifted));
        let changed = select(
            [
                row(0, "world", &["material", "fallback"]),
                row(1, "material", &["texture"]),
                row(2, "texture", &[]),
                row(1, "fallback", &[]),
            ]
            .into_iter(),
        )?;
        assert!(!before.same_assets(&changed));
        let mut priority = scene()?;
        priority.files.get_mut("texture_c").unwrap().package = PACKAGES[1];
        assert!(!before.same_assets(&priority));
        let mut link = scene()?;
        link.files.get_mut("material_c").unwrap().references.clear();
        assert!(!before.same_assets(&link));
        Ok(())
    }

    #[test]
    fn reject_ambiguous_names_and_corrupt_embedded_payloads() -> Result<()> {
        assert!(select([row(0, "a", &[]), row(0, "A", &[])].into_iter()).is_err());
        assert!(select([row(1, "a", &[])].into_iter()).is_err());
        let mut w = select([row(0, "x", &[])].into_iter())?;
        let root = tempfile::tempdir()?;
        let file = root.path().join(PACKAGES[0]);
        std::fs::create_dir_all(file.parent().unwrap())?;
        std::fs::write(&file, b"a-b")?;
        let entry = &mut w.files.get_mut("x_c").unwrap().entry;
        entry.preload = 1;
        entry.offset = 2;
        entry.size = 1;
        entry.crc32 = crc32fast::hash(b"ab");
        verify(&mut w, root.path())?;
        assert_eq!(
            w.files["x_c"].sha256,
            Some(format!("{:x}", Sha256::digest(b"ab")))
        );
        std::fs::write(&file, b"a-c")?;
        assert!(verify(&mut w, root.path()).is_err());
        std::fs::write(&file, b"a-")?;
        assert!(verify(&mut w, root.path()).is_err());
        Ok(())
    }
}
