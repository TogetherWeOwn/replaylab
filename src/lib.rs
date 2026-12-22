//! Local settings shared by the replay utility and the still-image companion.
//! Explicit environment overrides take priority for isolated studies.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Paths {
    data: PathBuf,
    extractor: PathBuf,
}

fn profile() -> Result<PathBuf> {
    Ok(
        PathBuf::from(env::var_os("LOCALAPPDATA").context("Missing LOCALAPPDATA")?)
            .join("ReplayLab"),
    )
}

fn settings(root: &Path) -> Result<Option<Paths>> {
    let path = root.join("paths.json");
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("Read ReplayLab paths.json"),
    };
    let p: Paths = serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
        .with_context(|| format!("Invalid ReplayLab settings in {}", path.display()))?;
    ensure!(
        p.data.is_absolute() && p.extractor.is_absolute(),
        "Use absolute data and extractor paths in ReplayLab paths.json"
    );
    Ok(Some(p))
}

pub fn home() -> Result<PathBuf> {
    if let Some(h) = env::var_os("REPLAYLAB_HOME") {
        ensure!(!h.is_empty(), "Empty REPLAYLAB_HOME");
        return Ok(h.into());
    }
    let base = profile()?;
    Ok(settings(&base)?.map_or(base, |p| p.data))
}

pub fn extractor() -> Result<Option<PathBuf>> {
    if let Some(v) = env::var_os("REPLAYLAB_VRF") {
        ensure!(!v.is_empty(), "Empty REPLAYLAB_VRF");
        return Ok(Some(v.into()));
    }
    Ok(settings(&profile()?)?.map(|p| p.extractor))
}

#[test]
fn no_settings_is_distinct_from_damaged_settings() -> Result<()> {
    let root = tempfile::tempdir()?;
    let out = root.path().join("paths.json");
    assert!(settings(root.path())?.is_none());
    for bad in ["{", "{}", r#"{"data":"relative","extractor":"tool.exe"}"#] {
        fs::write(&out, bad)?;
        assert!(settings(root.path()).is_err());
    }
    let data = root.path().join("local data");
    let extractor = root.path().join("Source2Viewer-CLI.exe");
    let config = serde_json::json!({"data":data,"extractor":extractor});
    fs::write(&out, format!("\u{feff}{config}"))?;
    let p = settings(root.path())?.unwrap();
    assert_eq!(p.data, data);
    assert_eq!(p.extractor, extractor);
    Ok(())
}
