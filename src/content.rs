use crate::{
    animation::Animation,
    graphs,
    install::{self, Source},
    package, read, resource, write,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap as Map, BTreeSet as Set};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

const SCHEMA: u32 = 5;
const ANIMATION: &str = "animation.json";
const TRACKS: &str = "tracks.bin";
const LEDGER: &str = "entries.jsonl";
const GRAPHS: &str = "graphs.json";
const REPORT: &str = "content.json";

#[derive(Default, Serialize, Deserialize, PartialEq, Debug)]
struct Count {
    files: u64,
    bytes: u64,
}
impl Count {
    fn add(&mut self, len: u64) {
        self.files += 1;
        self.bytes += len;
    }
}
#[derive(Default, Serialize, Deserialize, PartialEq, Debug)]
struct Installation {
    inventory: Map<String, Count>,
    libraries: Map<String, String>,
    archives: Map<String, (u64, u64)>,
    skipped_links: usize,
}
impl Installation {
    fn same_inputs(&self, other: &Self) -> bool {
        self.archives == other.archives && self.libraries == other.libraries
    }
}

fn extension(name: &str) -> &str {
    name.rsplit('/')
        .next()
        .unwrap()
        .rsplit_once('.')
        .map_or("(none)", |(_, ext)| ext)
}

fn walk(root: &Path, dir: &Path, state: &mut Installation) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let info = entry.metadata()?;
        if info.file_attributes() & 0x400 != 0 {
            state.skipped_links += 1;
            continue;
        }
        let p = entry.path();
        if info.is_dir() {
            walk(root, &p, state)?;
            continue;
        }
        let path = p.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
        let ext = extension(&path).to_ascii_lowercase();
        state
            .inventory
            .entry(ext.clone())
            .or_default()
            .add(info.len());
        match ext.as_str() {
            "vpk" => {
                state
                    .archives
                    .insert(path, (info.len(), info.last_write_time()));
            }
            "exe" | "dll" | "gi" => {
                state.libraries.insert(path, install::sha(&p)?);
            }
            _ => {}
        }
    }
    Ok(())
}

fn installed(root: &Path) -> Result<Installation> {
    let mut state = Installation::default();
    walk(root, root, &mut state)?;
    ensure!(
        state.archives.contains_key("citadel/pak01_dir.vpk")
            && state.archives.contains_key("citadel/maps/dl_midtown.vpk"),
        "missing base packages"
    );
    Ok(state)
}

fn part_of_split(name: &str, files: &Map<String, (u64, u64)>) -> bool {
    name.rsplit_once('_').is_some_and(|(stem, suffix)| {
        suffix
            .strip_suffix(".vpk")
            .is_some_and(|digits| digits.len() >= 3 && digits.bytes().all(|b| b.is_ascii_digit()))
            && files.contains_key(&format!("{stem}_dir.vpk"))
    })
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Summary {
    schema: u32,
    pub source: Source,
    installation: Installation,
    packages: Map<String, Count>,
    packed: Map<String, Count>,
    blocks: Map<String, usize>,
    pub entries: usize,
    pub compiled: usize,
    pub references: usize,
    pub distinct_references: usize,
    pub unresolved: Vec<String>,
    pub ledger_sha256: String,
    pub graph_sha256: String,
    pub animation_sha256: String,
    pub tracks_sha256: String,
    pub packed_clips: usize,
    pub clips: usize,
    pub additive: usize,
    pub skeletons: usize,
    pub bones: usize,
    pub masks: usize,
    pub graph_count: usize,
    pub node_count: usize,
    pub control_count: usize,
    pub resource_slots: usize,
}
#[derive(Serialize)]
struct Record<'a> {
    package: &'a str,
    #[serde(flatten)]
    entry: &'a package::Entry,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resource: Option<resource::Header<'a>>,
}

pub(crate) fn copy_from(f: &mut File, offset: u64, len: u64, data: &mut Vec<u8>) -> Result<()> {
    f.seek(SeekFrom::Start(offset))?;
    ensure!(
        f.take(len).read_to_end(data)? as u64 == len,
        "short archive read"
    );
    Ok(())
}
fn empty_summary(source: &Source, installation: Installation) -> Summary {
    Summary {
        schema: SCHEMA,
        source: source.clone(),
        installation,
        packages: Map::new(),
        packed: Map::new(),
        blocks: Map::new(),
        entries: 0,
        compiled: 0,
        references: 0,
        distinct_references: 0,
        unresolved: Vec::new(),
        ledger_sha256: String::new(),
        graph_sha256: String::new(),
        animation_sha256: String::new(),
        tracks_sha256: String::new(),
        packed_clips: 0,
        clips: 0,
        additive: 0,
        skeletons: 0,
        bones: 0,
        masks: 0,
        graph_count: 0,
        node_count: 0,
        control_count: 0,
        resource_slots: 0,
    }
}

fn scan(root: &Path, source: &Source, installation: Installation, dir: &Path) -> Result<Summary> {
    let mut writer = BufWriter::new(File::create(dir.join(LEDGER))?);
    let mut summary = empty_summary(source, installation);
    let mut available = Set::new();
    let mut external = Set::new();
    let mut bytes = Vec::new();
    let archives = &summary.installation.archives;
    let mut covered = Set::new();
    let mut expected = Map::new();
    let mut skeletons = Set::new();
    let mut clips = Set::new();
    for name in archives.keys().filter(|n| !part_of_split(n, archives)) {
        let index = root.join(name);
        let mut entries = package::read(&index).with_context(|| format!("Index {name}"))?;
        entries.sort_unstable_by_key(|e| (e.archive, e.offset));
        let mut archive = None;
        let mut data = File::open(&index)?;
        let mut preload = data.try_clone()?;
        covered.insert(name.clone());
        let stats = summary.packages.entry(name.clone()).or_default();
        for e in &entries {
            if archive != Some(e.archive) {
                let part = package::part(&index, e.archive)?;
                let relative = part
                    .strip_prefix(root)?
                    .to_str()
                    .context("non-UTF8 package")?
                    .replace('\\', "/");
                ensure!(
                    archives.contains_key(&relative),
                    "unlisted archive {relative}"
                );
                covered.insert(relative);
                archive = Some(e.archive);
                data = File::open(part)?;
            }
            bytes.clear();
            if e.preload != 0 {
                copy_from(&mut preload, e.preload_offset, e.preload.into(), &mut bytes)?;
            }
            if e.size != 0 {
                copy_from(&mut data, e.offset, e.size.into(), &mut bytes)?;
            }
            ensure!(
                crc32fast::hash(&bytes) == e.crc32,
                "CRC mismatch in {name}, {}",
                e.path
            );
            let len = bytes.len() as u64;
            stats.add(len);
            summary
                .packed
                .entry(extension(&e.path).to_owned())
                .or_default()
                .add(len);
            summary.entries += 1;
            let source_name = e.path.strip_suffix("_c");
            available.insert(source_name.unwrap_or(&e.path).to_owned());
            let mut record = Record {
                package: name,
                entry: e,
                id: None,
                resource: None,
            };
            if let Some(key) = source_name {
                let header =
                    resource::inspect(&bytes).with_context(|| format!("{name} {}", e.path))?;
                for tag in &header.blocks {
                    *summary.blocks.entry((*tag).to_owned()).or_default() += 1;
                }
                summary.compiled += 1;
                summary.references += header.references.len();
                external.extend(header.references.iter().map(|n| (*n).to_owned()));
                if name == "citadel/pak01_dir.vpk" && key.ends_with(".vnmclip") {
                    clips.insert(key.to_owned());
                }
                if name == "citadel/pak01_dir.vpk" && key.ends_with(".vnmskel") {
                    skeletons.insert(key.to_owned());
                }
                if name == "citadel/pak01_dir.vpk" && key.ends_with(".vnmgraph") {
                    expected.insert(
                        key.to_owned(),
                        header.references.iter().map(|n| (*n).to_owned()).collect(),
                    );
                }
                record.id = Some(format!("{:016x}", resource::id(key)));
                record.resource = Some(header);
            }
            serde_json::to_writer(&mut writer, &record)?;
            writer.write_all(b"\n")?;
        }
    }
    ensure!(
        covered.len() == archives.len(),
        "unreferenced archive parts: {:?}",
        archives
            .keys()
            .filter(|p| !covered.contains(*p))
            .take(3)
            .collect::<Vec<_>>()
    );
    ensure!(
        summary.compiled > 0 && summary.references > 0,
        "empty content inventory"
    );
    writer.flush()?;
    summary.ledger_sha256 = install::sha(&dir.join(LEDGER))?;
    summary.distinct_references = external.len();
    summary.unresolved = external.difference(&available).cloned().collect();
    let graphs = graphs::load(&root.join("citadel"), &expected)?;
    summary.graph_count = graphs.len();
    for graph in graphs.values() {
        summary.node_count += graph.nodes.len();
        summary.control_count += graph.controls.len();
        summary.resource_slots += graph.resources.len();
    }
    let path = dir.join(GRAPHS);
    fs::write(&path, serde_json::to_vec(&graphs)?)?;
    summary.graph_sha256 = install::sha(&path)?;
    let tracks = dir.join(TRACKS);
    let animation = Animation::load(&root.join("citadel"), &clips, &skeletons, &tracks)?;
    summary.packed_clips = animation
        .clips
        .values()
        .filter(|c| matches!(c.tracks, Some(crate::animation::TrackRecord::Packed { .. })))
        .count();
    ensure!(
        summary.packed_clips > 0,
        "No readable source animation tracks"
    );
    summary.tracks_sha256 = install::sha(&tracks)?;
    summary.clips = animation.clips.len();
    summary.additive = animation.clips.values().filter(|c| c.additive).count();
    summary.skeletons = skeletons.len();
    summary.bones = animation.bones();
    summary.masks = animation.skeletons.values().map(|s| s.masks.len()).sum();
    let path = dir.join(ANIMATION);
    fs::write(&path, serde_json::to_vec(&animation)?)?;
    summary.animation_sha256 = install::sha(&path)?;
    write(&dir.join(REPORT), &summary)?;
    Ok(summary)
}

pub(crate) struct Index {
    pub dir: PathBuf,
    pub summary: Summary,
}
impl Index {
    pub(crate) fn same_search_paths(&self, other: &Self) -> bool {
        fn configs(index: &Index) -> impl Iterator<Item = (&String, &String)> {
            index
                .summary
                .installation
                .libraries
                .iter()
                .filter(|(name, _)| name.ends_with(".gi"))
        }
        configs(self).eq(configs(other))
    }
    pub(crate) fn animation_library(&self) -> Option<&str> {
        self.summary
            .installation
            .libraries
            .get("bin/win64/animationsystem.dll")
            .map(String::as_str)
    }
    pub(crate) fn animation(&self) -> Result<Animation> {
        read(&self.dir.join(ANIMATION))
    }
    pub(crate) fn tracks(&self) -> PathBuf {
        self.dir.join(TRACKS)
    }
    pub(crate) fn graphs(&self) -> Result<Map<String, graphs::Graph>> {
        read(&self.dir.join(GRAPHS))
    }
}

fn validated(dir: &Path, source: &Source, installation: &Installation) -> Result<Summary> {
    let summary: Summary = read(&dir.join(REPORT))?;
    ensure!(
        summary.installation.same_inputs(installation),
        "stale or damaged inventory"
    );
    validate_files(dir, source, &summary)?;
    Ok(summary)
}

fn validate_files(dir: &Path, source: &Source, summary: &Summary) -> Result<()> {
    ensure!(
        summary.schema == SCHEMA
            && &summary.source == source
            && summary.compiled > 0
            && summary.entries >= summary.compiled
            && summary.references > 0
            && read::<String>(&dir.join("seal.json"))? == install::sha(&dir.join(REPORT))?
            && install::sha(&dir.join(LEDGER))? == summary.ledger_sha256
            && summary.graph_count > 0
            && install::sha(&dir.join(GRAPHS))? == summary.graph_sha256
            && install::sha(&dir.join(ANIMATION))? == summary.animation_sha256
            && (1..=summary.clips).contains(&summary.packed_clips)
            && install::sha(&dir.join(TRACKS))? == summary.tracks_sha256,
        "stale or damaged inventory"
    );
    Ok(())
}

pub(crate) enum CacheLock {
    Shared,
    Exclusive,
}

impl CacheLock {
    pub(crate) fn read(path: &Path) -> Result<File> {
        let file = File::open(path).with_context(|| format!("Open {}", path.display()))?;
        fs2::FileExt::try_lock_shared(&file)
            .with_context(|| format!("Cache is in use at {}", path.display()))?;
        Ok(file)
    }

    pub(crate) fn open(self, path: &Path) -> std::io::Result<File> {
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        match self {
            Self::Shared => fs2::FileExt::try_lock_shared(&file)?,
            Self::Exclusive => fs2::FileExt::try_lock_exclusive(&file)?,
        }
        Ok(file)
    }
}

fn inventory_key(source: &Source, state: &Installation) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(
            SCHEMA,
            source,
            &state.archives,
            &state.libraries
        ))?)
    ))
}

pub(crate) struct Prepared {
    pub index: Index,
    seal: String,
    _reader: File,
}

impl Prepared {
    pub(crate) fn check(&self) -> Result<()> {
        let index = &self.index;
        ensure!(
            install::sha(&index.dir.join(REPORT))? == self.seal,
            "Prepared inventory changed"
        );
        validate_files(&index.dir, &index.summary.source, &index.summary)
    }
}

pub(crate) fn prepared(home: &Path, source: &Source) -> Result<Prepared> {
    #[derive(Deserialize)]
    struct Header {
        schema: u32,
    }
    let cache = home.join("content");
    let reader = CacheLock::read(&cache.join("inventory.lock"))?;
    let mut selected = None;
    for entry in fs::read_dir(&cache)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(key) = name.to_str() else { continue };
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let dir = entry.path();
        ensure!(
            entry.file_type()?.is_dir(),
            "Invalid inventory folder {key}"
        );
        let report = dir.join(REPORT);
        let header: Header = read(&report).with_context(|| format!("Read {}", report.display()))?;
        if header.schema != SCHEMA {
            continue;
        }
        let summary: Summary =
            read(&report).with_context(|| format!("Read {}", report.display()))?;
        if &summary.source != source {
            continue;
        }
        ensure!(
            selected.is_none(),
            "Ambiguous prepared inventories for build {}",
            source.build
        );
        ensure!(
            inventory_key(source, &summary.installation)? == key,
            "Prepared inventory key mismatch for {key}"
        );
        validate_files(&dir, source, &summary)
            .with_context(|| format!("Check prepared inventory {key}"))?;
        selected = Some(Index { dir, summary });
    }
    let index = selected.with_context(|| {
        format!(
            "Missing schema {SCHEMA} inventory for prepared build {}",
            source.build
        )
    })?;
    Ok(Prepared {
        seal: read(&index.dir.join("seal.json"))?,
        index,
        _reader: reader,
    })
}

pub(crate) fn prepare(home: &Path, game: &Path, source: &Source, verify: bool) -> Result<Index> {
    let root = game.parent().context("missing game root")?;
    let cache = home.join("content");
    fs::create_dir_all(&cache)?;
    let lock = cache.join("inventory.lock");
    if !verify {
        let _reader = CacheLock::Shared
            .open(&lock)
            .context("Content scan in progress")?;
        let state = installed(root)?;
        let dir = cache.join(inventory_key(source, &state)?);
        if let Ok(summary) = validated(&dir, source, &state) {
            return Ok(Index { dir, summary });
        }
    }
    let _writer = CacheLock::Exclusive
        .open(&lock)
        .context("Content scan in progress")?;
    let state = installed(root)?;
    let key = inventory_key(source, &state)?;
    let dir = cache.join(&key);
    if !verify && let Ok(summary) = validated(&dir, source, &state) {
        return Ok(Index { dir, summary });
    }
    let stage = tempfile::Builder::new()
        .prefix("scan-")
        .tempdir_in(&cache)?;
    let summary = scan(root, source, state, stage.path())?;
    write(
        &stage.path().join("seal.json"),
        &install::sha(&stage.path().join(REPORT))?,
    )?;
    ensure!(
        &install::identity()?.1 == source && installed(root)?.same_inputs(&summary.installation),
        "Game changed while reading archives"
    );
    validated(stage.path(), source, &summary.installation)?;
    if dir.exists() {
        if let Ok(existing) = validated(&dir, source, &summary.installation)
            && existing.ledger_sha256 == summary.ledger_sha256
            && existing.graph_sha256 == summary.graph_sha256
            && existing.animation_sha256 == summary.animation_sha256
            && existing.tracks_sha256 == summary.tracks_sha256
            && existing.installation == summary.installation
        {
            return Ok(Index {
                dir,
                summary: existing,
            });
        }
        let recovery = tempfile::Builder::new()
            .prefix("previous-")
            .tempdir_in(&cache)?;
        fs::rename(&dir, recovery.path().join(&key))?;
        let _ = recovery.keep();
    }
    fs::rename(stage.path(), &dir)?;
    Ok(Index { dir, summary })
}

pub(crate) fn run(home: &Path, verify: bool) -> Result<()> {
    let (game, source) = install::identity()?;
    let index = prepare(home, &game, &source, verify)?;
    let s = &index.summary;
    println!(
        "{}",
        serde_json::json!({"build":source.build,"client":source.client,"packages":s.packages.len(),
        "files":s.entries,"compiled":s.compiled,"references":s.references,"unresolved":s.unresolved.len(),
        "graph_count":s.graph_count,"nodes":s.node_count,"resource_slots":s.resource_slots,
        "clips":s.clips,"additive":s.additive,"bones":s.bones,"skeletons":s.skeletons,"masks":s.masks,"animation":index.dir.join(ANIMATION),
        "packed_clips":s.packed_clips, "tracks":index.tracks(),
        "inventory":index.dir.join(REPORT),"entries":index.dir.join(LEDGER),"graphs":index.dir.join(GRAPHS)})
    );
    Ok(())
}

#[cfg(test)]
fn seal_inventory(cache: &Path, source: &Source, state: Installation) -> Result<PathBuf> {
    let dir = cache.join(inventory_key(source, &state)?);
    fs::create_dir_all(&dir)?;
    let mut summary = empty_summary(source, state);
    summary.entries = 1;
    summary.compiled = 1;
    summary.references = 1;
    summary.graph_count = 1;
    summary.clips = 1;
    summary.packed_clips = 1;
    for (name, hash) in [
        (LEDGER, &mut summary.ledger_sha256),
        (GRAPHS, &mut summary.graph_sha256),
        (ANIMATION, &mut summary.animation_sha256),
        (TRACKS, &mut summary.tracks_sha256),
    ] {
        fs::write(dir.join(name), name)?;
        *hash = install::sha(&dir.join(name))?;
    }
    write(&dir.join(REPORT), &summary)?;
    write(&dir.join("seal.json"), &install::sha(&dir.join(REPORT))?)?;
    Ok(dir)
}

#[cfg(test)]
pub(crate) fn sample_inventory(home: &Path, source: &Source) -> Result<Prepared> {
    let cache = home.join("content");
    seal_inventory(&cache, source, Installation::default())?;
    File::create(cache.join("inventory.lock"))?;
    prepared(home, source)
}

#[test]
fn prepared_inventory_requires_one_matching_source_key_and_seal() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let cache = home.join("content");
    fs::create_dir(&cache)?;
    let source = Source {
        build: 1,
        client: 6938,
        hashes: Map::new(),
        revision: 1,
    };
    assert!(prepared(home, &source).is_err());
    let lock = cache.join("inventory.lock");
    assert!(!lock.exists());
    File::create(&lock)?;
    let old = cache.join("a".repeat(64));
    fs::create_dir(&old)?;
    write(&old.join(REPORT), &serde_json::json!({"schema":SCHEMA-1}))?;
    let mut other = source.clone();
    other.hashes.insert("extractor".into(), "different".into());
    seal_inventory(&cache, &other, Installation::default())?;
    assert!(prepared(home, &source).is_err());
    let dir = cache.join(inventory_key(&source, &Installation::default())?);
    let saved = sample_inventory(home, &source)?;
    assert_eq!(saved.index.dir, dir);
    assert!(CacheLock::Exclusive.open(&lock).is_err());
    saved.check()?;
    fs::write(dir.join(TRACKS), b"corrupt")?;
    assert!(saved.check().is_err());
    drop(saved);
    assert!(prepared(home, &source).is_err());
    assert_eq!(fs::read(dir.join(TRACKS))?, b"corrupt");
    fs::write(dir.join(TRACKS), TRACKS)?;
    let wrong = cache.join("b".repeat(64));
    fs::rename(&dir, &wrong)?;
    assert!(prepared(home, &source).is_err());
    fs::rename(wrong, &dir)?;
    let mut second = Installation::default();
    second
        .libraries
        .insert("engine.dll".into(), "different".into());
    seal_inventory(&cache, &source, second)?;
    assert!(prepared(home, &source).is_err());
    Ok(())
}

#[test]
fn sealed_inventory_allows_readers_but_excludes_scans_and_repairs() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let game = home.join("game/citadel");
    fs::create_dir_all(game.join("maps"))?;
    fs::write(game.join("pak01_dir.vpk"), b"base")?;
    fs::write(game.join("maps/dl_midtown.vpk"), b"map")?;
    let source = Source {
        build: 1,
        client: 1,
        hashes: Map::new(),
        revision: 1,
    };
    let state = installed(game.parent().unwrap())?;
    let cache = home.join("content");
    let dir = seal_inventory(&cache, &source, state)?;
    let path = cache.join("inventory.lock");
    let reader = CacheLock::Shared.open(&path)?;
    assert_eq!(prepare(home, &game, &source, false)?.dir, dir);
    let assert_busy = |verify| {
        let err = prepare(home, &game, &source, verify)
            .err()
            .expect("lock conflict");
        assert_eq!(
            err.downcast_ref::<std::io::Error>().unwrap().raw_os_error(),
            fs2::lock_contended_error().raw_os_error()
        );
    };
    assert_busy(true);
    fs::write(dir.join(TRACKS), b"corrupt")?;
    assert_busy(false);
    drop(reader);
    fs::write(dir.join(TRACKS), TRACKS)?;
    let _writer = CacheLock::Exclusive.open(&path)?;
    assert_busy(false);
    Ok(())
}
