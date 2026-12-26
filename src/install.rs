use crate::*;
use anyhow::Context;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::Command;
use winreg::{RegKey, enums::HKEY_CURRENT_USER};

pub fn sha(p: &Path) -> Result<String> {
    let mut f = fs::File::open(p).with_context(|| p.display().to_string())?;
    let mut h = Sha256::new();
    let mut buf = vec![0; 1024 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}
fn values<'a>(s: &'a str, key: &'a str) -> impl Iterator<Item = String> + 'a {
    s.lines().filter_map(move |l| {
        let v = l.split('"').collect::<Vec<_>>();
        (v.len() >= 4 && v[1].eq_ignore_ascii_case(key)).then(|| v[3].replace("\\\\", "\\"))
    })
}
pub fn locate() -> Result<PathBuf> {
    let root = std::env::var("STEAM_ROOT")
        .ok()
        .or_else(|| {
            RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey("Software\\Valve\\Steam")
                .ok()?
                .get_value::<String, _>("SteamPath")
                .ok()
        })
        .context("Set STEAM_ROOT to your Steam folder")?;
    let steam = PathBuf::from(root);
    let list = fs::read_to_string(steam.join("steamapps/libraryfolders.vdf")).unwrap_or_default();
    for r in std::iter::once(steam).chain(values(&list, "path").map(PathBuf::from)) {
        let a = r.join("steamapps");
        if a.join("appmanifest_1422450.acf").is_file() {
            return Ok(a);
        }
    }
    bail!("Deadlock not installed in a registered Steam library")
}
pub fn vrf() -> Result<PathBuf> {
    let v = replaylab::extractor()?
        .or_else(|| {
            std::env::split_paths(&std::env::var_os("PATH")?)
                .map(|p| p.join("Source2Viewer-CLI.exe"))
                .find(|p| p.is_file())
        })
        .context("Install Source2Viewer-CLI and set REPLAYLAB_VRF")?;
    ensure!(v.is_file(), "Missing extractor at {}", v.display());
    Ok(v.canonicalize()?)
}
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct Source {
    pub build: u64,
    pub client: u32,
    pub hashes: BTreeMap<String, String>,
    pub revision: u32,
}
pub(crate) const PACKAGES: [&str; 5] = [
    "maps/dl_midtown.vpk",
    "steam.inf",
    "pak01_dir.vpk",
    "shaders_pc_dir.vpk",
    "shaders_vulkan_dir.vpk",
];

pub fn identity() -> Result<(PathBuf, Source)> {
    let apps = locate()?;
    let text = fs::read_to_string(apps.join("appmanifest_1422450.acf"))?;
    let get = |k: &str| values(&text, k).next().context("Incomplete Steam manifest");
    ensure!(
        get("appid")? == "1422450"
            && get("StateFlags")? == "4"
            && get("buildid")? == get("TargetBuildID")?,
        "Steam update incomplete"
    );
    let game = apps
        .join("common")
        .join(get("installdir")?)
        .join("game/citadel");
    let inf = fs::read_to_string(game.join("steam.inf"))?;
    let client = inf
        .lines()
        .find_map(|l| l.strip_prefix("ClientVersion="))
        .context("Missing ClientVersion")?
        .parse()?;
    let mut hashes = BTreeMap::new();
    for f in PACKAGES {
        hashes.insert(f.to_owned(), sha(&game.join(f))?);
    }
    hashes.insert("extractor".into(), sha(&vrf()?)?);
    Ok((
        game,
        Source {
            build: get("buildid")?.parse()?,
            client,
            hashes,
            revision: 1,
        },
    ))
}
#[derive(Serialize, Deserialize)]
pub struct Manifest {
    #[serde(default)]
    pub geometry_version: u32,
    pub source: Source,
    pub artifacts: BTreeMap<String, String>,
    pub layers: [usize; 8],
}
pub fn valid(dir: &Path, s: &Source) -> Result<Manifest> {
    let m: Manifest = read(&dir.join("manifest.json"))?;
    ensure!(
        m.geometry_version == geo::GEOMETRY_VERSION,
        "Outdated map geometry. Run prepare to rebuild"
    );
    ensure!(
        &m.source == s,
        "Cache belongs to another installation version"
    );
    for name in [
        "triangles",
        "nodes",
        "heroes.vdata",
        "misc.vdata",
        "abilities.vdata",
        "materials.json",
        "recipe.json",
    ] {
        ensure!(
            m.artifacts.get(name) == Some(&sha(&dir.join(name))?),
            "Corrupt cache artifact {name}"
        );
    }
    ensure!(
        m.layers[0] > 0 && m.layers[1] > 0 && m.layers[2] > 0,
        "Missing geometry"
    );
    Ok(m)
}
fn pointed_dir(home: &Path) -> Result<PathBuf> {
    let name = fs::read_to_string(home.join("current"))?;
    ensure!(
        name.starts_with("build-") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "Bad cache pointer"
    );
    Ok(home.join(name))
}
fn selected(home: &Path, s: &Source) -> Result<PathBuf> {
    let p = pointed_dir(home)?;
    valid(&p, s)?;
    Ok(p)
}
fn published(home: &Path, s: &Source) -> Result<(PathBuf, serde_json::Value)> {
    let dir = selected(home, s)?;
    let recipe = checked_recipe(&dir, s)?;
    Ok((dir, recipe))
}

fn checked_recipe(dir: &Path, s: &Source) -> Result<serde_json::Value> {
    let recipe: serde_json::Value = read(&dir.join("recipe.json"))?;
    let map = s
        .hashes
        .get("maps/dl_midtown.vpk")
        .context("Missing map digest")?;
    ensure!(
        &read::<Source>(&dir.join("complete.json"))? == s
            && recipe["unit_definition_sha256"]
                .as_str()
                .is_some_and(|v| v.len() == 64)
            && recipe["spawns"]["map_sha256"] == map.as_str()
            && recipe["source_geometry"] == read::<serde_json::Value>(&dir.join("digests.json"))?,
        "Stale extraction or incomplete recipe"
    );
    Ok(recipe)
}

#[derive(Clone, Debug)]
pub(crate) struct Generation {
    build: u64,
    generation: u128,
}

impl std::str::FromStr for Generation {
    type Err = &'static str;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        const EXPECTED: &str = "Expected build-<build>-<generation> in the ReplayLab home";
        let (build, generation) = name
            .strip_prefix("build-")
            .and_then(|s| s.split_once('-'))
            .ok_or(EXPECTED)?;
        let build = build.parse::<u64>().map_err(|_| EXPECTED)?;
        let generation = generation.parse::<u128>().map_err(|_| EXPECTED)?;
        if build == 0 || generation == 0 || name != format!("build-{build}-{generation}") {
            return Err(EXPECTED);
        }
        Ok(Self { build, generation })
    }
}

pub(crate) struct Study<'a> {
    pub home: &'a Path,
    pub source: Source,
    pub origin: Origin,
}

pub(crate) enum Origin {
    Installed(PathBuf),
    Prepared(Box<Prepared>),
}

pub(crate) struct Prepared {
    dir: PathBuf,
    manifest_hash: String,
    units: String,
    pub inventory: content::Prepared,
    pub actors: rig::Prepared,
    _reader: fs::File,
}

impl<'a> Study<'a> {
    pub(crate) fn open(home: &'a Path, prepared: Option<Generation>) -> Result<Self> {
        let Some(Generation { build, generation }) = prepared else {
            let (game, source) = identity()?;
            return Ok(Self {
                home,
                source,
                origin: Origin::Installed(game),
            });
        };
        let dir = home.join(format!("build-{build}-{generation}"));
        let reader = content::CacheLock::read(&home.join("build.lock"))?;
        ensure!(
            fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()),
            "Missing prepared generation {}",
            dir.display()
        );
        let source: Source = read(&dir.join("complete.json"))
            .with_context(|| format!("Incomplete prepared generation {}", dir.display()))?;
        ensure!(
            source.build == build,
            "Prepared generation has the wrong build"
        );
        valid(&dir, &source).context("Invalid prepared map")?;
        let recipe = checked_recipe(&dir, &source)?;
        scene_files(&dir).context("Incomplete prepared scene")?;
        let units = recipe["unit_definition_sha256"]
            .as_str()
            .context("Missing NPC digest")?
            .to_owned();
        npc::Catalog::prepared(home, &source, &units)?;
        let inventory = content::prepared(home, &source)?;
        let actors = rig::Prepared::open(home, &inventory.index)?;
        let saved = Prepared {
            manifest_hash: sha(&dir.join("manifest.json"))?,
            dir,
            units,
            inventory,
            actors,
            _reader: reader,
        };
        Ok(Self {
            home,
            source,
            origin: Origin::Prepared(Box::new(saved)),
        })
    }

    pub(crate) fn catalog(&self) -> Result<npc::Catalog> {
        match &self.origin {
            Origin::Installed(_) => {
                let catalog = npc::Catalog::training(self.home)?;
                ensure!(
                    catalog.source == self.source,
                    "Game changed before combat scan"
                );
                Ok(catalog)
            }
            Origin::Prepared(saved) => {
                npc::Catalog::prepared(self.home, &self.source, &saved.units)
            }
        }
    }

    pub(crate) fn map(&self) -> Result<PathBuf> {
        match &self.origin {
            Origin::Installed(_) => active(self.home, &self.source),
            Origin::Prepared(saved) => Ok(saved.dir.clone()),
        }
    }

    pub(crate) fn check(&self) -> Result<()> {
        match &self.origin {
            Origin::Installed(_) => {
                ensure!(identity()?.1 == self.source, "Game changed during study")
            }
            Origin::Prepared(saved) => {
                ensure!(
                    sha(&saved.dir.join("manifest.json"))? == saved.manifest_hash,
                    "Prepared map manifest changed"
                );
                valid(&saved.dir, &self.source)?;
                checked_recipe(&saved.dir, &self.source)?;
                self.catalog()?;
            }
        }
        Ok(())
    }
}

/// A normal read checks the BVH hashes and linked files. Explicit preparation
/// also compares every linked texture and mesh byte with the sealed export.
pub fn active(home: &Path, s: &Source) -> Result<PathBuf> {
    if let Ok((dir, _)) = published(home, s)
        && scene_files(&dir).is_ok()
    {
        return Ok(dir);
    }
    ensure!(&identity()?.1 == s, "Game changed before cache refresh");
    build(home, false, false)?;
    Ok(published(home, s)?.0)
}
fn reusable(home: &Path, s: &Source) -> Result<(PathBuf, serde_json::Value)> {
    let (dir, recipe) = published(home, s)?;
    verify_stage(&dir)?;
    Ok((dir, recipe))
}
fn check_catalogs(home: &Path, game: &Path, s: &Source, d: &Path) -> Result<npc::Catalog> {
    roster::Roster::from_cache(game, s, d)?;
    let catalog = npc::Catalog::prepare(home, game, s)?;
    rig::prepare(home, game, s, d, &catalog)?;
    Ok(catalog)
}
pub(crate) fn extract(
    tool: &Path,
    game: &Path,
    input: &str,
    filter: &str,
    out: &Path,
    mesh: bool,
) -> Result<()> {
    let mut c = Command::new(tool);
    c.arg("-i")
        .arg(game.join(input))
        .arg("--game")
        .arg(game)
        .arg("-f")
        .arg(filter)
        .arg("-o")
        .arg(out);
    if mesh {
        c.args([
            "--gltf_export_format",
            "gltf",
            "--gltf_export_materials",
            "--gltf_textures_adapt",
        ]);
    } else {
        c.arg("-d");
    }
    let log = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(out.join("extract.log"))?;
    let status = c.arg("-q").stdout(log.try_clone()?).stderr(log).status()?;
    ensure!(status.success(), "Extraction failed for {filter}");
    Ok(())
}
fn report_warnings<'a>(warnings: impl Iterator<Item = &'a str>) {
    for (index, warning) in warnings.enumerate() {
        if index == 3 {
            eprintln!("See recipe.json for additional extractor warnings.");
            break;
        }
        eprintln!("Extractor warning: {warning}");
    }
}
fn extract_definitions(v: &Path, game: &Path, d: &Path) -> Result<()> {
    for n in ["heroes", "misc", "abilities"] {
        let f = format!("{n}.vdata");
        extract(
            v,
            game,
            "pak01_dir.vpk",
            &format!("scripts/{f}_c"),
            d,
            false,
        )?;
        let p = d.join("scripts").join(&f);
        ensure!(p.metadata()?.len() > 1024, "Empty {f}");
        fs::rename(p, d.join(f))?;
    }
    Ok(())
}

fn compatible_export(before: &Source, after: &Source) -> bool {
    before.build != after.build
        && before.revision == after.revision
        && [
            "maps/dl_midtown.vpk",
            "extractor",
            "shaders_pc_dir.vpk",
            "shaders_vulkan_dir.vpk",
        ]
        .iter()
        .all(|&key| {
            before
                .hashes
                .get(key)
                .is_some_and(|hash| Some(hash) == after.hashes.get(key))
        })
}

pub(crate) fn previous_inventory(home: &Path, source: &Source) -> Result<content::Prepared> {
    let dir = pointed_dir(home)?;
    let prior: Source = read(&dir.join("complete.json"))?;
    ensure!(
        compatible_export(&prior, source),
        "No compatible previous export"
    );
    valid(&dir, &prior)?;
    content::prepared(home, &prior)
}

fn recover_export(home: &Path, source: &Source, game: &Path) -> Result<tempfile::TempDir> {
    let prior = pointed_dir(home)?;
    let manifest: Manifest = read(&prior.join("manifest.json"))?;
    ensure!(
        manifest.geometry_version == geo::GEOMETRY_VERSION
            && manifest.artifacts.get("recipe.json") == Some(&sha(&prior.join("recipe.json"))?),
        "No compatible map recipe"
    );
    let old = &manifest.source;
    let recipe = checked_recipe(&prior, old)?;
    let mut expected: BTreeMap<String, String> =
        serde_json::from_value(recipe["source_geometry"].clone())?;
    if old != source {
        ensure!(
            compatible_export(old, source) && crate::world::same_map(home, game, old, source)?,
            "Map inputs changed across builds"
        );
    }
    let stage = tempfile::Builder::new()
        .prefix("rebuild-")
        .tempdir_in(home)?;
    let target = stage.path();
    fs::create_dir(target.join("maps"))?;
    for name in scene_files(&prior)?
        .iter()
        .map(String::as_str)
        .chain(["extract.log"])
    {
        fs::copy(prior.join(name), target.join(name))?;
    }
    if old == source {
        for name in ["heroes.vdata", "abilities.vdata", "misc.vdata"] {
            fs::copy(prior.join(name), target.join(name))?;
        }
    } else {
        extract_definitions(&vrf()?, game, target)?;
        for name in ["heroes.vdata", "abilities.vdata", "misc.vdata"] {
            expected.insert(name.into(), sha(&target.join(name))?);
        }
    }
    ensure!(stage_hashes(target)? == expected, "Rebuild inputs changed");
    write(&target.join("digests.json"), &expected)?;
    write(&target.join("complete.json"), source)?;
    if old != source {
        eprintln!(
            "Verified unchanged Midtown dependencies from build {}. Refreshed definitions for build {}",
            old.build, source.build
        );
    }
    Ok(stage)
}

pub fn build(home: &Path, force: bool, extract_only: bool) -> Result<()> {
    use fs2::FileExt;
    fs::create_dir_all(home)?;
    let lock = fs::File::create(home.join("build.lock"))?;
    lock.try_lock_exclusive()?;
    let (game, s) = identity()?;
    if !force && let Ok((p, receipt)) = reusable(home, &s) {
        let catalog = check_catalogs(home, &game, &s, &p)?;
        ensure!(
            receipt["unit_definition_sha256"] == catalog.digest && identity()?.1 == s,
            "Unit definitions or game changed during preparation"
        );
        if let Some(warnings) = receipt["warnings"].as_array() {
            report_warnings(warnings.iter().filter_map(serde_json::Value::as_str));
        }
        eprintln!("Reused {}", p.display());
        return Ok(());
    }
    let v = vrf()?;
    let stage = home.join(format!("pending-{}", s.build));
    let old = read::<Source>(&stage.join("complete.json")).ok();
    let prior = old.as_ref() == Some(&s)
        && stage.join("extract.log").is_file()
        && verify_stage(&stage).is_ok();
    if !prior || force {
        let tmp = if !force && let Ok(copy) = recover_export(home, &s, &game) {
            eprintln!("Rebuilding from verified map inputs");
            copy
        } else {
            let tmp = tempfile::Builder::new().prefix("stage-").tempdir_in(home)?;
            let d = tmp.path();
            extract_definitions(&v, &game, d)?;
            extract(
                &v,
                &game,
                "maps/dl_midtown.vpk",
                "maps/dl_midtown.vmap_c",
                d,
                true,
            )?;
            ensure!(identity()?.1 == s, "Game changed during extraction");
            let digests = stage_hashes(d)?;
            write(&d.join("digests.json"), &digests)?;
            write(&d.join("complete.json"), &s)?;
            tmp
        };
        let d = tmp.path();
        ensure!(identity()?.1 == s, "Game changed while staging map inputs");
        if stage.exists() {
            fs::rename(
                &stage,
                home.join(format!(
                    "quarantine-{}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)?
                        .as_nanos()
                )),
            )?;
        }
        fs::rename(d, &stage)?;
    }
    if extract_only {
        println!("Verified extraction {}", stage.display());
        return Ok(());
    }
    let d = &stage;
    let catalog = check_catalogs(home, &game, &s, d)?;
    let spawns = spawns::scan(home, &catalog)?;
    let roster = heroes(d)?;
    let layers = crate::geo::build(d)?;
    let warnings = fs::read_to_string(d.join("extract.log"))?
        .lines()
        .filter(|l| {
            l.to_ascii_lowercase().contains("failed") || l.to_ascii_lowercase().contains("error")
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    report_warnings(warnings.iter().map(String::as_str));
    write(
        &d.join("recipe.json"),
        &serde_json::json!({
            "replaylab":env!("CARGO_PKG_VERSION"),"parser":"source2-demo 0.6.2","index_format":1,"geometry_version":geo::GEOMETRY_VERSION,
            "extractor_sha256":s.hashes["extractor"],"extractor_options":["gltf","materials","textures_adapt"],
            "capture":{"aspect":[16,9],"tick_hz":64,"preroll_ticks":128,"orb_margin_s":0.05,"pixel_review":true},
            "unit_definition_sha256":catalog.digest, "spawns":spawns,
            "warnings":warnings, "definitions":roster,"source_geometry":verify_stage(d)?
        }),
    )?;
    let mut artifacts = BTreeMap::new();
    for n in [
        "triangles",
        "nodes",
        "heroes.vdata",
        "misc.vdata",
        "abilities.vdata",
        "materials.json",
        "recipe.json",
    ] {
        artifacts.insert(n.to_string(), sha(&d.join(n))?);
    }
    ensure!(identity()?.1 == s, "Game changed during extraction");
    let tag = format!(
        "build-{}-{}",
        s.build,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    );
    write(
        &d.join("manifest.json"),
        &Manifest {
            geometry_version: geo::GEOMETRY_VERSION,
            source: s.clone(),
            artifacts,
            layers,
        },
    )?;
    valid(d, &s)?;
    let dest = home.join(&tag);
    fs::rename(d, &dest)?;
    let mut new = tempfile::NamedTempFile::new_in(home)?;
    new.write_all(tag.as_bytes())?;
    new.as_file().sync_all()?;
    ensure!(identity()?.1 == s, "Game changed before publication");
    new.persist(home.join("current"))?;
    eprintln!("Activated {} {layers:?}", dest.display());
    Ok(())
}
#[test]
fn libraries() {
    assert_eq!(
        values("\"path\" \"G:\\\\Steam Apps\"", "path")
            .next()
            .unwrap(),
        "G:\\Steam Apps"
    );
}

/// Follow only local files referenced by the two scene exports. Texture
/// inputs belong to the visual export, even though ray tracing never uses them.
#[derive(Deserialize)]
struct Scene {
    buffers: Vec<Buffer>,
    #[serde(default)]
    images: Vec<ImageLink>,
}
#[derive(Deserialize)]
struct Buffer {
    uri: String,
    #[serde(rename = "byteLength")]
    bytes: u64,
}
#[derive(Deserialize)]
struct ImageLink {
    uri: String,
}
fn scene_files(d: &Path) -> Result<std::collections::BTreeSet<String>> {
    let mut files = std::collections::BTreeSet::new();
    for scene in ["maps/dl_midtown.gltf", "maps/dl_midtown_physics.gltf"] {
        let doc: Scene = read(&d.join(scene))?;
        ensure!(
            !doc.buffers.is_empty() && !doc.images.is_empty(),
            "Missing buffers or materials in {scene}"
        );
        files.insert(scene.to_owned());
        let mut asset = |uri: &str, expected: Option<u64>| -> Result<()> {
            ensure!(
                !uri.is_empty() && !uri.contains(['/', '\\', ':']) && uri != "." && uri != "..",
                "Expected a local map asset"
            );
            let name = format!("maps/{uri}");
            let meta = fs::symlink_metadata(d.join(&name)).with_context(|| name.clone())?;
            ensure!(
                meta.is_file() && meta.len() > 0 && expected.is_none_or(|n| n == meta.len()),
                "Missing or incomplete map asset {name}"
            );
            files.insert(name);
            Ok(())
        };
        for b in doc.buffers {
            asset(&b.uri, Some(b.bytes))?;
        }
        for image in doc.images {
            asset(&image.uri, None)?;
        }
    }
    Ok(files)
}
fn stage_hashes(d: &Path) -> Result<BTreeMap<String, String>> {
    let mut names = scene_files(d)?;
    for n in ["heroes.vdata", "misc.vdata", "abilities.vdata"] {
        names.insert(n.to_string());
    }
    names
        .into_iter()
        .map(|name| {
            let path = d.join(&name);
            if name.ends_with(".png") {
                // A failed conversion can leave a nonempty but unreadable texture.
                image::open(&path).with_context(|| format!("Cannot decode {name}"))?;
            }
            Ok((name, sha(&path)?))
        })
        .collect()
}
fn verify_stage(d: &Path) -> Result<BTreeMap<String, String>> {
    let expected = read::<BTreeMap<String, String>>(&d.join("digests.json"))?;
    ensure!(stage_hashes(d)? == expected, "Staged export changed");
    Ok(expected)
}

pub fn heroes(d: &Path) -> Result<BTreeMap<u32, String>> {
    let mut names = BTreeMap::new();
    let mut current = None;
    for line in fs::read_to_string(d.join("heroes.vdata"))?.lines() {
        if let Some(raw) = line.strip_prefix("\thero_") {
            current = raw.split_whitespace().next().map(str::to_string)
        }
        if let Some(id) = line.strip_prefix("\t\tm_HeroID = ") {
            let raw = current.take().context("Missing hero identifier")?;
            let n = id.trim().parse::<u32>()?;
            if n != 0 {
                ensure!(names.insert(n, raw).is_none(), "Duplicate hero definition");
            }
        }
    }
    ensure!(!names.is_empty(), "No hero definitions. Check game schema.");
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source() -> Source {
        Source {
            build: 1,
            client: 1,
            revision: 1,
            hashes: BTreeMap::from([
                ("map".into(), "m1".into()),
                ("material".into(), "v1".into()),
                ("season".into(), "s1".into()),
            ]),
        }
    }
    fn write_fixture(root: &Path) -> Result<()> {
        let m = root.join("maps");
        fs::create_dir(&m)?;
        for name in ["heroes.vdata", "misc.vdata", "abilities.vdata"] {
            fs::write(root.join(name), name)?;
        }
        for name in ["dl_midtown", "dl_midtown_physics"] {
            fs::write(m.join(format!("{name}.bin")), b"AAAA")?;
            image::RgbImage::new(1, 1).save(m.join(format!("{name}.png")))?;
            write(
                &m.join(format!("{name}.gltf")),
                &serde_json::json!({
                    "buffers":[{"uri":format!("{name}.bin"),"byteLength":4}],
                    "images":[{"uri":format!("{name}.png")}]
                }),
            )?;
        }
        Ok(())
    }
    #[test]
    fn only_a_different_build_with_matching_map_extractor_and_shaders_can_reuse_a_scene() {
        let mut a = source();
        assert!(!compatible_export(&a, &a));
        let keys = [
            "maps/dl_midtown.vpk",
            "extractor",
            "shaders_pc_dir.vpk",
            "shaders_vulkan_dir.vpk",
        ];
        for key in keys {
            a.hashes.insert(key.to_string(), "old".into());
        }
        let mut b = a.clone();
        b.build += 1;
        b.client += 2;
        b.hashes.insert("pak01_dir.vpk".into(), "new".into());
        assert!(compatible_export(&a, &b));
        for key in keys {
            let mut changed = b.clone();
            changed.hashes.insert(key.to_string(), "different".into());
            assert!(!compatible_export(&a, &changed));
            changed.hashes.remove(key);
            assert!(!compatible_export(&a, &changed));
        }
        b.revision += 1;
        assert!(!compatible_export(&a, &b));
    }

    #[test]
    fn recovery_uses_only_intact_map_sources_even_when_derived_data_is_missing() -> Result<()> {
        let home = tempfile::tempdir()?;
        let root = home.path().join("build-1-2");
        fs::create_dir(&root)?;
        fs::write(home.path().join("current"), "build-1-2")?;
        write_fixture(&root)?;
        let mut s = source();
        s.hashes
            .insert("maps/dl_midtown.vpk".into(), "testmap".into());
        write(&root.join("complete.json"), &s)?;
        fs::write(root.join("extract.log"), "ok")?;
        let hashes = stage_hashes(&root)?;
        write(&root.join("digests.json"), &hashes)?;
        write(
            &root.join("recipe.json"),
            &serde_json::json!({
                "source_geometry":hashes,"unit_definition_sha256":"a".repeat(64),
                "spawns":{"map_sha256":"testmap"}
            }),
        )?;
        write(
            &root.join("manifest.json"),
            &Manifest {
                geometry_version: geo::GEOMETRY_VERSION,
                source: s.clone(),
                artifacts: BTreeMap::from([(
                    "recipe.json".into(),
                    sha(&root.join("recipe.json"))?,
                )]),
                layers: [1; 8],
            },
        )?;
        assert!(selected(home.path(), &s).is_err());
        let copy = recover_export(home.path(), &s, home.path())?;
        assert_eq!(verify_stage(copy.path())?, hashes);
        let mut changed = s.clone();
        changed.client += 1;
        assert!(recover_export(home.path(), &changed, home.path()).is_err());
        fs::write(root.join("maps/dl_midtown.bin"), b"BBBB")?;
        assert!(recover_export(home.path(), &s, home.path()).is_err());
        write(&root.join("digests.json"), &stage_hashes(&root)?)?;
        assert!(recover_export(home.path(), &s, home.path()).is_err());
        assert_eq!(verify_stage(copy.path())?, hashes);
        assert_eq!(pointed_dir(home.path())?, root);
        Ok(())
    }
    #[test]
    fn verify_images_physics_and_buffers_on_resume() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        write_fixture(root)?;
        let m = root.join("maps");
        let image = m.join("dl_midtown.png");
        let bytes = fs::read(&image)?;
        fs::write(&image, &bytes[..bytes.len() / 2])?;
        assert!(stage_hashes(root).is_err());
        fs::write(&image, bytes)?;
        let hashes = stage_hashes(root)?;
        assert_eq!(hashes.len(), 9);
        write(&root.join("digests.json"), &hashes)?;
        assert_eq!(verify_stage(root)?, hashes);
        for name in [
            "dl_midtown.png",
            "dl_midtown_physics.png",
            "dl_midtown.bin",
            "dl_midtown_physics.bin",
        ] {
            let p = m.join(name);
            let original = fs::read(&p)?;
            fs::remove_file(&p)?;
            assert!(verify_stage(root).is_err());
            fs::write(&p, b"ZZZZ")?;
            assert!(verify_stage(root).is_err());
            fs::write(&p, original)?;
        }
        fs::write(m.join("dl_midtown.bin"), b"BB")?;
        assert!(scene_files(root).is_err());
        fs::write(m.join("dl_midtown.bin"), b"AAAA")?;
        write(
            &m.join("dl_midtown.gltf"),
            &serde_json::json!({
                "buffers":[{"uri":"dl_midtown.bin","byteLength":4}],
                "images":[{"uri":"../heroes.vdata"}]
            }),
        )?;
        assert!(scene_files(root).is_err());
        Ok(())
    }
    #[test]
    fn invalidation_and_recovery() -> Result<()> {
        let h = tempfile::tempdir()?;
        let d = h.path().join("build-1");
        fs::create_dir(&d)?;
        let mut artifacts = BTreeMap::new();
        for n in [
            "triangles",
            "nodes",
            "heroes.vdata",
            "misc.vdata",
            "abilities.vdata",
            "materials.json",
            "recipe.json",
        ] {
            fs::write(d.join(n), n)?;
            artifacts.insert(n.to_string(), sha(&d.join(n))?);
        }
        let original = source();
        write(
            &d.join("manifest.json"),
            &Manifest {
                geometry_version: geo::GEOMETRY_VERSION,
                source: original.clone(),
                artifacts,
                layers: [1; 8],
            },
        )?;
        fs::write(h.path().join("current"), "build-1")?;
        ensure!(selected(h.path(), &original)? == d);
        let manifest = d.join("manifest.json");
        let current: serde_json::Value = read(&manifest)?;
        let mut old = current.clone();
        old.as_object_mut().unwrap().remove("geometry_version");
        write(&manifest, &old)?;
        assert!(selected(h.path(), &original).is_err());
        write(&manifest, &current)?;
        assert_eq!(selected(h.path(), &original)?, d);
        for key in ["map", "material", "season"] {
            let mut next = original.clone();
            next.hashes.insert(key.to_string(), "changed".to_string());
            assert!(selected(h.path(), &next).is_err());
        }
        let mut unknown = original.clone();
        unknown.revision += 1;
        assert!(selected(h.path(), &unknown).is_err());
        fs::create_dir(h.path().join("pending-2"))?;
        assert!(verify_stage(&h.path().join("pending-2")).is_err());
        assert_eq!(selected(h.path(), &original)?, d);
        fs::write(d.join("nodes"), "bad")?;
        assert!(selected(h.path(), &original).is_err());
        fs::write(h.path().join("current"), "../other")?;
        assert!(selected(h.path(), &original).is_err());
        Ok(())
    }
}
