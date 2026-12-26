use crate::library::{build_dir, native, read, save, sha};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn doctor(root: &Path, build: &str) -> Result<(PathBuf, Value)> {
    let out = native(root, build)?.arg("doctor").output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::str::from_utf8(&out.stdout)?;
    let dir = Path::new(
        text.lines()
            .find_map(|s| s.strip_prefix("Game "))
            .context("Missing game path")?,
    )
    .parent()
    .context("Missing parent")?
    .canonicalize()?;
    let info: Value = serde_json::from_str(&text[text.find('{').context("Missing source")?..])?;
    if build != "installed" {
        ensure!(
            dir == build_dir(root, build)?
                .join("steamapps/common/Deadlock/game")
                .canonicalize()?
                && info["build"]
                    .as_u64()
                    .is_some_and(|v| v.to_string() == build),
            "Wrong saved game"
        );
    }
    Ok((dir, info))
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

fn stock(rel: &Path) -> bool {
    let extension = rel.extension().and_then(|s| s.to_str()).unwrap_or("");
    let name = rel.file_name().unwrap().to_string_lossy();
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "dll"
            | "exe"
            | "vpk"
            | "gi"
            | "signatures"
            | "ttf"
            | "otf"
            | "webm"
            | "res"
            | "conf"
            | "bmp"
    ) || matches!(name.as_ref(), "steam.inf" | "steam_appid.txt")
        || (rel.parent().is_some_and(|p| p.ends_with("cfg"))
            && !["user_", "machine_", "autoexec"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            && matches!(extension, "cfg" | "vcfg" | "vdf"))
        || (rel.iter().any(|p| p == "resource") && extension == "txt")
}

fn gather(game: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let path = game.join(rel);
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if linked(&meta) {
        return Ok(());
    }
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            let child = rel.join(entry?.file_name());
            if child.iter().count() == 2
                && ["replays", "save", "rpt", "tools"]
                    .iter()
                    .any(|s| child.ends_with(s))
            {
                continue;
            }
            gather(game, &child, out)?;
        }
    } else if meta.is_file() && stock(rel) {
        out.push(rel.to_owned())
    }
    Ok(())
}

fn files(game: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for dir in ["bin", "core", "citadel"] {
        gather(game, Path::new(dir), &mut files)?
    }
    let mut regional = vec![PathBuf::from("citadel_lv/maps/ui/hero_prefabs/drifter.vpk")];
    for language in "brazilian czech french german indonesian italian japanese koreana latam polish russian schinese spanish thai turkish ukrainian".split_whitespace(){
        for name in ["pak01_dir.vpk","pak01_000.vpk"]{
            regional.push(PathBuf::from(format!("citadel_{language}/{name}")));
        }
    }
    for rel in regional {
        if rel
            .ancestors()
            .all(|p| game.join(p).symlink_metadata().is_ok_and(|m| !linked(&m)))
            && game.join(&rel).is_file()
        {
            files.push(rel)
        }
    }
    files.sort();
    Ok(files)
}

pub fn verify(root: &Path, build: &str) -> Result<u64> {
    let dir = build_dir(root, build)?.canonicalize()?;
    let manifest = read(&dir.join("manifest.json"))?;
    for (rel, digest) in manifest["files"]
        .as_object()
        .context("Missing build files")?
    {
        let path = dir.join(rel).canonicalize()?;
        ensure!(
            path.starts_with(&dir) && sha(&path)? == *digest,
            "Changed file {rel}"
        );
    }
    ensure!(
        doctor(root, build)?.1 == manifest["source"],
        "Snapshot identity changed"
    );
    manifest["bytes"].as_u64().context("Missing build size")
}

pub fn archive(root: &Path) -> Result<u64> {
    let (game, source) = doctor(root, "installed")?;
    let key = source["build"]
        .as_u64()
        .context("Missing build ID")?
        .to_string();
    let builds = root.join("Studio/builds");
    let target = builds.join(&key);
    if target.try_exists()? {
        return verify(root, &key);
    }
    fs::create_dir_all(&builds)?;
    let items = files(&game)?;
    let mut total = 0u64;
    for rel in &items {
        total = total
            .checked_add(game.join(rel).metadata()?.len())
            .context("Build size overflow")?;
    }
    ensure!(
        fs2::available_space(&builds)?.saturating_sub(total) > 1 << 30,
        "Insufficient space for snapshot"
    );
    let stage = tempfile::tempdir_in(&builds)?;
    let dest = stage.path().join("steamapps/common/Deadlock/game");
    fs::create_dir_all(&dest)?;
    let manifest = "steamapps/appmanifest_1422450.acf";
    fs::write(
        stage.path().join(manifest),
        format!(
            "\"AppState\"\n{{\n\t\"appid\"\t\t\"1422450\"\n\t\"StateFlags\"\t\t\"4\"\n\t\"buildid\"\t\t\"{key}\"\n\t\"TargetBuildID\"\t\t\"{key}\"\n\t\"installdir\"\t\t\"Deadlock\"\n}}\n"
        ),
    )?;
    let mut hashes = json!({manifest:sha(&stage.path().join(manifest))?});
    for rel in items {
        let from = game.join(&rel);
        let to = dest.join(rel);
        fs::create_dir_all(to.parent().unwrap())?;
        fs::copy(&from, &to)?;
        let digest = sha(&to)?;
        ensure!(sha(&from)? == digest, "Source changed during backup");
        hashes[to
            .strip_prefix(stage.path())?
            .to_str()
            .context("Invalid game path")?
            .replace('\\', "/")] = json!(digest);
    }
    ensure!(
        doctor(root, "installed")?.1 == source,
        "Game updated during backup"
    );
    save(
        &stage.path().join("manifest.json"),
        &json!({"source":source,"files":hashes,"bytes":total}),
    )?;
    fs::rename(stage.path(), target)?;
    Ok(total)
}

#[test]
fn archive_excludes_settings_and_nonstock_regions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let game = dir.path();
    let keep = [
        "citadel/pak01_dir.vpk",
        "citadel/cfg/default.cfg",
        "citadel_italian/pak01_000.vpk",
        "citadel_lv/maps/ui/hero_prefabs/drifter.vpk",
    ];
    for name in keep.into_iter().chain([
        "citadel/cfg/user_config.cfg",
        "core/cfg/autoexec.cfg",
        "bin/tools/private.dll",
        "citadel/replays/other.vpk",
        "citadel_custom/pak01_dir.vpk",
        "citadel_italian/pak01_001.vpk",
    ]) {
        let file = game.join(name);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, b"fixture")?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(game.join("citadel"), game.join("citadel_french"))?;
    let mut expected = keep.map(PathBuf::from);
    expected.sort();
    assert_eq!(files(game)?, expected);
    Ok(())
}
