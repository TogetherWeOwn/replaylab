use crate::{install, read};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Deserialize, PartialEq)]
struct Receipt {
    match_id: u32,
    client: u32,
    sha256: String,
}

pub(crate) struct Recording {
    pub(crate) path: PathBuf,
    receipt: Receipt,
}

impl Recording {
    pub(super) fn for_analysis(home: &Path, mid: u32) -> Result<Self> {
        let path = home
            .join("library")
            .join(mid.to_string())
            .join("verified.json");
        let receipt: Receipt = read(&path)?;
        Self::open(home, mid, receipt.client)
    }

    pub(crate) fn open(home: &Path, mid: u32, client: u32) -> Result<Self> {
        let dir = home.join("library").join(mid.to_string());
        let path = dir.join(format!("{mid}.dem"));
        let receipt: Receipt = read(&dir.join("verified.json"))
            .with_context(|| format!("Read verified match {mid}"))?;
        ensure!(receipt.match_id == mid, "Wrong match in receipt for {mid}");
        ensure!(
            receipt.client == client,
            "Match {mid} needs client {}, selected build has client {client}",
            receipt.client
        );
        ensure!(install::sha(&path)? == receipt.sha256, "Recording changed");
        Ok(Self { path, receipt })
    }

    pub(crate) fn digest(&self) -> &str {
        &self.receipt.sha256
    }

    pub(crate) fn match_id(&self) -> u32 {
        self.receipt.match_id
    }

    pub(crate) fn client(&self) -> u32 {
        self.receipt.client
    }

    pub(crate) fn check(&self) -> Result<()> {
        ensure!(
            read::<Receipt>(&self.path.with_file_name("verified.json"))? == self.receipt,
            "Recording receipt changed during replay study"
        );
        ensure!(
            install::sha(&self.path)? == self.digest(),
            "Recording changed during replay study"
        );
        Ok(())
    }
}

#[test]
fn match_client_and_bytes_must_agree_throughout_a_study() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let dir = home.join("library/7");
    std::fs::create_dir_all(&dir)?;
    let demo = dir.join("7.dem");
    std::fs::write(&demo, b"recorded")?;
    let digest = install::sha(&demo)?;
    let stamp = |mid: u32, client: u32| {
        crate::write(
            &dir.join("verified.json"),
            &serde_json::json!({"match_id":mid,"client":client,"sha256":digest}),
        )
    };
    stamp(7, 6938)?;
    let saved = Recording::open(home, 7, 6938)?;
    saved.check()?;
    assert!(Recording::open(home, 7, 6950).is_err());
    stamp(8, 6938)?;
    assert!(Recording::open(home, 7, 6938).is_err());
    assert!(saved.check().is_err());
    stamp(7, 6950)?;
    assert!(saved.check().is_err());
    stamp(7, 6938)?;
    std::fs::write(&demo, b"modified")?;
    assert!(Recording::open(home, 7, 6938).is_err());
    assert!(saved.check().is_err());
    Ok(())
}
