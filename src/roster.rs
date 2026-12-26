use crate::*;
use anyhow::Context;
use std::collections::{BTreeMap as Map, BTreeSet};

pub(crate) const HERO_NAMES: &str =
    "resource/localization/citadel_gc_hero_names/citadel_gc_hero_names_english.txt";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Roster {
    pub build: u64,
    pub client: u32,
    pub names: Map<String, String>,
    pub added: Vec<String>,
    #[serde(default)]
    pub order: Vec<String>,
}
struct Hero<'a> {
    key: &'a str,
    model: Option<&'a str>,
}

fn released(raw: &str) -> Result<Map<u32, Hero<'_>>> {
    let mut roster = Map::new();
    for block in raw.split("\n\thero_").skip(1) {
        let key = block.split_whitespace().next().context("No hero key")?;
        let field = |k: &str| {
            block
                .lines()
                .find_map(|s| s.strip_prefix("\t\t")?.strip_prefix(k)?.strip_prefix(" = "))
                .map(str::trim)
        };
        if field("m_eHeroDevelopmentState") != Some("\"EHeroDevState_Release\"")
            || field("m_bDisabled") != Some("false")
        {
            continue;
        }
        let id = field("m_HeroID")
            .context("Missing released hero ID")?
            .parse::<u32>()?;
        let model = field("m_strModelName")
            .and_then(|v| v.strip_prefix("resource_name:\"")?.strip_suffix('"'));
        ensure!(
            id > 0 && roster.insert(id, Hero { key, model }).is_none(),
            "Duplicate or invalid released hero ID"
        );
    }
    ensure!(!roster.is_empty(), "Unrecognized release roster");
    Ok(roster)
}

pub(crate) fn models(dir: &Path) -> Result<Map<String, BTreeSet<String>>> {
    let raw = fs::read_to_string(dir.join("heroes.vdata"))?;
    released(&raw)?
        .into_iter()
        .map(|(id, hero)| {
            let name = hero
                .model
                .with_context(|| format!("Missing model for released hero {id}"))?;
            Ok((format!("hero_{id}"), BTreeSet::from([name.into()])))
        })
        .collect()
}

// An ability can change another actor's appearance. Ownership alone cannot
// establish which hero or state the model represents in an image.
pub(crate) fn ability_models(raw: &str) -> Result<Map<String, BTreeSet<String>>> {
    let mut result = Map::<String, BTreeSet<String>>::new();
    let mut ability = None;
    for line in raw.lines() {
        if line.starts_with('\t') && !line.starts_with("\t\t") {
            if line.trim() != "{" {
                ability = line.trim().strip_suffix(" =").filter(|s| !s.is_empty());
            }
            continue;
        }
        let Some((field, value)) = line.trim().split_once(" = ") else {
            continue;
        };
        if !matches!(field, "m_ModelName" | "m_SelfCubeModelName") {
            continue;
        }
        let Some(name) = value
            .strip_prefix("resource_name:\"")
            .and_then(|v| v.strip_suffix('"'))
            .filter(|n| !n.is_empty())
        else {
            anyhow::bail!("Unrecognized model in {ability:?}")
        };
        let key = ability.context("Model without ability name")?;
        result
            .entry(key.to_owned())
            .or_default()
            .insert(name.to_owned());
    }
    ensure!(!result.is_empty(), "No ability model references found");
    Ok(result)
}

#[test]
fn groups_forms_by_ability_without_promoting_them_to_classes() -> Result<()> {
    let src = "\n\tspell = \n\t{\n\t\tm_ModelName = resource_name:\"models/a.vmdl\"\n\t\tm_ModelName = resource_name:\"models/a.vmdl\"\n\t\tm_previewModel = resource_name:\"models/other.vmdl\"\n\t}\n";
    let refs = ability_models(src)?;
    assert_eq!(
        refs,
        Map::from([("spell".into(), BTreeSet::from(["models/a.vmdl".into()]))])
    );
    assert!(ability_models("").is_err());
    assert!(ability_models(&src.replace("resource_name", "bad")).is_err());
    Ok(())
}
impl Roster {
    pub fn current(home: &Path) -> Result<Self> {
        let (game, src) = install::identity()?;
        let dir = install::active(home, &src)?;
        Self::from_cache(&game, &src, &dir)
    }
    pub(crate) fn from_cache(game: &Path, src: &install::Source, dir: &Path) -> Result<Self> {
        let raw = fs::read_to_string(dir.join("heroes.vdata"))?;
        let local = fs::read_to_string(game.join(HERO_NAMES))?;
        let published = released(&raw)?;
        let mut names = Map::new();
        for (id, hero) in published {
            let key = hero.key;
            let label = local
                .lines()
                .find_map(|s| {
                    let v = s.split('"').collect::<Vec<_>>();
                    (v.len() > 3 && v[1].trim_end_matches(":n") == format!("hero_{key}"))
                        .then(|| v[3].trim().to_string())
                })
                .filter(|w| {
                    !w.is_empty()
                        && w.len() <= 32
                        && w.chars().all(|c| c.is_ascii_graphic() || c == ' ')
                })
                .unwrap_or_else(|| format!("hero_{id}"));
            names.insert(format!("hero_{id}"), label);
        }
        Ok(Self {
            build: src.build,
            client: src.client,
            names,
            added: vec![],
            order: vec![],
        })
    }
    pub fn extend(&mut self, classes: &mut Vec<String>) -> Result<()> {
        let existing = classes.iter().collect::<BTreeSet<_>>();
        ensure!(
            classes
                .iter()
                .all(|n| !n.starts_with("hero_") || self.names.contains_key(n)),
            "Class absent from installed roster. Review before mixing releases"
        );
        self.added = self
            .names
            .keys()
            .filter(|n| !existing.contains(n))
            .cloned()
            .collect();
        self.added.sort_by_key(|s| {
            s.strip_prefix("hero_")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or_default()
        });
        ensure!(
            existing.len() == classes.len(),
            "Duplicate hero in manifest"
        );
        if self.order.is_empty() {
            classes.extend_from_slice(&self.added);
        } else {
            ensure!(
                self.order.len() == self.names.len()
                    && classes.iter().all(|n| self.order.contains(n)),
                "Class absent from pinned roster"
            );
            classes.clone_from(&self.order);
        }
        Ok(())
    }
}
#[test]
fn roster_includes_released_despite_experimental_flag() -> Result<()> {
    let raw = "\n\thero_artist = \n\t\tm_bInDevelopment = true\n\t\tm_bDisabled = false\n\t\tm_HeroID = 86\n\t\tm_eHeroDevelopmentState = \"EHeroDevState_Release\"\n\thero_dummy = \n\t\tm_HeroID = 1\n\t\tm_bDisabled = false";
    assert_eq!(released(raw)?.into_keys().collect::<Vec<_>>(), [86]);
    let mut r = Roster {
        client: 1,
        build: 1,
        names: Map::from([
            ("hero_86".into(), "Example".into()),
            ("hero_88".into(), "Other".into()),
        ]),
        added: vec![],
        order: vec![],
    };
    let mut names = vec!["hero_88".into()];
    r.extend(&mut names)?;
    assert_eq!(names, ["hero_88", "hero_86"]);
    assert!(r.extend(&mut vec!["hero_11".into()]).is_err());
    Ok(())
}

/// Keep YOLO ordinals stable across independently produced manifests.
/// A newer release may append heroes. Removing one requires explicit review.
fn expand_order(names: &Map<String, String>, mut order: Vec<String>) -> Result<Vec<String>> {
    let existing = order.iter().collect::<BTreeSet<_>>();
    ensure!(
        order.len() == existing.len() && existing.iter().all(|key| names.contains_key(*key)),
        "Pinned identities are invalid or retired. Review the class map before exporting"
    );
    let mut missing = names
        .keys()
        .filter(|n| !existing.contains(*n))
        .cloned()
        .collect::<Vec<_>>();
    missing.sort_by_key(|s| {
        s.strip_prefix("hero_")
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or_default()
    });
    order.extend(missing);
    Ok(order)
}
fn target_order() -> Result<Vec<String>> {
    Ok(serde_json::from_slice(include_bytes!(
        "target_order_v1.json"
    ))?)
}
impl Roster {
    pub fn pin(&mut self, home: &Path, seed: Option<&Path>) -> Result<()> {
        let initial = if seed.is_none() {
            target_order()?
                .into_iter()
                .filter(|k| k.starts_with("hero_") && self.names.contains_key(k))
                .collect()
        } else {
            vec![]
        };
        self.pin_scope(home, seed, "hero", initial)
    }
    pub fn units(&mut self, home: &Path, catalog: &npc::Catalog) -> Result<()> {
        ensure!(
            self.build == catalog.source.build && self.client == catalog.source.client,
            "Hero and NPC rosters come from different releases"
        );
        self.pin(home, None)?;
        let mut initial = self.order.clone();
        let keys = catalog.visual_classes();
        for n in &keys {
            self.names.insert(n.clone(), npc::display(n));
        }
        initial.extend(keys);
        self.pin_scope(home, None, "visual-unit-v2", initial)
    }
    /// Preserve the source roster for replay review. Training has its own stable IDs.
    pub fn pin_targets(&mut self, home: &Path) -> Result<()> {
        self.names.retain(|k, _| npc::target(k));
        self.order.retain(|k| npc::target(k));
        self.added.retain(|k| npc::target(k));
        let initial = target_order()?
            .into_iter()
            .filter(|k| self.names.contains_key(k))
            .collect();
        self.pin_scope(home, None, "small-target-v1", initial)
    }
    pub(crate) fn check_target_ids(&self) -> Result<()> {
        ensure!(
            self.order.starts_with(&target_order()?),
            "Training class IDs differ from ReplayLab v1. Keep this class file with its original dataset and use a separate data folder."
        );
        Ok(())
    }
    fn pin_scope(
        &mut self,
        home: &Path,
        seed: Option<&Path>,
        scope: &str,
        initial: Vec<String>,
    ) -> Result<()> {
        let path = home.join(format!("{scope}-class-order.json"));
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(home.join(format!("{scope}-class-order.lock")))?;
        fs2::FileExt::try_lock_exclusive(&lock).context("Class map in use")?;
        let original: Vec<String> = if path.exists() { read(&path)? } else { initial };
        ensure!(
            !path.exists() || !original.is_empty(),
            "Refusing to reset empty class order"
        );
        let mut order = expand_order(&self.names, original.clone())?;
        if let Some(p) = seed {
            let proposed: Vec<String> = read(p)?;
            ensure!(!proposed.is_empty(), "No classes in seed");
            let wanted = expand_order(&self.names, proposed)?;
            ensure!(
                original.is_empty() || wanted == order,
                "Existing class numbers cannot be changed by reseeding"
            );
            order = wanted;
        }
        if !path.exists() || original != order {
            let mut file = tempfile::NamedTempFile::new_in(home)?;
            serde_json::to_writer_pretty(file.as_file_mut(), &order)?;
            file.as_file_mut().sync_all()?;
            file.persist(&path)?;
        }
        self.order = order;
        Ok(())
    }
}
#[test]
fn pin_survives_new_releases_and_batch_permutations() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let seed = temp.path().join("classes.json");
    write(&seed, &["hero_2", "hero_88"])?;
    let mut r = Roster {
        names: Map::from([
            ("hero_2".into(), "Example".into()),
            ("hero_88".into(), "Example B".into()),
        ]),
        client: 1,
        build: 1,
        added: vec![],
        order: vec![],
    };
    r.pin(temp.path(), Some(&seed))?;
    r.names.insert("hero_86".into(), "New".into());
    r.pin(temp.path(), None)?;
    let mut subset = vec!["hero_86".into(), "hero_88".into()];
    r.extend(&mut subset)?;
    assert_eq!(subset, ["hero_2", "hero_88", "hero_86"]);
    assert_eq!(r.added, ["hero_2"]);
    write(&seed, &["hero_86", "hero_2"])?;
    assert!(r.pin(temp.path(), Some(&seed)).is_err());
    r.names.remove("hero_88");
    assert!(r.pin(temp.path(), None).is_err());
    Ok(())
}

#[test]
fn separate_training_order_survives_additions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let make = |keys: &[&str]| Roster {
        build: 10,
        client: 1,
        names: keys
            .iter()
            .map(|n| (n.to_string(), n.to_string()))
            .collect(),
        order: keys.iter().map(|n| n.to_string()).collect(),
        added: keys.iter().map(|n| n.to_string()).collect(),
    };
    let mut r = make(&["hero_2", "walker", "neutral_plant", "guardian_amber"]);
    r.pin_targets(dir.path())?;
    assert_eq!(r.order, ["hero_2", "neutral_plant"]);
    assert_eq!(r.order, r.added);
    assert_eq!(r.names.len(), 2);
    let mut next = make(&["hero_3", "hero_2", "neutral_plant", "neutral_midboss"]);
    next.pin_targets(dir.path())?;
    assert_eq!(next.order, ["hero_2", "neutral_plant", "hero_3"]);
    assert!(!dir.path().join("visual-unit-v2-class-order.json").exists());
    Ok(())
}

#[test]
fn fresh_release_keeps_earlier_yolo_numbers_even_when_hero_ids_arrive_out_of_order() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let baseline = target_order()?;
    assert_eq!(baseline.len(), 63);
    assert_eq!(&baseline[41..44], &["hero_87", "hero_88", "hero_86"]);
    let mut r = Roster {
        names: baseline
            .iter()
            .rev()
            .map(|k| (k.clone(), k.clone()))
            .collect(),
        client: 1,
        build: 1,
        added: vec![],
        order: vec![],
    };
    r.names.insert("hero_5".into(), "Future".into());
    r.pin_targets(dir.path())?;
    r.check_target_ids()?;
    assert_eq!(r.order.len(), baseline.len() + 1);
    assert_eq!(r.order.last().unwrap(), "hero_5");
    let file = dir.path().join("small-target-v1-class-order.json");
    let mut legacy = r.order.clone();
    legacy.swap(41, 43);
    write(&file, &legacy)?;
    let bytes = fs::read(&file)?;
    r.pin_targets(dir.path())?;
    assert!(r.check_target_ids().is_err());
    assert_eq!(bytes, fs::read(file)?);
    let next = tempfile::tempdir()?;
    r.names.remove("hero_88");
    r.pin_targets(next.path())?;
    assert!(r.check_target_ids().is_err());
    Ok(())
}

#[test]
fn clean_hero_order_and_explicit_experiment_have_separate_defaults() -> Result<()> {
    let ordinary = tempfile::tempdir()?;
    let custom = tempfile::tempdir()?;
    let mut r = Roster {
        names: ["hero_86", "hero_87", "hero_88"]
            .map(|k| (k.into(), k.into()))
            .into(),
        client: 1,
        build: 1,
        added: vec![],
        order: vec![],
    };
    r.pin(ordinary.path(), None)?;
    assert_eq!(r.order, ["hero_87", "hero_88", "hero_86"]);
    let seed = custom.path().join("order.json");
    write(&seed, &["hero_86", "hero_88", "hero_87"])?;
    r.pin(custom.path(), Some(&seed))?;
    assert_eq!(r.order, ["hero_86", "hero_88", "hero_87"]);
    r.pin(custom.path(), None)?;
    assert_eq!(r.order, ["hero_86", "hero_88", "hero_87"]);
    Ok(())
}
