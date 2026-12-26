use crate::{client_receipt::valid_hash, install, roster, write};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const FILES: [&str; 3] = [
    "scripts/heroes.vdata",
    "scripts/npc_units.vdata",
    roster::HERO_NAMES,
];

#[derive(Clone, Debug)]
pub(crate) struct LabelId(String);

impl std::str::FromStr for LabelId {
    type Err = &'static str;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        valid_hash(value)
            .then(|| Self(value.to_owned()))
            .ok_or("Expected the lowercase SHA-256 printed by client-review")
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    game: install::Source,
    definitions: BTreeMap<String, String>,
}

fn check_source(source: &install::Source) -> Result<()> {
    ensure!(
        source.build != 0
            && source.client != 0
            && source.revision == 1
            && source.hashes.len() == install::PACKAGES.len() + 1
            && install::PACKAGES
                .into_iter()
                .chain(["extractor"])
                .all(|name| source.hashes.get(name).is_some_and(|s| valid_hash(s))),
        "Incomplete saved game identity"
    );
    Ok(())
}

fn hashes(dir: &Path) -> Result<BTreeMap<String, String>> {
    FILES
        .into_iter()
        .map(|name| {
            let file = dir.join(name);
            ensure!(
                fs::symlink_metadata(&file)?.is_file(),
                "Missing label input {name}"
            );
            Ok((name.into(), install::sha(&file)?))
        })
        .collect()
}

pub(crate) struct LabelSet {
    pub dir: PathBuf,
    id: LabelId,
}

impl LabelSet {
    pub fn saved(home: &Path, id: LabelId) -> Self {
        Self {
            dir: home.join("label-sets").join(&id.0),
            id,
        }
    }

    pub fn digest(&self) -> &str {
        &self.id.0
    }

    pub fn check(&self) -> Result<install::Source> {
        ensure!(
            fs::symlink_metadata(&self.dir).is_ok_and(|m| m.is_dir()),
            "Missing saved labels {}",
            self.digest()
        );
        let path = self.dir.join("labels.json");
        ensure!(
            fs::symlink_metadata(&path)?.is_file(),
            "Missing label manifest"
        );
        let raw = fs::read(path)?;
        ensure!(
            format!("{:x}", Sha256::digest(&raw)) == self.digest(),
            "Changed label manifest"
        );
        let manifest: Manifest = serde_json::from_slice(&raw)?;
        check_source(&manifest.game)?;
        ensure!(
            manifest.schema == 1 && manifest.definitions == hashes(&self.dir)?,
            "Changed saved label inputs"
        );
        Ok(manifest.game)
    }

    fn seal(home: &Path, dir: &Path, game: &install::Source) -> Result<Self> {
        check_source(game)?;
        let file = dir.join("labels.json");
        write(
            &file,
            &Manifest {
                schema: 1,
                game: game.clone(),
                definitions: hashes(dir)?,
            },
        )?;
        let labels = Self::saved(home, LabelId(install::sha(&file)?));
        fs::create_dir_all(home.join("label-sets"))?;
        if !labels.dir.try_exists()?
            && let Err(e) = fs::rename(dir, &labels.dir)
            && !labels.dir.try_exists()?
        {
            return Err(e.into());
        }
        ensure!(labels.check()? == *game, "Wrong saved game identity");
        Ok(labels)
    }

    pub fn capture(home: &Path) -> Result<Self> {
        let (game, source) = install::identity()?;
        let tool = install::vrf()?;
        let tmp = tempfile::tempdir_in(home)?;
        let dir = tmp.path().join("labels");
        fs::create_dir(&dir)?;
        for filter in ["scripts/heroes.vdata_c", "scripts/npc_units.vdata_c"] {
            install::extract(&tool, &game, "pak01_dir.vpk", filter, tmp.path(), false)?;
        }
        fs::rename(tmp.path().join("scripts"), dir.join("scripts"))?;
        let locale = dir.join(roster::HERO_NAMES);
        fs::create_dir_all(locale.parent().context("Missing localization directory")?)?;
        fs::copy(game.join(roster::HERO_NAMES), locale)?;
        ensure!(
            install::identity()?.1 == source,
            "Game changed while saving labels"
        );
        Self::seal(home, &dir, &source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> install::Source {
        install::Source {
            build: 27661533,
            client: 6960,
            revision: 1,
            hashes: install::PACKAGES
                .into_iter()
                .chain(["extractor"])
                .map(|name| (name.to_owned(), "a".repeat(64)))
                .collect(),
        }
    }

    fn sample(home: &Path, game: &install::Source) -> Result<LabelSet> {
        let stage = tempfile::tempdir_in(home)?;
        for name in FILES {
            let file = stage.path().join(name);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(file, name)?;
        }
        LabelSet::seal(home, stage.path(), game)
    }

    #[test]
    fn saved_labels_pin_game_and_files_without_overwriting_a_damaged_copy() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let home = tmp.path();
        let game = source();
        let saved = sample(home, &game)?;
        let again = sample(home, &game)?;
        assert_eq!(saved.dir, again.dir);
        assert_eq!(saved.check()?, game);
        let mut other = source();
        other.client += 1;
        assert_ne!(sample(home, &other)?.dir, saved.dir);
        for name in FILES.into_iter().chain(["labels.json"]) {
            let file = saved.dir.join(name);
            let original = fs::read(&file)?;
            fs::write(&file, "changed")?;
            assert!(saved.check().is_err());
            assert!(sample(home, &game).is_err());
            assert_eq!(fs::read_to_string(&file)?, "changed");
            fs::write(file, original)?;
        }
        assert_eq!(saved.check()?, game);
        Ok(())
    }

    #[test]
    fn a_partial_source_cannot_identify_a_measured_frame() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut game = source();
        game.hashes.remove("steam.inf");
        assert!(sample(tmp.path(), &game).is_err());
        game.hashes.insert("steam.inf".into(), "x".repeat(64));
        assert!(sample(tmp.path(), &game).is_err());
        Ok(())
    }

    #[test]
    fn saved_label_arguments_accept_only_one_source_and_a_complete_digest() {
        use clap::Parser;
        for action in ["client-review", "client-pairs"] {
            let parse = |rest: &[&str]| {
                crate::Args::try_parse_from(
                    ["replaylab", action, "source", "out"]
                        .into_iter()
                        .chain(rest.iter().copied()),
                )
            };
            let key = "0a".repeat(32);
            assert!(parse(&[]).is_ok());
            assert!(parse(&["--saved-labels", &key]).is_ok());
            assert!(parse(&["--prepared", "build-1-2"]).is_ok());
            assert!(parse(&["--saved-labels", &key, "--prepared", "build-1-2"]).is_err());
            for bad in [
                "..",
                "../outside",
                &key[1..],
                &"z".repeat(64),
                &key.to_uppercase(),
            ] {
                assert!(parse(&["--saved-labels", bad]).is_err());
            }
        }
    }
}
