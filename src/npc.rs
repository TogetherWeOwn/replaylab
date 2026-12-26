//! Explicit Deadlock unit taxonomy. Team comes from the source actor, never the viewer,
//! a world coordinate, health value or attacker. Definitions are read locally.
use crate::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap as Map, BTreeSet as Set};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub in_stream: bool,
    pub token: Option<u32>,
    pub model: Option<String>,
    pub definition: Option<String>,
    pub class: Option<String>,
    pub reason: Option<String>,
}
#[derive(Default, Debug)]
struct Def {
    name: String,
    blocks_bullets: bool,
    models: Map<String, String>,
}
pub struct Catalog {
    definitions: Map<u32, Def>,
    pub digest: String,
    pub source: install::Source,
}

// Source 2 StringToken, little-endian MurmurHash2. This identifier is not
// evidence of file integrity. Source binaries and files use SHA-256 separately.
fn token(s: &str) -> u32 {
    const M: u32 = 0x5bd1e995;
    let mut h = 0x31415926 ^ s.len() as u32;
    let mut chunks = s.as_bytes().chunks_exact(4);
    for chunk in &mut chunks {
        let k = u32::from_le_bytes(chunk.try_into().unwrap()).wrapping_mul(M);
        h = h.wrapping_mul(M) ^ (k ^ (k >> 24)).wrapping_mul(M);
    }
    let rest = chunks.remainder();
    if !rest.is_empty() {
        for (i, b) in rest.iter().enumerate() {
            h ^= u32::from(*b) << (8 * i);
        }
        h = h.wrapping_mul(M);
    }
    h = (h ^ (h >> 13)).wrapping_mul(M);
    h ^ (h >> 15)
}
fn parse(raw: &str) -> Result<Map<u32, Def>> {
    let mut all = Map::new();
    let mut current = None;
    for line in raw.lines() {
        if line.starts_with('\t') && !line.starts_with("\t\t") && line.trim() != "{" {
            current = None;
            if let Some(name) = line.trim().strip_suffix(" =")
                && !name.is_empty()
                && name
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
            {
                let key = token(name);
                ensure!(
                    all.insert(
                        key,
                        Def {
                            name: name.to_string(),
                            ..Default::default()
                        }
                    )
                    .is_none(),
                    "Conflicting unit definitions"
                );
                current = Some(key);
            }
        }
        if let Some(k) = current
            && matches!(
                line.strip_prefix("\t\t").map(str::trim_end),
                Some("m_bDamagedByBullets = false" | "m_bShouldTakeDamage = false")
            )
        {
            all.get_mut(&k).unwrap().blocks_bullets = true;
        }
        if let Some(k) = current
            && let Some(s) = line.strip_prefix("\t\tm_s")
            && let Some((kind, value)) = s.split_once("ModelName = resource_name:\"")
            && let Some(path) = value.strip_suffix(".vmdl\"")
        {
            let group = if kind == "Sapph" { "Sapphire" } else { kind };
            ensure!(
                all.get_mut(&k)
                    .unwrap()
                    .models
                    .insert(group.to_string(), path.to_string())
                    .is_none(),
                "Duplicate model for team"
            );
        }
    }
    for key in [
        "trooper_normal",
        "trooper_melee",
        "trooper_medic",
        "npc_boss_tier1",
        "npc_super_neutral",
    ] {
        let def = all.get(&token(key)).context("Unrecognized NPC schema")?;
        ensure!(
            def.name == key && !def.models.is_empty(),
            "Missing mandatory unit model"
        );
    }
    Ok(all)
}
fn check_damage_policy(definitions: &Map<u32, Def>) -> Result<()> {
    for def in definitions.values().filter(|d| d.blocks_bullets) {
        for team in [2, 3, 4] {
            if let Some(key) = identification(&def.name, team) {
                ensure!(
                    !target(&key),
                    "{} now blocks bullet damage. Recheck training class {key} before exporting",
                    def.name
                );
            }
        }
    }
    Ok(())
}
#[cfg(test)]
fn sample_definitions() -> String {
    [
        "trooper_normal",
        "trooper_melee",
        "trooper_medic",
        "npc_boss_tier1",
        "npc_super_neutral",
    ]
    .map(|n| {
        format!("\t{n} =\n\t{{\n\t\tm_sModelName = resource_name:\"models/test.vmdl\"\n\t}}\n")
    })
    .join("")
}

#[test]
fn rendering_uses_the_selected_teams_and_resolves_unified_roles() -> Result<()> {
    let catalog = Catalog {
        definitions: parse(&format!(
            "{}\tnpc_boss_tier2 =\n\t{{\n\t}}\n",
            sample_definitions()
        ))?,
        digest: String::new(),
        source: install::Source {
            build: 1,
            client: 6938,
            revision: 1,
            hashes: Map::new(),
        },
    };
    let selected = catalog.render_units(&[
        "trooper_medic_sapphire".into(),
        "trooper_ranged_amber".into(),
        "walker".into(),
    ]);
    assert_eq!(selected[&token("trooper_medic")], [3]);
    assert_eq!(selected[&token("trooper_normal")], [2]);
    assert_eq!(selected[&token("npc_boss_tier2")], [2, 3]);
    assert_eq!(selected.len(), 3);
    assert!(
        catalog
            .render_units(&["hero_6".into(), "soul_closed".into()])
            .is_empty()
    );
    Ok(())
}

#[test]
fn prepared_units_must_match_the_map_source_digest_and_damage_policy() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let source = install::Source {
        build: 1,
        client: 6938,
        revision: 1,
        hashes: Map::new(),
    };
    let root = home.join("units");
    let dir = Catalog::cached(&root, &source)?;
    fs::create_dir_all(dir.join("scripts"))?;
    fs::File::create(root.join("catalog.lock"))?;
    let game = dir.join("game.json");
    write(&game, &source)?;
    let definitions = dir.join("scripts/npc_units.vdata");
    let seal = |data: &str| -> Result<String> {
        fs::write(&definitions, data)?;
        let hash = install::sha(&definitions)?;
        write(&dir.join("definition-sha256.json"), &hash)?;
        Ok(hash)
    };
    let raw = sample_definitions();
    let digest = seal(&raw)?;
    let load = |hash: &str| Catalog::prepared(home, &source, hash);
    assert_eq!(load(&digest)?.source, source);
    {
        let _reader = content::CacheLock::read(&root.join("catalog.lock"))?;
        assert_eq!(Catalog::prepare(home, home, &source)?.digest, digest);
        fs::write(&definitions, "incomplete")?;
        let blocked = Catalog::prepare(home, home, &source).err().unwrap();
        assert!(blocked.to_string().contains("NPC cache is in use"));
        assert_eq!(fs::read_to_string(&definitions)?, "incomplete");
        seal(&raw)?;
    }
    assert!(load(&"0".repeat(64)).is_err());
    let mut other = source.clone();
    other.revision += 1;
    write(&game, &other)?;
    assert!(load(&digest).is_err());
    write(&game, &source)?;
    let changed = seal(&raw.replace(
        "\ttrooper_normal =\n\t{",
        "\ttrooper_normal =\n\t{\n\t\tm_bShouldTakeDamage = false",
    ))?;
    assert!(load(&changed).is_err());
    assert_eq!(install::sha(&definitions)?, changed);
    Ok(())
}

#[test]
fn patch_disabling_bullets_conflicts_only_with_selected_classes() -> Result<()> {
    let source = sample_definitions();
    for flag in ["m_bShouldTakeDamage", "m_bDamagedByBullets"] {
        let patch = |n: &str| {
            source.replace(
                &format!("\t{n} =\n\t{{"),
                &format!("\t{n} =\n\t{{\n\t\t{flag} = false"),
            )
        };
        check_damage_policy(&parse(&patch("npc_super_neutral"))?)?;
        let defs = parse(&patch("trooper_normal"))?;
        assert!(check_damage_policy(&defs).is_err());
    }
    Ok(())
}
fn side(team: u32) -> Option<&'static str> {
    match team {
        2 => Some("amber"),
        3 => Some("sapphire"),
        _ => None,
    }
}
pub(crate) fn identification(name: &str, team: u32) -> Option<String> {
    let class = match name {
        "trooper_normal" => "trooper_ranged",
        "trooper_melee" => "trooper_melee",
        "trooper_medic" => "trooper_medic",
        "npc_boss_tier1" | "alt_npc_boss_tier1" => "guardian",
        "npc_barrack_boss_amber" if team == 2 => "base_guardian",
        "npc_barrack_boss_sapphire" if team == 3 => "base_guardian",
        "npc_boss_tier2"
        | "npc_boss_tier2_weak"
        | "alt_npc_boss_tier2"
        | "alt_npc_boss_tier2_weak" => "walker",
        "destroyable_building" => "shrine",
        "npc_boss_tier3" if team == 2 => "patron",
        "alt_npc_boss_tier3" if team == 3 => "patron",
        "npc_base_defense_sentry" => "base_sentry",
        "npc_shielded_sentry" => "summon_turret",
        "npc_nurse_leech" => "summon_leech",
        "npc_necro_skele" => "summon_skeleton",
        "npc_familiar_helper" => "summon_familiar",
        "citadel_chesspiece_bishop" => "summon_bishop",
        "citadel_chesspiece_queen" => "summon_queen",
        "npc_neutral_bug_rat_swarm" | "npc_ratking_rat" => "summon_rat",
        _ if team == 0 || team == 4 => {
            let n = match name {
                "npc_super_neutral" => "neutral_midboss",
                "npc_neutral_bug" => "neutral_bug",
                "npc_neutral_bug_rat" => "neutral_rat",
                "neutral_sinners_sacrifice" => "neutral_sinners_sacrifice",
                "neutral_library_weak" => "neutral_bookmoth",
                "neutral_library_normal" | "neutral_library_strong" => "neutral_library_watcher",
                _ => {
                    let (kind, tier) = name.rsplit_once('_')?;
                    if !matches!(tier, "weak" | "normal" | "strong") {
                        return None;
                    }
                    match kind {
                        "neutral_trooper" | "neutral_drain_creature" => "neutral_drain_creature",
                        "neutral_dock_creature"
                        | "neutral_rooftop_pigeon"
                        | "neutral_underground"
                        | "neutral_park_watcher"
                        | "neutral_plant"
                        | "neutral_lantern"
                        | "neutral_specimen"
                        | "neutral_theater"
                        | "neutral_street_trash"
                        | "neutral_mushroom"
                        | "neutral_barrel_01"
                        | "neutral_barrel_02" => kind,
                        _ => return None,
                    }
                }
            };
            return Some(n.into());
        }
        _ => return None,
    };
    Some(format!("{class}_{}", side(team)?))
}

impl Catalog {
    /// A patch can disable bullet damage without changing a unit's model.
    /// Keep the raw catalog usable for inspection and preserve existing label IDs.
    pub(crate) fn training(home: &Path) -> Result<Self> {
        Self::current(home)?.for_training()
    }

    pub(crate) fn for_training(self) -> Result<Self> {
        check_damage_policy(&self.definitions)?;
        Ok(self)
    }
    pub fn current(home: &Path) -> Result<Self> {
        let (game, source) = install::identity()?;
        install::active(home, &source)?;
        Self::prepare(home, &game, &source)
    }

    pub(crate) fn from_definitions(dir: &Path, source: &install::Source) -> Result<Self> {
        let raw = fs::read_to_string(dir.join("scripts/npc_units.vdata"))?;
        Ok(Self {
            definitions: parse(&raw)?,
            digest: format!("{:x}", Sha256::digest(raw.as_bytes())),
            source: source.clone(),
        })
    }

    fn load(dir: &Path, source: &install::Source) -> Result<Self> {
        let catalog = Self::from_definitions(dir, source)?;
        ensure!(
            &read::<install::Source>(&dir.join("game.json"))? == source
                && read::<String>(&dir.join("definition-sha256.json"))? == catalog.digest,
            "Unit cache changed"
        );
        Ok(catalog)
    }

    fn cached(root: &Path, source: &install::Source) -> Result<PathBuf> {
        Ok(root.join(format!("{:x}", Sha256::digest(serde_json::to_vec(source)?))))
    }

    pub(crate) fn prepared(home: &Path, source: &install::Source, digest: &str) -> Result<Self> {
        let root = home.join("units");
        let _reader = content::CacheLock::read(&root.join("catalog.lock"))?;
        let catalog = Self::load(&Self::cached(&root, source)?, source)
            .context("Missing or damaged prepared NPC definitions")?;
        ensure!(
            catalog.digest == digest,
            "NPC definitions differ from prepared map recipe"
        );
        catalog.for_training()
    }

    pub(crate) fn prepare(home: &Path, game: &Path, source: &install::Source) -> Result<Self> {
        let root = home.join("units");
        fs::create_dir_all(&root)?;
        let path = root.join("catalog.lock");
        let cached = Self::cached(&root, source)?;
        if cached.exists() {
            let _reader = content::CacheLock::Shared
                .open(&path)
                .context("NPC cache is in use")?;
            if let Ok(catalog) = Self::load(&cached, source) {
                return Ok(catalog);
            }
        }
        let _writer = content::CacheLock::Exclusive
            .open(&path)
            .context("NPC cache is in use")?;
        let file = Path::new("scripts/npc_units.vdata");
        if let Ok(catalog) = Self::load(&cached, source) {
            return Ok(catalog);
        }
        let tmp = tempfile::tempdir_in(&root)?;
        install::extract(
            &install::vrf()?,
            game,
            "pak01_dir.vpk",
            "scripts/npc_units.vdata_c",
            tmp.path(),
            false,
        )?;
        ensure!(
            &install::identity()?.1 == source,
            "Game changed while reading NPCs"
        );
        let path = tmp.path().join(file);

        write(
            &tmp.path().join("definition-sha256.json"),
            &install::sha(&path)?,
        )?;
        write(&tmp.path().join("game.json"), source)?;

        let catalog = Self::load(tmp.path(), source)?;
        let backup = root.join(format!(
            "quarantine-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        let repairing = cached.exists();
        if repairing {
            fs::rename(&cached, &backup)?;
        }
        if let Err(e) = fs::rename(tmp.path(), &cached) {
            if repairing {
                fs::rename(&backup, &cached)?;
            }
            return Err(e.into());
        }
        Ok(catalog)
    }
    pub(crate) fn target_models(&self, models: &mut Map<String, Set<String>>) -> Result<()> {
        check_damage_policy(&self.definitions)?;
        for d in self.definitions.values() {
            for (team, color) in [(2, "Amber"), (3, "Sapphire"), (4, "")] {
                let Some(role) = identification(&d.name, team).filter(|k| target(k)) else {
                    continue;
                };
                let path = d
                    .models
                    .get(color)
                    .or_else(|| d.models.get(""))
                    .with_context(|| format!("No model for {} on team {team}", d.name))?;
                models
                    .entry(visual(&role).into())
                    .or_default()
                    .insert(format!("{path}.vmdl"));
            }
        }
        for target in include_str!("targets.txt").lines() {
            ensure!(
                models.contains_key(target),
                "No installed model for target {target}"
            );
        }
        Ok(())
    }

    pub fn classes(&self) -> Set<String> {
        self.definitions
            .values()
            .flat_map(|d| {
                [2, 3, 4]
                    .into_iter()
                    .filter_map(|t| identification(&d.name, t))
            })
            .collect()
    }

    pub(crate) fn render_units(&self, classes: &[String]) -> Map<u32, Vec<u8>> {
        let keys: Set<_> = classes.iter().map(String::as_str).collect();
        self.definitions
            .iter()
            .filter_map(|(&token, def)| {
                let teams = [0, 2, 3, 4]
                    .into_iter()
                    .filter(|&team| {
                        keys.contains(def.name.as_str())
                            || identification(&def.name, u32::from(team)).is_some_and(|role| {
                                keys.contains(role.as_str()) || keys.contains(visual(&role))
                            })
                    })
                    .collect::<Vec<_>>();
                (!teams.is_empty()).then_some((token, teams))
            })
            .collect()
    }
    fn classify(
        definition: Option<&str>,
        team: Option<u8>,
        kind: &str,
        has_model: bool,
    ) -> (Option<String>, Option<&'static str>) {
        let mut class = None;
        let reason = match (definition, team) {
            (None, _) => Some("unknown_definition"),
            (Some("trooper_zipline_container"), _) => Some("carrier"),
            (Some(_), None) => Some("team_unavailable"),
            (Some(_), _) if !has_model => Some("no_model"),
            (Some(n), Some(t)) => {
                let expected = match kind {
                    "CNPC_Trooper" => {
                        matches!(n, "trooper_normal" | "trooper_medic" | "trooper_melee")
                    }
                    "CNPC_TrooperNeutral" => {
                        n.starts_with("neutral_") && n != "neutral_sinners_sacrifice" && t == 4
                    }
                    "CNPC_TrooperBoss" => {
                        matches!((n, t), ("npc_boss_tier1", 2) | ("alt_npc_boss_tier1", 3))
                    }
                    "CNPC_Boss_Tier2" => matches!(
                        (n, t),
                        ("npc_boss_tier2" | "npc_boss_tier2_weak", 2)
                            | ("alt_npc_boss_tier2" | "alt_npc_boss_tier2_weak", 3)
                    ),
                    "CNPC_BarrackBoss" => n.starts_with("npc_barrack_boss_"),
                    "CNPC_Boss_Tier3" => matches!(n, "npc_boss_tier3" | "alt_npc_boss_tier3"),
                    "CNPC_MidBoss" => n == "npc_super_neutral" && t == 4,
                    "CNPC_ChessPiece" => {
                        matches!(n, "citadel_chesspiece_bishop" | "citadel_chesspiece_queen")
                            && matches!(t, 2 | 3)
                    }
                    "CNPC_Neutral_Bug" => matches!(
                        n,
                        "npc_neutral_bug" | "npc_neutral_bug_rat" | "npc_neutral_bug_rat_swarm"
                    ),
                    "CNPC_Neutral_SinnersSacrifice" => n == "neutral_sinners_sacrifice" && t == 4,
                    "CNPC_BaseDefenseSentry" => n == "npc_base_defense_sentry",
                    "CCitadel_Destroyable_Building" => n == "destroyable_building",
                    "CNPC_Ratking_Rat" => n == "npc_ratking_rat",
                    "CNPC_NecroSkele" => n == "npc_necro_skele",
                    "CNPC_ShieldedSentry" => n == "npc_shielded_sentry",
                    "CNPC_NurseLeech" => n == "npc_nurse_leech",
                    "CNPC_FamiliarHelper" => n == "npc_familiar_helper",
                    _ => false,
                };
                if !expected {
                    Some("actor_definition_mismatch")
                } else if t == 0 {
                    Some("team_unavailable")
                } else {
                    class = identification(n, t.into());
                    class.is_none().then_some("unmapped_type_or_team")
                }
            }
        };

        (class, reason)
    }

    pub(crate) fn client_class(
        &self,
        token: u32,
        team: u8,
        kind: &str,
        model: &str,
        extra_targets: &[String],
    ) -> Result<Option<String>> {
        let d = self
            .definitions
            .get(&token)
            .context("Unknown visible NPC token")?;
        let (role, reason) = Self::classify(Some(&d.name), Some(team), kind, !model.is_empty());
        if reason == Some("carrier") && kind == "CNPC_Trooper" {
            return Ok(None);
        }
        let role =
            role.with_context(|| format!("Unresolved {} on team {team}: {reason:?}", d.name))?;
        if !target(&role) && !extra_targets.iter().any(|key| key == visual(&role)) {
            return Ok(None);
        }
        let color = match team {
            2 => "Amber",
            3 => "Sapphire",
            4 => "",
            _ => anyhow::bail!("Unknown NPC team"),
        };
        let expected = d
            .models
            .get(color)
            .or_else(|| d.models.get(""))
            .context("Missing unit model")?;
        ensure!(
            !d.blocks_bullets
                && model.strip_suffix(".vmdl") == Some(expected.as_str())
                && source_matches(&role, Some(team.into())),
            "Unconfirmed target model or team for {}",
            d.name
        );
        Ok(Some(visual(&role).to_string()))
    }
    pub fn observed(
        &self,
        id: Option<u32>,
        model: Option<u64>,
        team: Option<u8>,
        kind: &str,
        in_stream: bool,
    ) -> Unit {
        let definition = id
            .and_then(|k| self.definitions.get(&k))
            .map(|d| d.name.clone());
        let (class, reason) = Self::classify(
            definition.as_deref(),
            team,
            kind,
            model.is_some_and(|m| m != 0 && m != u64::MAX),
        );
        Unit {
            in_stream,
            token: id,
            model: model.map(|v| format!("{v:016x}")),
            definition,
            class,
            reason: reason.map(String::from),
        }
    }
    pub fn report(&self, index: &replay::Index) -> serde_json::Value {
        let mut counts = self
            .classes()
            .into_iter()
            .map(|n| (n, 0usize))
            .collect::<Map<_, _>>();
        let mut held = Map::new();
        let mut left = Map::new();
        let mut models: Map<&str, Set<&str>> = Map::new();
        for a in index.frames.iter().flat_map(|f| &f.actors) {
            if let Some(u) = &a.unit {
                if !u.in_stream {
                    *left
                        .entry(u.class.as_deref().unwrap_or(&a.kind))
                        .or_insert(0usize) += 1;
                    continue;
                }
                if let Some(class) = &u.class {
                    *counts.entry(class.clone()).or_default() += 1;
                    if let Some(m) = &u.model {
                        models.entry(class).or_default().insert(m);
                    }
                } else {
                    let key = format!(
                        "{}:{}:{}",
                        a.kind,
                        u.definition.as_deref().unwrap_or("-"),
                        u.reason.as_deref().unwrap_or("-")
                    );
                    *held.entry(key).or_insert(0usize) += 1;
                }
            }
        }
        json!({"match_id":index.match_id,"source":self.source,"definition_sha256":self.digest,"class_observations":counts,
            "model_ids":models,"out_of_stream":left,"ignored_or_unknown":held,"observations_only":true,"labels_produced":0})
    }
}
pub fn display(key: &str) -> String {
    let compact = key.strip_prefix("trooper_").unwrap_or(key);
    let mut parts = compact.split('_').collect::<Vec<_>>();
    if matches!(parts.last(), Some(&"amber" | &"sapphire")) {
        parts.rotate_right(1);
    }
    parts
        .iter()
        .map(|s| format!("{}{}", s[..1].to_ascii_uppercase(), &s[1..]))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_chess_models_with_one_class_per_piece() {
        let cases = [
            (
                "citadel_chesspiece_bishop",
                3894274471,
                0x341fa539a48f8127,
                "summon_bishop",
            ),
            (
                "citadel_chesspiece_queen",
                2040943625,
                0xacf7afcb9c14c55b,
                "summon_queen",
            ),
        ];
        let cat = Catalog {
            definitions: cases
                .iter()
                .map(|(name, id, _, _)| {
                    (
                        *id,
                        Def {
                            name: name.to_string(),
                            ..Default::default()
                        },
                    )
                })
                .collect(),
            digest: String::new(),
            source: install::Source {
                build: 1,
                client: 6916,
                hashes: Map::new(),
                revision: 0,
            },
        };
        for (name, id, model, vis) in cases {
            assert_eq!(token(name), id);
            for (team, actor, handle, accept) in [
                (2, "CNPC_ChessPiece", model, true),
                (3, "CNPC_ChessPiece", model, true),
                (4, "CNPC_ChessPiece", model, false),
                (2, "CNPC_ChessPiece", 0, false),
                (3, "CNPC_Neutral_Bug", model, false),
            ] {
                let v = cat.observed(Some(id), Some(handle), Some(team), actor, true);
                assert_eq!(v.class.as_deref().map(visual), accept.then_some(vis));
                assert_eq!(v.reason.is_none(), accept);
            }
        }
    }
    #[test]
    fn no_carrier_or_unseen_team_inference() {
        assert_eq!(token("trooper_normal"), 1773848083);
        assert_eq!(token("trooper_medic"), 1003135509);
        assert_eq!(token("trooper_melee"), 2943225653);
        assert_eq!(token("trooper_zipline_container"), 3237674373);
        for team in 0..=4 {
            assert_eq!(identification("trooper_zipline_container", team), None);
            assert_eq!(identification("trooper_unknown", team), None);
        }
        for name in [
            "npc_boss_tier1",
            "npc_boss_tier2",
            "trooper_normal",
            "trooper_medic",
            "trooper_melee",
            "destroyable_building",
            "npc_base_defense_sentry",
        ] {
            assert!(identification(name, 2).unwrap().ends_with("_amber"));
            assert!(identification(name, 3).unwrap().ends_with("_sapphire"));
            assert!(identification(name, 4).is_none());
        }
        assert!(identification("npc_barrack_boss_amber", 3).is_none());
        assert_eq!(
            identification("neutral_mushroom_normal", 0),
            identification("neutral_mushroom_strong", 4)
        );
        assert_ne!(
            identification("neutral_library_normal", 0),
            identification("neutral_library_weak", 0)
        );
        assert!(identification("neutral_mushroom_normal", 2).is_none());
        assert_eq!(
            identification("npc_super_neutral", 4).as_deref(),
            Some("neutral_midboss")
        );
        assert_eq!(display("trooper_medic_sapphire"), "Sapphire Medic");
    }
}
// A shared model is a warning that two names may be visually identical.
// Guardians are the one documented exception. A visible team material and
// a separate confirmation at each reviewed size are required there.
fn appearance_family(role: &str) -> &str {
    match visual(role) {
        "guardian_amber" | "guardian_sapphire" => "guardian",
        v => v,
    }
}
fn check_models<'a>(units: impl Iterator<Item = &'a Unit>) -> Result<()> {
    let mut identities = Map::new();
    for unit in units.filter(|u| u.in_stream) {
        if let (Some(model), Some(role)) = (unit.model.as_ref(), unit.class.as_deref()) {
            let family = appearance_family(role);
            if let Some(other) = identities.insert(model, family) {
                ensure!(
                    other == family,
                    "One model maps to different visual roles {other} and {family}. Review the role mapping before using this index"
                );
            }
        }
    }
    Ok(())
}
#[test]
fn shared_model_requires_one_visual_identity_or_documented_materials() {
    let mk = |role: &str| Unit {
        in_stream: true,
        token: None,
        model: Some("same".into()),
        definition: None,
        class: Some(role.into()),
        reason: None,
    };
    for (a, b, ok) in [
        ("guardian_amber", "guardian_sapphire", true),
        ("neutral_rat", "summon_rat_amber", true),
        ("walker_amber", "walker_sapphire", true),
        ("neutral_bookmoth", "neutral_library_watcher", false),
        ("trooper_medic_sapphire", "trooper_medic_amber", false),
    ] {
        assert_eq!(check_models([mk(a), mk(b)].iter()).is_ok(), ok);
    }
}
impl Catalog {
    pub fn verify(&self, index: &replay::Index, report: &Path) -> Result<()> {
        ensure!(
            self.source.client == index.client,
            "Different NPC client version"
        );
        for a in index.frames.iter().flat_map(|f| &f.actors) {
            if a.kind.starts_with("CNPC_") || a.kind == "CCitadel_Destroyable_Building" {
                let u = a
                    .unit
                    .as_ref()
                    .context("Index without NPCs. Reindex with --npcs.")?;
                let model = u
                    .model
                    .as_deref()
                    .map(|s| u64::from_str_radix(s, 16))
                    .transpose()?;
                ensure!(
                    self.observed(u.token, model, a.team, &a.kind, u.in_stream) == *u,
                    "Changed replay unit identity"
                );
            } else {
                ensure!(a.unit.is_none(), "Spurious unit on other actor");
            }
        }
        ensure!(
            self.report(index) == read::<serde_json::Value>(report)?,
            "Unit source or summary changed"
        );
        check_models(
            index
                .frames
                .iter()
                .flat_map(|f| &f.actors)
                .filter_map(|a| a.unit.as_ref()),
        )
    }
}
#[test]
fn reads_top_level_only() -> Result<()> {
    let mut raw = String::new();
    for n in [
        "trooper_normal",
        "trooper_melee",
        "trooper_medic",
        "npc_boss_tier1",
        "npc_super_neutral",
    ] {
        raw += &format!(
            "\t{n} = \n\t{{\n\t\tm_sModelName = resource_name:\"models/test.vmdl\"\n\t\t\tm_sModelName = resource_name:\"wrong.vmdl\"\n\t}}\n"
        );
    }
    let catalog = parse(&raw)?;
    assert_eq!(catalog[&token("trooper_normal")].models[""], "models/test");
    assert!(parse(&(raw.clone() + &raw)).is_err());
    Ok(())
}

// Render metadata alone cannot establish that the team is visible. When both sides
// share a model, retain these frames for separate inspection of the rendered skin.
#[derive(Deserialize)]
struct Render {
    actors: Vec<Part>,
    viewteam: Option<u32>,
}
#[derive(Deserialize)]
struct Part {
    id: u16,
    kind: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    team: Option<u32>,
    #[serde(default)]
    relation: Option<String>,
    #[serde(default)]
    bbox: Option<[u32; 4]>,
    #[serde(default)]
    visible_px: u64,
}
impl Catalog {
    fn cast(&self, a: &Part, viewer: Option<u32>) -> Result<String> {
        let source = a.source.as_deref().context("missing unit definition")?;
        let team = a.team.context("missing actor team")?;
        let model = a.model.as_deref().context("missing unit model")?;
        let name = identification(source, team).context("unknown unit type or team")?;
        let d = self
            .definitions
            .get(&token(source))
            .filter(|d| d.name == source)
            .context("definition not in installed game")?;
        let expected = match team {
            2 | 3 => {
                let relation = if team
                    == viewer
                        .filter(|v| side(*v).is_some())
                        .context("viewer team")?
                {
                    "ally"
                } else {
                    "enemy"
                };
                ensure!(
                    a.relation.as_deref() == Some(relation),
                    "team and viewer relation conflict"
                );
                let which = if team == 2 { "Amber" } else { "Sapphire" };
                let other = if team == 2 { "Sapphire" } else { "Amber" };
                let expected = d
                    .models
                    .get(which)
                    .or_else(|| d.models.get(""))
                    .context("team model missing")?;
                fn stem(s: &str) -> &str {
                    s.rsplit('/').next().unwrap()
                }
                let different = d
                    .models
                    .get(other)
                    .is_some_and(|v| stem(v) != stem(expected));
                ensure!(
                    shared(visual(&name))
                        || different
                        || stem(expected).contains(side(team).unwrap()),
                    "team appearance needs pixel review: {name}"
                );
                expected
            }
            0 | 4 => {
                ensure!(
                    name.starts_with("neutral_") && a.relation.as_deref() == Some("neutral"),
                    "neutral relation conflict"
                );
                d.models.get("").context("neutral model missing")?
            }
            _ => bail!("unknown team"),
        };
        ensure!(
            Some(model) == expected.rsplit('/').next(),
            "unit model does not match definition and team"
        );
        Ok(visual(&name).to_owned())
    }

    pub fn populate(
        &self,
        s: &mut dataset::Sample,
        wh: (u32, u32),
        size: u32,
    ) -> Result<Option<String>> {
        ensure!(s.evidence == "synthetic_mask", "No unit mask");
        ensure!(
            s.objects.iter().all(|x| x.class.starts_with("hero_")),
            "Unit expansion requires the original hero mask manifest"
        );
        let p = &s.origin.as_ref().context("Missing unit cast")?.file;
        let render: Render = read(p)?;
        let mask = image::open(s.mask.as_ref().context("Missing unit mask")?)?;
        let bounds = dataset::bounds(mask.as_luma16().context("Expected 16-bit instances")?);
        let mut add = vec![];
        for (&id, kind) in &s.mask_excludes {
            if kind == "orb" {
                continue;
            }
            let a = render
                .actors
                .iter()
                .find(|x| x.id == id)
                .context("Unmapped unit")?;
            ensure!(*kind == a.kind, "Wrong actor family");
            let &(bbox, pixels) = bounds.get(&id).context("No unit pixels")?;
            if s.view == "hud" {
                ensure!(
                    a.bbox == Some(bbox) && a.visible_px == pixels,
                    "Unit bounds differ from stored render"
                );
            }
            let class = match self.cast(a, render.viewteam) {
                Ok(key) => key,
                Err(e) => return Ok(Some(format!("actor {id}: {e}"))),
            };
            let (w, h) = wh;
            let (nw, nh, _, _) = dataset::letter(w, h, size);
            let area = (bbox[2] - bbox[0]) as f64 * (bbox[3] - bbox[1]) as f64;
            let support = pixels as f64 * (nw as f64 / w as f64) * (nh as f64 / h as f64);
            let shortest = (((bbox[2] - bbox[0]) * nw) as f64 / w as f64)
                .min(((bbox[3] - bbox[1]) * nh) as f64 / h as f64);
            if support < 64. || shortest < 8. || pixels as f64 / area < 0.08 {
                return Ok(Some(format!(
                    "actor {id}: {class} too little visible support at {size}"
                )));
            }
            add.push(dataset::Item {
                id,
                class,
                bbox,
                pixels,
                team: a.team,
                relation: a.relation.clone(),
            });
        }
        for item in add {
            s.mask_excludes.remove(&item.id);
            s.objects.push(item);
        }
        ensure!(
            s.mask_excludes.values().all(|v| v == "orb"),
            "Unresolved visible unit"
        );
        Ok(None)
    }
}
/// Keep actor identity and team in the source audit. Only assign separate
/// detector IDs when a stable team cue is supported by the game assets and
/// visible in the reviewed view. Viewer-relative and unknown skins share an ID.
pub fn shared(role: &str) -> bool {
    matches!(
        role,
        "walker"
            | "base_sentry"
            | "summon_turret"
            | "summon_leech"
            | "summon_skeleton"
            | "summon_familiar"
            | "summon_bishop"
            | "summon_queen"
            | "rat"
    )
}
pub fn visual(source: &str) -> &str {
    // All three source roles can render the very same ratking_minion.
    // Preserve their relationship outside the image class.
    if matches!(
        source,
        "neutral_rat" | "summon_rat" | "summon_rat_amber" | "summon_rat_sapphire"
    ) {
        return "rat";
    }
    match source.rsplit_once('_') {
        Some((role, "amber" | "sapphire")) if shared(role) => role,
        _ => source,
    }
}
/// Source actors still participate in visibility and full-frame review.
pub(crate) fn target(key: &str) -> bool {
    key.strip_prefix("hero_")
        .is_some_and(|id| id.parse::<u32>().is_ok_and(|n| n != 0))
        || include_str!("targets.txt")
            .lines()
            .any(|name| name == visual(key))
}
#[test]
fn studio_objectives_still_require_the_exact_model_team_and_bullet_policy() -> Result<()> {
    let source = install::Source {
        build: 27678042,
        client: 6965,
        revision: 1,
        hashes: Map::new(),
    };
    let mut catalog = Catalog {
        definitions: parse(&sample_definitions())?,
        digest: String::new(),
        source,
    };
    let guardian = token("npc_boss_tier1");
    let extra = ["guardian_amber".to_owned()];
    let classify = |catalog: &Catalog, team, model: &str, selected: &[String]| {
        catalog.client_class(guardian, team, "CNPC_TrooperBoss", model, selected)
    };
    let correct = "models/test.vmdl";
    assert!(classify(&catalog, 2, correct, &[])?.is_none());
    assert_eq!(
        classify(&catalog, 2, correct, &extra)?.as_deref(),
        Some("guardian_amber")
    );
    assert!(classify(&catalog, 3, correct, &extra).is_err());
    assert!(classify(&catalog, 2, "models/other.vmdl", &extra).is_err());
    catalog
        .definitions
        .get_mut(&guardian)
        .unwrap()
        .blocks_bullets = true;
    assert!(classify(&catalog, 2, correct, &extra).is_err());
    Ok(())
}

#[test]
fn targets_require_evidence_and_exclude_objectives() {
    let names = include_str!("targets.txt").lines().collect::<Set<_>>();
    assert_eq!(names.len(), 19);
    for key in [
        "hero_12",
        "trooper_medic_amber",
        "trooper_ranged_sapphire",
        "summon_turret_amber",
        "summon_skeleton_sapphire",
        "neutral_plant",
    ] {
        assert!(target(key), "{key}");
    }
    for key in [
        "guardian_amber",
        "guardian_sapphire",
        "base_guardian_sapphire",
        "neutral_midboss",
        "walker",
        "walker_amber",
        "walker_sapphire",
        "patron_amber",
        "shrine_sapphire",
        "base_sentry_sapphire",
        "base_sentry",
        "neutral_sinners_sacrifice",
        "summon_bishop",
        "summon_queen_sapphire",
        "unknown",
        "neutral_bug",
        "hero_",
        "hero_0",
    ] {
        assert!(!target(key), "{key}");
    }
}
pub fn source_matches(source: &str, team: Option<u32>) -> bool {
    if source.starts_with("hero_") {
        return true;
    }
    match team {
        Some(0 | 4) => {
            source.starts_with("neutral_")
                && !source.ends_with("_amber")
                && !source.ends_with("_sapphire")
        }
        Some(n @ (2 | 3)) => {
            !source.starts_with("neutral_")
                && source
                    .rsplit_once('_')
                    .is_some_and(|(_, v)| Some(v) == side(n))
        }
        _ => false,
    }
}
pub fn validate_team(class: &str, team: Option<u32>) -> bool {
    if class == "rat" {
        return matches!(team, Some(0 | 2 | 3 | 4));
    }
    if shared(class) {
        return matches!(team, Some(2 | 3));
    }
    visual(class) == class && source_matches(class, team)
}
impl Catalog {
    pub fn visual_classes(&self) -> Set<String> {
        self.classes()
            .iter()
            .map(|n| visual(n).to_owned())
            .collect()
    }
    pub fn class_links(&self) -> Map<String, String> {
        self.classes()
            .into_iter()
            .map(|s| {
                let v = visual(&s).to_string();
                (s, v)
            })
            .collect()
    }
}
#[test]
fn same_rat_model_across_neutral_and_summoned_sources() {
    for (key, t) in [
        ("neutral_rat", 4),
        ("neutral_rat", 0),
        ("summon_rat_amber", 2),
        ("summon_rat_sapphire", 3),
    ] {
        assert_eq!(visual(key), "rat");
        assert!(source_matches(key, Some(t)));
        assert!(validate_team(visual(key), Some(t)));
        assert!(!validate_team(key, Some(t)));
    }
    assert!(!validate_team("rat", None));
    assert!(!validate_team("rat", Some(1)));
    assert!(!source_matches("neutral_rat", Some(3)));
    assert!(!source_matches("summon_rat_sapphire", Some(4)));
}
#[test]
fn team_identity_does_not_create_hidden_classes() {
    for k in [
        "walker",
        "base_sentry",
        "summon_bishop",
        "summon_leech",
        "summon_turret",
        "summon_queen",
        "summon_skeleton",
        "summon_familiar",
    ] {
        for (t, s) in [(2, "amber"), (3, "sapphire")] {
            let original = format!("{k}_{s}");
            assert_eq!(visual(&original), k);
            assert!(validate_team(k, Some(t)));
            assert!(!validate_team(&original, Some(t)));
            assert!(source_matches(&original, Some(t)));
            assert!(!source_matches(&original, Some(5 - t)));
        }
        assert!(!validate_team(k, Some(4)));
        assert!(!validate_team(k, None));
    }
    for k in [
        "guardian",
        "trooper_medic",
        "trooper_ranged",
        "trooper_melee",
        "base_guardian",
        "shrine",
        "patron",
    ] {
        assert_ne!(
            visual(&format!("{k}_amber")),
            visual(&format!("{k}_sapphire"))
        );
        assert!(validate_team(&format!("{k}_amber"), Some(2)));
        assert!(!validate_team(&format!("{k}_sapphire"), Some(2)));
    }
    assert_eq!(visual("neutral_library_watcher"), "neutral_library_watcher");
    assert_eq!(visual("hero_20"), "hero_20");
}
