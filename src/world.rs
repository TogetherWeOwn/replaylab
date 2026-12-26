use crate::{content, install, package};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

pub(crate) const PACKAGES: [&str; 3] = [
    "citadel/maps/dl_midtown.vpk",
    "citadel/pak01_dir.vpk",
    "core/pak01_dir.vpk",
];

#[derive(Deserialize)]
pub(crate) struct Row {
    pub package: String,
    #[serde(flatten)]
    pub entry: package::Entry,
    pub resource: Option<Links>,
}

#[derive(Deserialize)]
pub(crate) struct Links {
    pub references: Vec<String>,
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

type Sources = BTreeMap<String, BTreeMap<usize, Resource>>;

fn sources(rows: impl Iterator<Item = Result<Row>>, include_map: bool) -> Result<Sources> {
    let mut available = BTreeMap::new();
    for row in rows {
        let row = row?;
        let Some(rank) = PACKAGES.iter().position(|p| *p == row.package) else {
            continue;
        };
        if rank == 0 && !include_map {
            continue;
        }
        let Some(links) = row.resource else { continue };
        let name = row.entry.path.to_ascii_lowercase();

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
    Ok(available)
}

fn mounted_map(mut available: Sources) -> Result<World> {
    let mut pending = available
        .iter()
        .filter(|(_, r)| r.contains_key(&0))
        .map(|(name, _)| name.clone())
        .collect::<BTreeSet<_>>();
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

fn load(index: &content::Index, include_map: bool) -> Result<Sources> {
    let path = index.dir.join("entries.jsonl");
    let lines = BufReader::new(File::open(&path)?).lines();
    let graph = sources(
        lines.map(|line| Ok(serde_json::from_str(&line?)?)),
        include_map,
    )?;
    ensure!(
        install::sha(&path)? == index.summary.ledger_sha256,
        "Package ledger changed"
    );
    Ok(graph)
}

fn read_world(index: &content::Index) -> Result<World> {
    let world = mounted_map(load(index, true)?)?;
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
    Ok(world)
}

impl Resource {
    fn same_input(&self, other: &Self) -> bool {
        self.package == other.package
            && self.entry.path == other.entry.path
            && self.entry.size == other.entry.size
            && self.entry.preload == other.entry.preload
            && self.entry.crc32 == other.entry.crc32
            && self.references == other.references
    }
}

impl World {
    fn same_assets(&self, other: &Self) -> bool {
        self.unresolved == other.unresolved
            && self.shadowed == other.shadowed
            && self.files.len() == other.files.len()
            && self
                .files
                .iter()
                .all(|(name, a)| other.files.get(name).is_some_and(|b| a.same_input(b)))
    }
}

// An actor export runs without a map mount. Check every possible package
// provider, including shadowed materials, and follow cycles only once.
fn same_model(previous: &Sources, current: &Sources, key: &str) -> bool {
    let mut visited = BTreeSet::new();
    let mut pending = vec![key];
    while let Some(name) = pending.pop() {
        if !visited.insert(name) {
            continue;
        }
        match (previous.get(name), current.get(name)) {
            (None, None) if name != key => continue,
            (Some(old), Some(new)) if old.len() == new.len() => {
                for (rank, a) in old {
                    if !new.get(rank).is_some_and(|b| a.same_input(b)) {
                        return false;
                    }
                    pending.extend(a.references.iter().map(String::as_str));
                }
            }
            _ => return false,
        }
    }
    true
}

pub(crate) fn unchanged_models(
    before: &content::Index,
    after: &content::Index,
    names: &BTreeSet<&String>,
) -> Result<BTreeSet<String>> {
    ensure!(
        before.same_search_paths(after),
        "Resource search paths changed"
    );
    let previous = load(before, false)?;
    let current = load(after, false)?;
    Ok(names
        .iter()
        .copied()
        .filter(|name| {
            same_model(
                &previous,
                &current,
                &format!("{}_c", name.to_ascii_lowercase()),
            )
        })
        .cloned()
        .collect())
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

    fn select(rows: impl Iterator<Item = Result<Row>>) -> Result<World> {
        mounted_map(sources(rows, true)?)
    }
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
    fn unchanged_models_require_matching_direct_and_fallback_inputs() -> Result<()> {
        let model_sources = || {
            sources(
                [
                    row(1, "a", &["tex", "missing"]),
                    row(1, "b", &["mesh"]),
                    row(1, "mesh", &["b"]),
                    row(1, "tex", &["mat"]),
                    row(0, "mat", &["map_only"]),
                    row(1, "mat", &["a"]),
                    row(2, "mat", &["alt"]),
                    row(2, "alt", &[]),
                ]
                .into_iter(),
                false,
            )
        };
        let before = model_sources()?;
        let mut current = model_sources()?;
        assert_eq!(current["mat_c"].len(), 2);
        assert!(same_model(&before, &current, "a_c"));
        assert!(!same_model(&before, &current, "missing_c"));
        let asset = current.get_mut("alt_c").unwrap().get_mut(&2).unwrap();
        asset.entry.offset = 5;
        assert!(same_model(&before, &current, "a_c"));
        current
            .get_mut("alt_c")
            .unwrap()
            .get_mut(&2)
            .unwrap()
            .entry
            .crc32 = 1;
        assert!(!same_model(&before, &current, "a_c"));
        assert!(same_model(&before, &current, "b_c"));
        let mut current = model_sources()?;
        let extra = current.remove("mesh_c").unwrap();
        current.insert("missing_c".into(), extra);
        assert!(!same_model(&before, &current, "a_c"));
        assert!(!same_model(&before, &current, "b_c"));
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
