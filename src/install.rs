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
    let v = std::env::var_os("REPLAYLAB_VRF")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::split_paths(&std::env::var_os("PATH")?)
                .map(|p| p.join("Source2Viewer-CLI.exe"))
                .find(|p| p.is_file())
        })
        .context("Install Source2Viewer-CLI and set REPLAYLAB_VRF")?;
    Ok(v.canonicalize()?)
}
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct Source {
    pub build: u64,
    pub client: u32,
    pub hashes: BTreeMap<String, String>,
    pub revision: u32,
}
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
    for f in [
        "maps/dl_midtown.vpk",
        "steam.inf",
        "pak01_dir.vpk",
        "shaders_pc_dir.vpk",
        "shaders_vulkan_dir.vpk",
    ] {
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
pub fn active(home: &Path, s: &Source) -> Result<PathBuf> {
    let name = fs::read_to_string(home.join("current"))?;
    ensure!(
        name.starts_with("build-") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "Bad cache pointer"
    );
    let p = home.join(name);
    valid(&p, s)?;
    Ok(p)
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
pub fn build(home: &Path, force: bool, extract_only: bool) -> Result<()> {
    use fs2::FileExt;
    fs::create_dir_all(home)?;
    let lock = fs::File::create(home.join("build.lock"))?;
    lock.try_lock_exclusive()?;
    let (game, s) = identity()?;
    if !force && let Ok(p) = active(home, &s) {
        println!("Reused {}", p.display());
        return Ok(());
    }
    let v = vrf()?;
    let stage = home.join(format!("pending-{}", s.build));
    let old = read::<Source>(&stage.join("complete.json")).ok();
    let prior = old.as_ref() == Some(&s) && verify_stage(&stage).is_ok();
    if !prior || force {
        let tmp = tempfile::Builder::new().prefix("stage-").tempdir_in(home)?;
        let d = tmp.path();
        for n in ["heroes", "misc", "abilities"] {
            let f = format!("{n}.vdata");
            extract(
                &v,
                &game,
                "pak01_dir.vpk",
                &format!("scripts/{f}_c"),
                d,
                false,
            )?;
            let p = d.join("scripts").join(&f);
            ensure!(p.metadata()?.len() > 1024, "Empty {f}");
            fs::rename(p, d.join(f))?;
        }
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
    let roster = heroes(d)?;
    let layers = crate::geo::build(d)?;
    let warnings = fs::read_to_string(d.join("extract.log"))?
        .lines()
        .filter(|l| {
            l.to_ascii_lowercase().contains("failed") || l.to_ascii_lowercase().contains("error")
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if !warnings.is_empty() {
        eprintln!(
            "{} extractor warnings. Review recipe.json before using visual assets.",
            warnings.len()
        );
    }
    write(
        &d.join("recipe.json"),
        &serde_json::json!({
            "replaylab":env!("CARGO_PKG_VERSION"),"parser":"source2-demo 0.6.2","index_format":1,"geometry_version":geo::GEOMETRY_VERSION,
            "extractor_sha256":s.hashes["extractor"],"extractor_options":["gltf","materials","textures_adapt"],
            "capture":{"aspect":[16,9],"tick_hz":64,"preroll_ticks":128,"orb_margin_s":0.05,"pixel_review":true},
            "warnings":warnings, "definitions":roster,"source_geometry":stage_hashes(d)?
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
    new.persist(home.join("current"))?;
    println!("Activated {} {layers:?}", dest.display());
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

fn stage_hashes(d: &Path) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    for n in [
        "heroes.vdata",
        "misc.vdata",
        "abilities.vdata",
        "maps/dl_midtown.gltf",
    ] {
        files.insert(n.to_string(), sha(&d.join(n))?);
    }
    for e in fs::read_dir(d.join("maps"))? {
        let p = e?.path();
        if p.extension().is_some_and(|e| e == "bin") {
            files.insert(
                p.file_name().unwrap().to_string_lossy().to_string(),
                sha(&p)?,
            );
        }
    }
    ensure!(files.len() > 4, "Missing scene buffers");
    Ok(files)
}
fn verify_stage(d: &Path) -> Result<()> {
    ensure!(
        stage_hashes(d)? == read::<BTreeMap<String, String>>(&d.join("digests.json"))?,
        "Staged export changed"
    );
    Ok(())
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
        ensure!(active(h.path(), &original)? == d);
        let manifest = d.join("manifest.json");
        let current: serde_json::Value = read(&manifest)?;
        let mut old = current.clone();
        old.as_object_mut().unwrap().remove("geometry_version");
        write(&manifest, &old)?;
        assert!(active(h.path(), &original).is_err());
        write(&manifest, &current)?;
        assert_eq!(active(h.path(), &original)?, d);
        for key in ["map", "material", "season"] {
            let mut next = original.clone();
            next.hashes.insert(key.to_string(), "changed".to_string());
            assert!(active(h.path(), &next).is_err());
        }
        let mut unknown = original.clone();
        unknown.revision += 1;
        assert!(active(h.path(), &unknown).is_err());
        fs::create_dir(h.path().join("pending-2"))?;
        assert!(verify_stage(&h.path().join("pending-2")).is_err());
        assert_eq!(active(h.path(), &original)?, d);
        fs::write(d.join("nodes"), "bad")?;
        assert!(active(h.path(), &original).is_err());
        fs::write(h.path().join("current"), "../other")?;
        assert!(active(h.path(), &original).is_err());
        Ok(())
    }
}
