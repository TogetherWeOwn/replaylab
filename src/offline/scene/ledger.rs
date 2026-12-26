use super::super::{
    ffi::*,
    host::{FS, Host},
};
use crate::world;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::io::{BufRead, BufReader};
use std::path::Path;

pub(super) const LIGHT: &str = "materials/dev/deferred_lighting.vmat";
pub(super) const FOG: &str = "materials/dev/deferred_fogging.vmat";
pub(super) const NPR: &str = "materials/dev/npr_dummy.vmat";
pub(super) const SNOW: &str = "materials/dev/citadel_snow.vmat";
pub(super) const CHANNELS: [&str; 3] = [
    "direct_light_shadows",
    "directional_irradiance_sh2_dc",
    "directional_irradiance_sh2_lum",
];

#[derive(Deserialize)]
pub(super) struct World {
    pub verified_payloads: bool,
    pub package_order: Vec<String>,
    pub ledger: String,
    pub source: Value,
    pub world: Inventory,
}

#[derive(Deserialize)]
pub(super) struct Inventory {
    pub files: BTreeMap<String, Resource>,
    pub unresolved: BTreeSet<String>,
    bytes: u64,
    sha256_files: String,
}

#[derive(Deserialize)]
pub(super) struct Resource {
    size: u32,
    preload: u16,
    crc32: u32,
    pub sha256: String,
    pub references: BTreeSet<String>,
}

pub(super) struct Materials {
    pub textures: BTreeSet<String>,
    additional: BTreeMap<String, (u64, u32)>,
}
pub(super) struct Mount {
    pub receipt: Value,
    pub models: BTreeSet<String>,
}

fn relevant(s: &str) -> bool {
    s.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext,
            "vmdl_c" | "vmat_c" | "vtex_c" | "vmesh_c" | "vagrp_c" | "vmatgrp_c" | "vmatcfg_c"
        )
    })
}

impl Inventory {
    pub fn material_gaps(&self) -> BTreeMap<&str, Vec<&str>> {
        self.files
            .iter()
            .filter(|(k, _)| k.ends_with(".vmat_c"))
            .filter_map(|(name, item)| {
                let missing = item
                    .references
                    .intersection(&self.unresolved)
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                (!missing.is_empty()).then_some((name.as_str(), missing))
            })
            .collect()
    }
    pub fn materials<'a>(
        &self,
        path: &Path,
        roots: impl IntoIterator<Item = &'a str>,
    ) -> Result<Materials> {
        let mut entries = BTreeMap::new();
        for line in BufReader::new(std::fs::File::open(path)?).lines() {
            let row: world::Row = serde_json::from_str(&line?)?;
            let Some(rank) = world::PACKAGES.iter().position(|&s| s == row.package) else {
                continue;
            };
            let name = row.entry.path.to_ascii_lowercase();
            if !relevant(&name) {
                continue;
            }
            let length = u64::from(row.entry.size) + u64::from(row.entry.preload);
            let links = row.resource.map(|r| r.references).unwrap_or_default();
            if let Some((prior, _, _)) = entries.get(&name) {
                ensure!(*prior != rank, "Duplicate resource {name}");
                if *prior < rank {
                    continue;
                }
            }
            entries.insert(name, (rank, (length, row.entry.crc32), links));
        }
        let mut textures = self
            .files
            .keys()
            .filter(|f| f.ends_with(".vtex_c"))
            .cloned()
            .collect::<BTreeSet<_>>();
        let mut seen = BTreeSet::new();
        let mut pending = roots
            .into_iter()
            .chain([LIGHT, FOG, NPR])
            .map(|s| format!("{s}_c"))
            .collect::<Vec<_>>();
        let mut additional = BTreeMap::new();
        while let Some(k) = pending.pop() {
            if !seen.insert(k.clone()) {
                continue;
            }
            let (_, checksum, links) = entries
                .remove(&k)
                .with_context(|| format!("Unresolved renderer resource {k}"))?;
            if !self.files.contains_key(&k) {
                additional.insert(k.clone(), checksum);
            }
            if k.ends_with(".vtex_c") {
                textures.insert(k);
            }
            pending.extend(
                links
                    .into_iter()
                    .map(|n| format!("{}_c", n.replace('\\', "/").to_ascii_lowercase()))
                    .filter(|n| relevant(n)),
            );
        }
        for channel in CHANNELS {
            ensure!(
                self.files
                    .contains_key(&format!("maps/dl_midtown/lightmaps/{channel}.vtex_c")),
                "Missing verified lightmap {channel}"
            );
        }
        Ok(Materials {
            textures,
            additional,
        })
    }
}

fn hash(host: &Host, path: &str, buf: &mut [u8]) -> Result<(u64, u32, [u8; 32])> {
    ensure!(
        path.is_ascii()
            && path.ends_with("_c")
            && !path.contains("..")
            && !path.contains([':', '\\'])
            && !path.starts_with('/'),
        "Invalid compiled resource name"
    );
    let file = CString::new(path)?;
    let handle = core_call!(host,FS,13,P,S=>file.as_ptr(),S=>c"rb".as_ptr(),S=>c"GAME".as_ptr());
    ensure!(handle != 0, "No mounted resource {path}");
    let result = (|| -> Result<_> {
        let mut sha = Sha256::new();
        let mut crc = crc32fast::Hasher::new();
        let mut bytes = 0u64;
        loop {
            let n = core_call!(host,FS,11,I,P=>buf.as_mut_ptr() as P,I=>buf.len() as I,P=>handle);
            if n == 0 {
                break;
            }
            ensure!(n > 0 && n as usize <= buf.len(), "Bad file read");
            let part = &buf[..n as usize];
            bytes += n as u64;
            ensure!(bytes < 500_000_000, "File size outside checks");
            sha.update(part);
            crc.update(part);
        }
        Ok((bytes, crc.finalize(), sha.finalize().into()))
    })();
    core_call!(host,FS,14,(),P=>handle);
    result
}

impl Materials {
    pub fn verify(&self, host: &Host, map: &Inventory) -> Result<Mount> {
        let mut buf = vec![0; 1024 * 1024];
        let mut models = BTreeSet::new();
        let mut check = |files: Vec<(&String, u64, u32, Option<&str>)>| -> Result<Value> {
            let mut sha = Sha256::new();
            let mut total = 0;
            let count = files.len();
            for (name, length, crc, digest) in files {
                let (n, c, d) = hash(host, name, &mut buf)?;
                ensure!(
                    n > 0 && (length, crc) == (n, c),
                    "Unexpected mounted payload {name}"
                );
                if let Some(expected) = digest {
                    ensure!(
                        expected == format!("{:x}", sha2::digest::Output::<Sha256>::from(d)),
                        "Map entry changed {name}"
                    );
                }
                if name.ends_with(".vmdl_c") {
                    models.insert(name.clone());
                }
                sha.update(name.as_bytes());
                sha.update([0]);
                sha.update(d);
                total += n;
            }
            Ok(json!({"files":count,"bytes":total,"sha256":format!("{:x}",sha.finalize())}))
        };
        let midtown = check(
            map.files
                .iter()
                .map(|(k, v)| {
                    (
                        k,
                        u64::from(v.size) + u64::from(v.preload),
                        v.crc32,
                        Some(v.sha256.as_str()),
                    )
                })
                .collect(),
        )?;
        ensure!(
            midtown["sha256"] == map.sha256_files && midtown["bytes"] == map.bytes,
            "Map package set changed"
        );
        let additional = check(
            self.additional
                .iter()
                .map(|(k, &(n, c))| (k, n, c, None))
                .collect(),
        )?;
        Ok(Mount {
            receipt: json!({"midtown":midtown,"additional":additional}),
            models,
        })
    }
}
