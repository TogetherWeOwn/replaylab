use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

pub fn read(path: &Path) -> Result<Value> {
    serde_json::from_slice(&fs::read(path)?).with_context(|| format!("Read {}", path.display()))
}

pub fn save(path: &Path, value: &Value) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    serde_json::to_writer_pretty(&mut file, value)?;
    writeln!(file)?;
    file.persist_noclobber(path)?;
    Ok(())
}

pub fn sha(path: &Path) -> Result<String> {
    let mut digest = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

pub fn home() -> Result<PathBuf> {
    if let Some(dir) = env::var_os("REPLAYLAB_HOME") {
        ensure!(!dir.is_empty(), "Empty REPLAYLAB_HOME");
        return Ok(std::path::absolute(dir)?);
    }
    let base = PathBuf::from(
        env::var_os("LOCALAPPDATA")
            .or_else(|| env::var_os("HOME"))
            .context("Missing data root")?,
    )
    .join("ReplayLab");
    let settings = base.join("paths.json");
    if !settings.try_exists()? {
        return Ok(base);
    }
    let dir = PathBuf::from(
        read(&settings)?["data"]
            .as_str()
            .context("Missing data path")?,
    );
    ensure!(dir.is_absolute(), "Expected absolute data path");
    Ok(dir)
}

/// A detached job retains the recorded digest. If the demo is still local,
/// compare its contents once per match on each verification pass.
pub fn verify_recording(
    seen: &mut std::collections::BTreeMap<u64, String>,
    mid: u64,
    digest: &str,
) -> Result<()> {
    if let std::collections::btree_map::Entry::Vacant(slot) = seen.entry(mid) {
        let demo = home()?.join(format!("library/{mid}/{mid}.dem"));
        let actual = if demo.try_exists()? {
            sha(&demo)?
        } else {
            digest.to_owned()
        };
        slot.insert(actual);
    }
    ensure!(
        seen[&mid] == digest,
        "Local recording differs from event receipt"
    );
    Ok(())
}

fn varint(bytes: &mut &[u8]) -> Result<u64> {
    let mut n = 0;
    for shift in (0..64).step_by(7) {
        let (&b, tail) = bytes.split_first().context("Truncated replay header")?;
        *bytes = tail;
        ensure!(shift < 63 || b < 2, "Malformed header");
        n |= u64::from(b & 127) << shift;
        if b < 128 {
            return Ok(n);
        }
    }
    bail!("Malformed header")
}

pub fn header(path: &Path) -> Result<u32> {
    let mut data = Vec::new();
    fs::File::open(path)?.take(65536).read_to_end(&mut data)?;
    ensure!(data.starts_with(b"PBDEMS2\0"), "Expected a Source 2 replay");
    let mut bytes = data.get(16..).context("Truncated replay")?;
    ensure!(varint(&mut bytes)? == 1, "Expected a demo file header");
    varint(&mut bytes)?;
    let len = usize::try_from(varint(&mut bytes)?)?;
    bytes = bytes.get(..len).context("Truncated header")?;
    let mut seen = [false; 16];
    let mut client = None;
    while !bytes.is_empty() {
        let tag = varint(&mut bytes)?;
        let key = tag >> 3;
        ensure!(key > 0, "Invalid field");
        if matches!(key, 1 | 6 | 15) {
            ensure!(
                !std::mem::replace(&mut seen[key as usize], true),
                "Ambiguous demo"
            );
        }
        let length = match tag & 7 {
            0 => {
                varint(&mut bytes)?;
                0
            }
            1 => 8,
            2 => usize::try_from(varint(&mut bytes)?)?,
            5 => 4,
            _ => bail!("Unknown header field"),
        };
        let (field, tail) = bytes
            .split_at_checked(length)
            .context("Invalid field size")?;
        bytes = tail;
        if key == 1 {
            ensure!(tag == 10 && field == b"PBDEMS2\0", "Wrong replay signature")
        }
        if key == 6 {
            ensure!(tag == 50, "Invalid game directory");
            let path = std::str::from_utf8(field)?
                .strip_suffix("/citadel")
                .context("Wrong game directory")?;
            let digits = path
                .rsplit('/')
                .next()
                .unwrap()
                .strip_prefix("citadel_v")
                .context("Missing client")?;
            ensure!(digits.bytes().all(|c| c.is_ascii_digit()), "Bad client");
            client = Some(digits.parse::<u32>()?);
        }
    }
    ensure!(seen[1], "Missing replay signature");
    client.filter(|v| *v > 0).context("Missing client version")
}

#[derive(Deserialize, Debug)]
pub struct Recording {
    pub match_id: u32,
    pub client: u32,
    pub bytes: u64,
    pub sha256: String,
    #[serde(default)]
    pub hero_ids: Vec<u32>,
}

pub fn local(root: &Path) -> Result<Vec<Recording>> {
    let dir = root.join("library");
    if !dir.try_exists()? {
        return Ok(vec![]);
    }
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .bytes()
            .all(|b| b.is_ascii_digit())
            && path.join("verified.json").is_file()
        {
            paths.push(path)
        }
    }
    paths.sort_unstable();
    paths
        .into_iter()
        .rev()
        .map(|dir| {
            let r: Recording = serde_json::from_value(read(&dir.join("verified.json"))?)?;
            let demo = dir.join(format!("{}.dem", r.match_id));
            ensure!(
                dir.ends_with(r.match_id.to_string())
                    && demo.metadata()?.len() == r.bytes
                    && header(&demo)? == r.client,
                "Wrong or incomplete replay {}",
                r.match_id
            );
            Ok(r)
        })
        .collect()
}

pub fn profiles() -> Result<Vec<(u64, u64)>> {
    let modules: Value =
        serde_json::from_str(include_str!("../../native_replay/client_modules.json"))?;
    Ok(modules["variants"]
        .as_array()
        .context("Missing variants")?
        .iter()
        .filter_map(|v| {
            let p = &v["extended_build"];
            Some((p["build"].as_u64()?, p["version"].as_u64()?))
        })
        .collect())
}

pub fn build_dir(root: &Path, build: &str) -> Result<PathBuf> {
    ensure!(
        build.len() <= 19 && !build.starts_with('0') && build.parse::<u64>()?.to_string() == build,
        "Invalid saved build"
    );
    let path = root.join("Studio/builds").join(build);
    ensure!(
        path.join("manifest.json").is_file(),
        "Missing saved build {build}"
    );
    Ok(path)
}

pub fn native(root: &Path, build: &str) -> Result<Command> {
    program(root, build, "replaylab.exe")
}
pub fn program(root: &Path, build: &str, name: &str) -> Result<Command> {
    let mut cmd = Command::new(env::current_exe()?.with_file_name(name));
    cmd.env("REPLAYLAB_HOME", root);
    if build != "installed" {
        cmd.env("STEAM_ROOT", build_dir(root, build)?);
    }
    Ok(cmd)
}

pub fn json_output(cmd: &mut Command) -> Result<Value> {
    let out = cmd.output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let offset = out
        .stdout
        .iter()
        .position(|b| *b == b'{')
        .context("Missing native report")?;
    Ok(serde_json::from_slice(&out.stdout[offset..])?)
}
