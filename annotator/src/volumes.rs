//! Bound temporary disk use and preserve each image with its labels on one upload.
use super::{Manifest, checked, validate};
use crate::data;
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use zip::{ZipWriter, write::SimpleFileOptions};

// Keep our archives below both the smallest Platform archive limit and ZIP32.
pub const PAYLOAD: u64 = 3_800_000_000;
const MAX_IMAGES: usize = 30_000;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Totals {
    pub counts: [usize; 3],
    pub annotations: usize,
    pub labeled: usize,
}

impl From<&Manifest> for Totals {
    fn from(m: &Manifest) -> Self {
        Self {
            counts: m.counts,
            annotations: m.annotations,
            labeled: m.labeled,
        }
    }
}

struct Pair {
    split: String,
    id: String,
    image: String,
    labels: String,
}

#[derive(Default)]
struct Volume {
    pairs: Vec<Pair>,
    bytes: u64,
    through: Totals,
}

pub struct Plan {
    pub manifest: Manifest,
    root: PathBuf,
    yaml: Vec<u8>,
    parts: Vec<Volume>,
}

impl Plan {
    pub fn read(folder: &Path, limit: u64) -> Result<Self> {
        let root = data::dataset(folder).canonicalize()?;
        let mut parts = vec![Volume::default()];
        let mut yaml = Vec::new();
        let mut total = Totals::default();
        let manifest = validate(
            folder,
            |name, bytes| {
                if name == "data.yaml" {
                    yaml.extend_from_slice(bytes);
                }
                Ok(())
            },
            |row, size, labels| {
                let footprint = size + 512 + 4 * row.id.len() as u64;
                ensure!(
                    footprint <= limit && row.id.len() <= 980,
                    "A single image pair exceeds the upload limits"
                );
                let part = parts.last_mut().unwrap();
                let part = if part.bytes + footprint > limit || part.pairs.len() == MAX_IMAGES {
                    parts.push(Volume::default());
                    parts.last_mut().unwrap()
                } else {
                    part
                };
                part.bytes += footprint;
                total.counts[match row.split.as_str() {
                    "train" => 0,
                    "val" => 1,
                    _ => 2,
                }] += 1;
                total.labeled += usize::from(labels > 0);
                total.annotations += labels;
                part.through = total;
                part.pairs.push(Pair {
                    split: row.split.clone(),
                    id: row.id.clone(),
                    image: row.image.clone(),
                    labels: row.labels.clone(),
                });
                Ok(())
            },
        )?;
        ensure!(
            !yaml.is_empty()
                && total == Totals::from(&manifest)
                && data::dataset(folder).canonicalize()? == root,
            "Export changed during upload planning"
        );
        Ok(Self {
            manifest,
            root,
            yaml,
            parts,
        })
    }

    pub fn checkpoints(&self) -> Vec<Totals> {
        self.parts.iter().map(|p| p.through).collect()
    }

    pub fn only_split(&self, n: usize) -> Option<&str> {
        let pairs = &self.parts[n].pairs;
        let split = pairs.first()?.split.as_str();
        pairs.iter().all(|p| p.split == split).then_some(split)
    }

    pub fn remaining_bytes(&self, first: usize) -> u64 {
        self.parts
            .iter()
            .skip(first)
            .map(|p| p.bytes + self.yaml.len() as u64 + 512)
            .sum()
    }

    pub fn write(&self, n: usize, output: &Path) -> Result<()> {
        let part = &self.parts[n];
        let mut zip = ZipWriter::new(fs::File::create_new(output)?);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for pair in &part.pairs {
            for (prefix, extension, hash) in [
                ("images", "png", &pair.image),
                ("labels", "txt", &pair.labels),
            ] {
                let name = format!("{prefix}/{}/{}.{extension}", pair.split, pair.id);
                let bytes = checked(&self.root, &name, hash)?;
                zip.start_file(name, options)?;
                zip.write_all(&bytes)?;
            }
        }
        zip.start_file("data.yaml", options)?;
        zip.write_all(&self.yaml)?;
        let file = zip.finish()?;
        file.sync_all()?;
        ensure!(
            file.metadata()?.len() <= u64::from(u32::MAX),
            "Unexpected archive size"
        );
        Ok(())
    }
}
