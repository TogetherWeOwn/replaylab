use crate::{
    assets::{Asset, Library},
    content::{self, CacheLock},
    install::{self, Source},
    npc, read, resource, roster,
    shape::Layout,
    write,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap as Map, BTreeSet as Set};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
};

const VERSION: u32 = 2;
#[derive(Serialize, Deserialize)]
struct Clip {
    tracks: usize,
    end_seconds: f32,
}
#[derive(Serialize, Deserialize)]
struct Model {
    name: String,
    glb: String,
    id: String,
    meshes: usize,
    layout: Layout,
    materials: usize,
    images: usize,
    skins: Vec<usize>,
    animations: Map<String, Clip>,
    graphs: Vec<String>,
    skeletons: Vec<String>,
    dependencies: Map<String, usize>,
    unresolved: Set<String>,
    warnings: Vec<String>,
    hashes: Map<String, String>,
}

fn artifact_digest(dir: &Path) -> Result<Map<String, String>> {
    fn gather(root: &Path, dir: &Path, result: &mut Map<String, String>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let item = entry?;
            let p = item.path();
            let kind = item.file_type()?;
            ensure!(!kind.is_symlink(), "Unexpected link in rig export");
            if kind.is_dir() {
                gather(root, &p, result)?;
            } else {
                ensure!(kind.is_file(), "Expected regular export");
                let path = p
                    .strip_prefix(root)?
                    .to_str()
                    .context("Non-UTF8 file")?
                    .replace('\\', "/");
                result.insert(path, install::sha(&p)?);
            }
        }
        Ok(())
    }
    let mut files = Map::new();
    gather(dir, dir, &mut files)?;
    Ok(files)
}

fn valid_name(name: &str) -> bool {
    name.starts_with("models/")
        && name.ends_with(".vmdl")
        && name.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_' | b'+'))
        })
}

fn describe(
    asset: &Asset,
    library: &Library,
    dir: &Path,
    warnings: Vec<String>,
    game: &Path,
    tool: &Path,
) -> Result<Model> {
    let name = &asset.name;
    let relative = format!(
        "{}.glb",
        name.strip_suffix(".vmdl").context("Expected model")?
    );
    let path = dir.join(&relative);
    let model =
        gltf::Gltf::open(&path).with_context(|| format!("Unreadable {}", path.display()))?;
    let blob = model.blob.as_deref().context("No embedded geometry")?;
    ensure!(
        model.buffers().len() == 1
            && model.buffers().all(
                |b| b.length() <= blob.len() && matches!(b.source(), gltf::buffer::Source::Bin)
            ),
        "Invalid GLB buffer"
    );
    for image in model.images() {
        if let gltf::image::Source::Uri { uri, .. } = image.source() {
            ensure!(
                !uri.is_empty()
                    && !uri.contains(['/', '\\', ':'])
                    && uri.to_ascii_lowercase().ends_with(".png"),
                "Unexpected image asset {uri}"
            );
            let file = path.parent().unwrap().join(uri);
            image::image_dimensions(&file)
                .with_context(|| format!("Missing texture {uri} for {name}"))?;
        }
    }
    let mut skins = vec![];
    for skin in model.skins() {
        let joints = skin.joints().len();
        let matrices = skin
            .reader(|_| Some(blob))
            .read_inverse_bind_matrices()
            .context("missing inverse bind matrices")?;
        ensure!(
            joints != 0
                && matrices.len() == joints
                && matrices.flatten().flatten().all(f32::is_finite),
            "Incomplete bind pose in {name}"
        );
        skins.push(joints);
    }
    let mut animations = Map::new();
    for anim in model.animations() {
        let label = anim.name().context("Unnamed animation")?;
        let mut clip = Clip {
            tracks: 0,
            end_seconds: 0.0,
        };
        for channel in anim.channels() {
            let reader = channel.reader(|_| Some(blob));
            let times = reader.read_inputs().context("No key times")?;
            let keys = times.len();
            let mut last = -1.0;
            for t in times {
                ensure!(
                    t.is_finite() && t >= 0.0 && t > last,
                    "Invalid key times in {name} {label}"
                );
                last = t;
            }
            let values = channel.sampler().output().count();
            let factor = match channel.sampler().interpolation() {
                gltf::animation::Interpolation::CubicSpline => 3,
                _ => 1,
            };
            ensure!(
                keys > 0 && reader.read_outputs().is_some() && values > 0,
                "Empty animation track"
            );
            if channel.target().property() != gltf::animation::Property::MorphTargetWeights {
                ensure!(
                    keys.checked_mul(factor) == Some(values),
                    "Mismatched animation times and keys in {name} {label}"
                );
            }
            clip.tracks += 1;
            clip.end_seconds = clip.end_seconds.max(last);
        }
        ensure!(
            clip.tracks > 0 && animations.insert(label.to_owned(), clip).is_none(),
            "Duplicate or empty clip {label}"
        );
    }
    ensure!(model.meshes().len() > 0, "No geometry in {name}");
    if asset.links.iter().any(|n| n.ends_with(".vnmskel")) {
        ensure!(
            !skins.is_empty(),
            "Model references a skeleton but contains no skin in {name}"
        );
    }
    let (links, unresolved) = library.links(
        name,
        &[
            ".vnmgraph",
            ".vnmvar",
            ".vnmclip",
            ".vnmskel",
            ".vmat",
            ".vtex",
        ],
    );
    let mut dependencies = Map::new();
    for link in &links {
        if let Some((_, ext)) = link.rsplit_once('.') {
            *dependencies.entry(ext.into()).or_default() += 1;
        }
    }
    let select = |ext: &str| links.iter().filter(|n| n.ends_with(ext)).cloned().collect();
    Ok(Model {
        name: name.clone(),
        glb: relative,
        id: format!("{:016x}", resource::id(name)),
        meshes: model.meshes().len(),
        layout: Layout::read(game, tool, name, &model)?,
        materials: model.materials().len(),
        images: model.images().len(),
        skins,
        animations,
        graphs: select(".vnmgraph"),
        skeletons: select(".vnmskel"),
        dependencies,
        unresolved,
        warnings,
        hashes: artifact_digest(dir)?,
    })
}
fn export(game: &Path, tool: &Path, asset: &Asset, library: &Library, dir: &Path) -> Result<Model> {
    let name = &asset.name;
    ensure!(valid_name(name), "Unsupported model path {name}");
    let output = Command::new(tool)
        .arg("-i")
        .arg(game.join("pak01_dir.vpk"))
        .arg("--game")
        .arg(game)
        .arg("-f")
        .arg(format!("{name}_c"))
        .arg("-o")
        .arg(dir)
        .args([
            "--gltf_export_format",
            "glb",
            "--gltf_export_animations",
            "--gltf_keep_all_keyframes",
            "--gltf_export_materials",
            "--gltf_textures_adapt",
            "-q",
        ])
        .output()?;
    let log = String::from_utf8_lossy(&output.stderr);
    ensure!(
        output.status.success(),
        "Model export failed for {name}: {log}"
    );
    let mut warnings = log
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    warnings.extend(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with("--- Wrote "))
            .map(str::to_owned),
    );
    warnings.sort_unstable();
    describe(asset, library, dir, warnings, game, tool)
}
struct Ready {
    model: Model,
    cached: bool,
}

fn receipt(dir: &Path, key: &str) -> Result<(String, String, String)> {
    let generation = dir
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .context("Missing actor generation")?;
    Ok((
        generation.to_owned(),
        key.to_owned(),
        install::sha(&dir.join("model.json"))?,
    ))
}

fn validated(dir: &Path, asset: &Asset, key: &str) -> Result<Model> {
    ensure!(
        read::<(String, String, String)>(&dir.join("seal.json"))? == receipt(dir, key)?,
        "model receipt mismatch"
    );
    let model: Model = read(&dir.join("model.json"))?;
    ensure!(
        model.name == asset.name
            && model.id == format!("{:016x}", resource::id(&asset.name))
            && model.hashes.contains_key(&model.glb)
            && artifact_digest(&dir.join("data"))? == model.hashes,
        "Missing or damaged rig export"
    );
    Ok(model)
}

fn copy_export(root: &Path, previous: &Path, asset: &Asset) -> Result<()> {
    let key = format!("{:016x}", resource::id(&asset.name));
    let old = previous.join(&key);
    let model = validated(&old, asset, &key)?;
    let tmp = tempfile::Builder::new().prefix("copy-").tempdir_in(root)?;
    let data = tmp.path().join("data");
    for name in model.hashes.keys() {
        let target = data.join(name);
        fs::create_dir_all(target.parent().context("Missing rig output directory")?)?;
        fs::copy(old.join("data").join(name), target)?;
    }
    fs::copy(old.join("model.json"), tmp.path().join("model.json"))?;
    ensure!(
        install::sha(&tmp.path().join("model.json"))? == receipt(&old, &key)?.2,
        "Model record changed during copy"
    );
    write(&tmp.path().join("seal.json"), &receipt(tmp.path(), &key)?)?;
    validated(tmp.path(), asset, &key)?;
    fs::rename(tmp.path(), root.join(&key))?;
    Ok(())
}

fn carry_over(
    home: &Path,
    index: &content::Index,
    root: &Path,
    names: &Set<&String>,
    library: &Library,
) -> Result<usize> {
    let prior = install::previous_inventory(home, &index.summary.source)?;
    let actors = Prepared::open(home, &prior.index)?;
    let unchanged = crate::world::unchanged_models(&prior.index, index, names)?;
    let mut copied = 0;
    for name in unchanged {
        let id = resource::id(&name);
        if root.join(format!("{id:016x}")).exists() {
            continue;
        }
        let asset = library.asset(id, ".vmdl")?;
        ensure!(asset.name == name, "Model name differs from VDATA");
        if copy_export(root, &actors.root, asset).is_ok() {
            copied += 1;
        }
    }
    Ok(copied)
}

fn prepare_one(
    root: &Path,
    game: &Path,
    tool: &Path,
    asset: &Asset,
    library: &Library,
) -> Result<Ready> {
    let key = format!("{:016x}", resource::id(&asset.name));
    let dir = root.join(&key);
    if let Ok(model) = validated(&dir, asset, &key) {
        return Ok(Ready {
            model,
            cached: true,
        });
    }
    let tmp = tempfile::Builder::new()
        .prefix("export-")
        .tempdir_in(root)?;
    let data = tmp.path().join("data");
    fs::create_dir(&data)?;
    let model = export(game, tool, asset, library, &data)?;
    let file = tmp.path().join("model.json");
    write(&file, &model)?;
    write(&tmp.path().join("seal.json"), &receipt(tmp.path(), &key)?)?;
    validated(tmp.path(), asset, &key)?;
    if dir.exists() {
        let old = tempfile::Builder::new()
            .prefix("damaged-")
            .tempdir_in(root)?;
        fs::rename(&dir, old.path().join(&key))?;
        let _ = old.keep();
    }
    fs::rename(tmp.path(), &dir)?;
    Ok(Ready {
        model,
        cached: false,
    })
}

#[derive(Serialize, Deserialize)]
struct Roster {
    schema: u32,
    source: Source,
    ledger: String,
    classes: Map<String, Set<String>>,
    ability_models: Map<String, Set<String>>,
    models: Map<String, String>,
}

fn actor_root(home: &Path, index: &content::Index) -> Result<PathBuf> {
    let key = Sha256::digest(serde_json::to_vec(&(
        VERSION,
        &index.summary.source,
        &index.summary.ledger_sha256,
    ))?);
    Ok(home.join("actors").join(format!("{key:x}")))
}

fn locked_root(home: &Path, index: &content::Index, mode: CacheLock) -> Result<(PathBuf, File)> {
    let root = actor_root(home, index)?;
    fs::create_dir_all(&root)?;
    let lock = mode
        .open(&root.join("actors.lock"))
        .context("Actor cache is in use")?;
    Ok((root, lock))
}

pub(crate) fn prepare(
    home: &Path,
    game: &Path,
    source: &Source,
    cache: &Path,
    units: &npc::Catalog,
) -> Result<PathBuf> {
    let index = content::prepare(home, game, source, false)?;
    let (root, _lock) = locked_root(home, &index, CacheLock::Exclusive)?;
    let library = Library::load(&index)?;
    let mut classes = roster::models(cache)?;
    units.target_models(&mut classes)?;
    let ability_models =
        roster::ability_models(&fs::read_to_string(cache.join("abilities.vdata"))?)?;
    let mut models = Map::new();
    let mut reused = 0;
    let mut warnings = 0;
    let names = classes
        .values()
        .chain(ability_models.values())
        .flatten()
        .collect::<Set<_>>();
    let tool = install::vrf()?;
    if let Ok(copied) = carry_over(home, &index, &root, &names, &library)
        && copied > 0
    {
        eprintln!("Verified and copied {copied} unchanged model exports from the previous build");
    }
    for (n, name) in names.iter().enumerate() {
        let asset = library.asset(resource::id(name), ".vmdl")?;
        ensure!(&asset.name == *name, "Model name differs from VDATA");
        let ready = prepare_one(&root, game, &tool, asset, &library)
            .with_context(|| format!("Prepare {name}"))?;
        if classes.values().any(|list| list.contains(*name)) {
            ensure!(
                !ready.model.skins.is_empty(),
                "Unskinned roster model {name}"
            );
        }
        if ready.cached {
            reused += 1;
        } else {
            eprintln!("Extracted {}/{} {name}", n + 1, names.len());
        }
        if !ready.model.warnings.is_empty() || !ready.model.unresolved.is_empty() {
            warnings += 1;
        }
        models.insert(ready.model.name, ready.model.id);
    }
    ensure!(
        &install::identity()?.1 == source,
        "Game changed while preparing actors"
    );
    let nmodels = models.len();
    let count = classes.len();
    let manifest = Roster {
        schema: VERSION,
        source: source.clone(),
        ledger: index.summary.ledger_sha256,
        classes,
        ability_models,
        models,
    };
    let path = root.join("actors.json");
    let encoded = serde_json::to_vec_pretty(&manifest)?;
    if fs::read(&path).ok().as_deref() != Some(&encoded) {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new_in(&root)?;
        file.write_all(&encoded)?;
        file.as_file().sync_all()?;
        file.persist(&path)?;
    }
    eprintln!(
        "Actors: {count} classes, {nmodels} models, {reused} reused, {warnings} with warnings or unresolved references. {}",
        path.display()
    );
    Ok(path)
}

pub(crate) fn run(home: &Path) -> Result<()> {
    let (game, source) = install::identity()?;
    let units = npc::Catalog::prepare(home, &game, &source)?;
    let temp = tempfile::Builder::new()
        .prefix("definitions-")
        .tempdir_in(home)?;
    let tool = install::vrf()?;
    for path in ["scripts/heroes.vdata_c", "scripts/abilities.vdata_c"] {
        install::extract(&tool, &game, "pak01_dir.vpk", path, temp.path(), false)?;
    }
    let path = prepare(home, &game, &source, &temp.path().join("scripts"), &units)?;
    println!("{}", serde_json::json!({"actors":path}));
    Ok(())
}

#[test]
fn accepts_single_model_paths_only() {
    assert!(valid_name("models/x/foo.vmdl"));
    for s in [
        "models/../a.vmdl",
        "models//a.vmdl",
        "models/foo*.vmdl",
        "models/a,b.vmdl",
        r"models/a\c.vmdl",
        "other/a.vmdl",
        "models/a.vmdl_c",
    ] {
        assert!(!valid_name(s));
    }
}

pub(crate) struct Evidence {
    pub record: PathBuf,
    pub layout: Layout,
    pub glb: PathBuf,
    pub graphs: Vec<String>,
    pub skeletons: Vec<String>,
    pub digest: String,
}

pub(crate) struct Prepared {
    root: PathBuf,
    roster_hash: String,
    _reader: File,
}

impl Prepared {
    pub(crate) fn open(home: &Path, index: &content::Index) -> Result<Self> {
        let root = actor_root(home, index)?;
        let reader = CacheLock::read(&root.join("actors.lock"))?;
        let path = root.join("actors.json");
        let roster: Roster = read(&path).context("Read prepared actor roster")?;
        ensure!(
            roster.schema == VERSION
                && roster.source == index.summary.source
                && roster.ledger == index.summary.ledger_sha256,
            "Actor roster differs from the prepared source or inventory"
        );
        Ok(Self {
            root,
            roster_hash: install::sha(&path)?,
            _reader: reader,
        })
    }

    pub(crate) fn recorded(&self, library: &Library, ids: Set<u64>) -> Result<Map<u64, Evidence>> {
        let mut records = Map::new();
        for id in ids {
            let asset = library.asset(id, ".vmdl")?;
            let key = format!("{id:016x}");
            let model = validated(&self.root.join(&key), asset, &key).with_context(|| {
                format!("Missing or damaged prepared model {key} ({})", asset.name)
            })?;
            records.insert(id, evidence(&self.root, model)?);
        }
        Ok(records)
    }

    pub(crate) fn check(&self, models: &Map<u64, Evidence>) -> Result<()> {
        ensure!(
            install::sha(&self.root.join("actors.json"))? == self.roster_hash,
            "Prepared actor roster changed"
        );
        for (id, model) in models {
            let key = format!("{id:016x}");
            let dir = self.root.join(&key);
            ensure!(
                read::<(String, String, String)>(&dir.join("seal.json"))? == receipt(&dir, &key)?
                    && install::sha(&model.glb)? == model.digest,
                "Prepared model {key} changed"
            );
        }
        Ok(())
    }
}

#[test]
fn prepared_actors_require_the_selected_ledger_and_never_repair_models() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let source = Source {
        build: 1,
        client: 6938,
        revision: 1,
        hashes: Map::new(),
    };
    let inventory = content::sample_inventory(home, &source)?;
    let index = &inventory.index;
    let root = actor_root(home, index)?;
    assert!(Prepared::open(home, index).is_err());
    assert!(!root.exists());
    fs::create_dir_all(&root)?;
    File::create(root.join("actors.lock"))?;
    let name = "models/test.vmdl";
    let id = resource::id(name);
    let key = format!("{id:016x}");
    let mut roster = Roster {
        schema: VERSION,
        source,
        ledger: "other".into(),
        classes: Map::new(),
        ability_models: Map::new(),
        models: Map::from([(name.into(), key.clone())]),
    };
    let path = root.join("actors.json");
    write(&path, &roster)?;
    assert!(Prepared::open(home, index).is_err());
    roster.ledger = index.summary.ledger_sha256.clone();
    write(&path, &roster)?;
    let actors = Prepared::open(home, index)?;
    let library = Library {
        resources: Map::from([(
            id,
            Asset {
                name: name.into(),
                links: vec![],
            },
        )]),
    };
    let load = || actors.recorded(&library, Set::from([id]));
    let dir = root.join(&key);
    assert!(load().is_err());
    assert!(!dir.exists());
    fs::create_dir_all(dir.join("data"))?;
    let glb = dir.join("data/test.glb");
    fs::write(&glb, b"sealed")?;
    write(
        &dir.join("model.json"),
        &serde_json::json!({
            "name": name, "id": key, "glb": "test.glb", "meshes": 1,
            "layout": {"groups":[],"default_mask":"0","meshes":[]},
            "materials":0,"images":0,"skins":[],"animations":{},"graphs":[],"skeletons":[],
            "dependencies":{},"unresolved":[],"warnings":[], "hashes":{"test.glb":install::sha(&glb)?}
        }),
    )?;
    write(&dir.join("seal.json"), &receipt(&dir, &key)?)?;
    let models = load()?;
    actors.check(&models)?;
    let next = home.join("next");
    let asset = library.asset(id, ".vmdl")?;
    fs::create_dir(&next)?;
    copy_export(&next, &root, asset)?;
    let copy = next.join(&key);
    let old_seal = read::<(String, String, String)>(&dir.join("seal.json"))?;
    let new_seal = read::<(String, String, String)>(&copy.join("seal.json"))?;
    assert_ne!(old_seal.0, new_seal.0);
    assert_eq!(old_seal.2, new_seal.2);
    fs::write(&glb, b"damaged")?;
    validated(&copy, asset, &key)?;
    assert_eq!(fs::read(copy.join("data/test.glb"))?, b"sealed");
    let newer = home.join("newer");
    fs::create_dir(&newer)?;
    assert!(copy_export(&newer, &root, asset).is_err());
    assert!(!newer.join(&key).exists());
    assert!(actors.check(&models).is_err());
    assert!(load().is_err());
    assert_eq!(fs::read(&glb)?, b"damaged");
    Ok(())
}

fn evidence(root: &Path, model: Model) -> Result<Evidence> {
    let dir = root.join(&model.id);
    Ok(Evidence {
        glb: dir.join("data").join(&model.glb),
        graphs: model.graphs,
        skeletons: model.skeletons,
        digest: model
            .hashes
            .get(&model.glb)
            .context("No sealed GLB")?
            .clone(),
        record: dir.join("model.json"),
        layout: model.layout,
    })
}

pub(crate) fn recorded(
    home: &Path,
    game: &Path,
    index: &content::Index,
    library: &Library,
    ids: Set<u64>,
) -> Result<Map<u64, Evidence>> {
    {
        let (root, _reader) = locked_root(home, index, CacheLock::Shared)?;
        let mut records = Map::new();
        for &id in &ids {
            let asset = library.asset(id, ".vmdl")?;
            let key = format!("{id:016x}");
            let Ok(model) = validated(&root.join(&key), asset, &key) else {
                break;
            };
            records.insert(id, evidence(&root, model)?);
        }
        if records.len() == ids.len() {
            return Ok(records);
        }
    }
    let (root, _writer) = locked_root(home, index, CacheLock::Exclusive)?;
    let tool = install::vrf()?;
    let mut records = Map::new();
    for id in ids {
        let asset = library.asset(id, ".vmdl")?;
        let ready = prepare_one(&root, game, &tool, asset, library)?;
        records.insert(id, evidence(&root, ready.model)?);
    }
    Ok(records)
}

pub(crate) fn inspect(
    home: &Path,
    id: &str,
    request: Option<(&str, f32)>,
    mask: Option<&str>,
) -> Result<()> {
    ensure!(
        id.len() == 16 && id.bytes().all(|c| c.is_ascii_hexdigit()),
        "Use a 16 digit resource ID"
    );
    let (game, source) = install::identity()?;
    let index = content::prepare(home, &game, &source, false)?;
    let (root, _lock) = locked_root(home, &index, CacheLock::Exclusive)?;
    let library = Library::load(&index)?;
    let asset = library.asset(u64::from_str_radix(id, 16)?, ".vmdl")?;
    let ready = prepare_one(&root, &game, &install::vrf()?, asset, &library)?;
    let model = ready.model;
    let path = root.join(&model.id);
    let mut report = serde_json::json!({"model":model.name,"id":model.id,"source":source,"record":path.join("model.json"),
        "reused":ready.cached,"skins":model.skins,"warnings":model.warnings,"unresolved":model.unresolved,
        "labels_produced":0,"pose_reconstructed":false});
    let selected = mask.map(|m| model.layout.select(m)).transpose()?;
    report["mesh_group_mask"] = mask.into();
    report["lod0_mesh_indices"] = serde_json::to_value(&selected)?;
    if let Some((clip, seconds)) = request {
        ensure!(
            model.animations.contains_key(clip),
            "No exact clip name in this model"
        );
        let file = path.join("data").join(&model.glb);
        let animation = index.animation()?;
        if let Some(meta) = animation.clips.get(&format!("{clip}.vnmclip")) {
            ensure!(
                !meta.additive,
                "Additive motion needs its base pose. A single clip cannot establish this pose"
            );
            ensure!(
                !meta.model_space && !meta.secondary && !meta.float_channels,
                "This clip needs additional animation data"
            );
            report["source_clip"] = serde_json::to_value(meta)?;
        } else {
            report["source_clip"] = serde_json::Value::Null;
        }
        report["clip"] = clip.into();
        let mut measurement = crate::geo::clip::measure(&file, clip, seconds)?;
        if let Some(indices) = selected {
            ensure!(
                !indices.is_empty(),
                "No full-detail mesh selected by this mask"
            );
            measurement.select(&indices);
        }
        report["measurement"] = serde_json::to_value(measurement)?;
        report["units"]="glTF world coordinates. One named track set, with all groups unless a mask is supplied. Whole-rig joint deltas. Replay blending and visibility are unverified.".into();
    } else {
        report["animations"] = serde_json::to_value(&model.animations)?;
    }
    ensure!(
        install::identity()?.1 == source,
        "Source changed while inspecting model"
    );
    println!("{report}");
    Ok(())
}
