//! Reuse a pixel comparison only after authenticating the complete input chain.
use crate::{client_depth::Pass, data, library};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::{env, fs, thread};

pub(super) struct Retained {
    folder: PathBuf,
    identity: String,
    job: Sha256,
}

pub(super) static PROGRAM: LazyLock<Option<[u8; 32]>> = LazyLock::new(|| program().ok());

fn program() -> Result<[u8; 32]> {
    #[cfg(target_os = "linux")]
    let path = PathBuf::from("/proc/self/exe");
    #[cfg(not(target_os = "linux"))]
    let path = env::current_exe()?;
    let size = fs::metadata(&path)?.len();
    let part = |i: u64| -> Result<_> {
        let start = size * i / 4;
        let length = size * (i + 1) / 4 - start;
        let mut file = fs::File::open(&path)?;
        file.seek(SeekFrom::Start(start))?;
        let mut reader = BufReader::with_capacity(256 * 1024, file.take(length));
        let mut hash = Sha256::new();
        ensure!(
            std::io::copy(&mut reader, &mut hash)? == length,
            "Short program read"
        );
        Ok(hash.finalize())
    };
    thread::scope(|scope| -> Result<_> {
        let chunks = (0..3)
            .map(|i| thread::Builder::new().spawn_scoped(scope, move || part(i)))
            .collect::<std::io::Result<Vec<_>>>()?;
        let last = part(3)?;
        let mut digest = Sha256::new();
        for chunk in chunks {
            digest.update(
                chunk
                    .join()
                    .map_err(|_| anyhow::anyhow!("Could not identify program"))??,
            );
        }
        digest.update(last);
        Ok(digest.finalize().into())
    })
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
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
                .create(&folder)?;
            #[cfg(not(unix))]
            fs::create_dir(&folder)?;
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
    fn confirmation(&self) -> Option<[u8; 32]> {
        let mut digest = Sha256::new();
        digest.update(PROGRAM.as_ref()?);
        digest.update(self.digest);
        Some(digest.finalize().into())
    }

    pub(super) fn matches(&self, folder: &Path, passes: &[Pass]) -> Result<bool> {
        if !self
            .file
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() == 32)
        {
            return Ok(false);
        }
        let Ok(stored) = fs::read(&self.file) else {
            return Ok(false);
        };
        ensure!(
            fs::read_dir(folder)?.count() == passes.len(),
            "Incomplete probe set"
        );
        for (i, pass) in passes.iter().enumerate() {
            pass.compressed(&folder.join(format!("{i}.z")), 1280 * 720 * 4)?;
        }
        Ok(self.confirmation().is_some_and(|digest| stored == digest))
    }

    pub(super) fn save(&self) -> Result<()> {
        let mut temp =
            tempfile::NamedTempFile::new_in(self.file.parent().context("Missing cache")?)?;
        temp.write_all(&self.confirmation().context("Unknown program")?)?;
        temp.persist(&self.file)?;
        Ok(())
    }
}
