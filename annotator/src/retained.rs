//! Reuse a pixel comparison only after authenticating the complete input chain.
use crate::{data, library};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::{env, fs, thread};

pub(super) struct Retained {
    folder: PathBuf,
    identity: String,
    job: Sha256,
}

fn program() -> Result<[u8; 32]> {
    #[cfg(target_os = "linux")]
    let bytes = fs::read("/proc/self/exe")?;
    #[cfg(not(target_os = "linux"))]
    let bytes = fs::read(env::current_exe()?)?;
    let mut digest = Sha256::new();
    thread::scope(|scope| -> Result<_> {
        let chunks = bytes
            .chunks(bytes.len().div_ceil(4))
            .map(|chunk| thread::Builder::new().spawn_scoped(scope, move || Sha256::digest(chunk)))
            .collect::<std::io::Result<Vec<_>>>()?;
        for chunk in chunks {
            digest.update(
                chunk
                    .join()
                    .map_err(|_| anyhow::anyhow!("Could not identify program"))?,
            );
        }
        Ok(())
    })?;
    Ok(digest.finalize().into())
}

impl Retained {
    pub(super) fn open(root: &Path, job: &Path) -> Result<Self> {
        let job = job.canonicalize()?;
        ensure!(
            root.canonicalize()? == job.join("dataset")
                && job.join("job.json").is_file()
                && !job.join("active.json").try_exists()?
                && !job.join("waves").try_exists()?
                && !root.join("revision.json").try_exists()?,
            "Check staged, archived and revised captures directly"
        );
        let variable = if cfg!(windows) {
            "LOCALAPPDATA"
        } else {
            "XDG_CACHE_HOME"
        };
        let base = PathBuf::from(env::var_os(variable).context("No private cache")?);
        ensure!(base.is_absolute(), "Expected an absolute cache path");
        let base = base.canonicalize()?;
        let folder = base.join("ReplayLab-verified");
        ensure!(
            !folder.starts_with(&job) && !job.starts_with(&folder),
            "Cache overlaps job"
        );
        if !folder.try_exists()? {
            let mut dir = fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
            dir.create(&folder)?;
        }
        ensure!(
            folder.canonicalize()? == folder && folder.symlink_metadata()?.is_dir(),
            "Invalid cache"
        );
        #[cfg(unix)]
        ensure!(
            std::os::unix::fs::PermissionsExt::mode(&folder.metadata()?.permissions()) & 0o077 == 0,
            "Shared cache"
        );
        let mut digest = Sha256::new();
        digest.update(program()?);
        let identity = data::hash(job.as_os_str().as_encoded_bytes());
        digest.update(&identity);
        for path in [
            "job.json",
            "work/render-classes.json",
            "work/inputs.json",
            "dataset/classes.json",
            "dataset/id-map.json",
            "dataset/report.json",
            "dataset/data.yaml",
            "dataset/review-classes.json",
            "dataset/events.json",
            "dataset/audit.jsonl",
            "dataset/replaylab-review.json",
        ] {
            let file = job.join(path);
            if file.try_exists()? {
                digest.update([1]);
                digest.update(library::sha(&file)?);
            } else {
                digest.update([0]);
            }
        }
        Ok(Self {
            folder,
            identity,
            job: digest,
        })
    }

    pub(super) fn entry(&self, source: &Path, mid: u32, id: &str, inputs: &[u8]) -> Result<Entry> {
        let batch = source.ancestors().nth(2).context("No recorded batch")?;
        let work = batch.parent().context("No camera plan")?;
        let mut digest = self.job.clone();
        digest.update(library::sha(&work.join(format!("cameras-{mid}.json")))?);
        digest.update(library::sha(&batch.join("batch.json"))?);
        digest.update(inputs);
        Ok(Entry {
            file: self
                .folder
                .join(data::hash(format!("{}-{id}", self.identity).as_bytes())),
            digest: digest.finalize().into(),
        })
    }
}

pub(super) struct Entry {
    file: PathBuf,
    digest: [u8; 32],
}

impl Entry {
    pub(super) fn matches(&self) -> bool {
        self.file
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() == 32)
            && fs::read(&self.file).is_ok_and(|stored| stored == self.digest)
    }

    pub(super) fn save(&self) -> Result<()> {
        let mut temp =
            tempfile::NamedTempFile::new_in(self.file.parent().context("Missing cache")?)?;
        temp.write_all(&self.digest)?;
        temp.persist(&self.file)?;
        Ok(())
    }
}
