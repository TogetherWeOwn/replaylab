use crate::{content::Index, resource};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeMap as Map, BTreeSet as Set},
    fs::File,
    io::{BufRead, BufReader},
};

#[derive(Deserialize)]
struct Record {
    package: String,
    path: String,
    resource: Option<References>,
}
#[derive(Deserialize)]
struct References {
    references: Vec<String>,
}

pub(crate) struct Asset {
    pub name: String,
    pub links: Vec<String>,
}

pub(crate) struct Library {
    pub resources: Map<u64, Asset>,
}

impl Library {
    pub(crate) fn load(index: &Index) -> Result<Self> {
        let f = BufReader::new(File::open(index.dir.join("entries.jsonl"))?);
        let mut resources = Map::new();
        for row in f.lines() {
            let row = row?;
            let r: Record = serde_json::from_str(&row)?;
            if r.package != "citadel/pak01_dir.vpk" {
                continue;
            }
            let Some(name) = r.path.strip_suffix("_c") else {
                continue;
            };
            if ![
                ".vmdl",
                ".vnmgraph",
                ".vnmvar",
                ".vnmclip",
                ".vnmskel",
                ".vmat",
                ".vtex",
            ]
            .iter()
            .any(|e| name.ends_with(e))
            {
                continue;
            }
            let asset = Asset {
                name: name.into(),
                links: r.resource.context("missing asset metadata")?.references,
            };
            ensure!(
                resources.insert(resource::id(name), asset).is_none(),
                "ambiguous identifier for {name}"
            );
        }
        Ok(Self { resources })
    }
    pub fn asset(&self, id: u64, extension: &str) -> Result<&Asset> {
        self.resources
            .get(&id)
            .filter(|r| r.name.ends_with(extension))
            .with_context(|| format!("Unresolved {extension} ID {id:016x} in main package"))
    }
    pub fn links(&self, first: &str, extensions: &[&str]) -> (Set<String>, Set<String>) {
        let mut found = Set::new();
        let mut missing = Set::new();
        let mut pending = vec![first.to_owned()];
        while let Some(name) = pending.pop() {
            if found.contains(&name) || missing.contains(&name) {
                continue;
            }
            if let Some(asset) = self
                .resources
                .get(&resource::id(&name))
                .filter(|asset| asset.name == name)
            {
                pending.extend(
                    asset
                        .links
                        .iter()
                        .filter(|l| extensions.iter().any(|e| l.ends_with(e)))
                        .cloned(),
                );
                found.insert(name);
            } else {
                missing.insert(name);
            }
        }
        (found, missing)
    }
}
