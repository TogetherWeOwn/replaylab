//! Resolve class and state filters once, then apply those same choices to every pass of a held frame.
use crate::{
    client_receipt::Actor,
    replay_types::{self, Choice},
};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use source2_demo::prelude::{
    Context, DemoRunner, Entity, Interests, Observer, ObserverResult, Parser,
};
use std::collections::{BTreeMap as Map, BTreeSet as Set};
use std::{fs::File, io::BufReader, path::Path};

pub(crate) fn check_render_keys(keys: &[String]) -> Result<()> {
    use std::sync::LazyLock;
    static KNOWN: LazyLock<Set<String>> = LazyLock::new(|| {
        let mut keys: Set<String> =
            serde_json::from_str(include_str!("../studio/classes.json")).expect("packaged classes");
        let catalog: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../studio/catalog.json")).expect("packaged roles");
        keys.extend(
            catalog
                .into_iter()
                .map(|row| row["key"].as_str().expect("role key").to_owned()),
        );
        keys.extend(replay_types::catalog().iter().map(|row| row.key.clone()));
        keys
    });
    let mut seen = Set::new();
    ensure!(
        keys.iter()
            .all(|key| KNOWN.contains(key) && seen.insert(key)),
        "Unknown or repeated render class"
    );
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Hit {
    pub class: String,
    pub serial: u32,
    pub key: String,
}

pub(crate) type Hits = Map<u16, Hit>;
type States = Map<&'static str, Vec<&'static Choice>>;

fn selected_states(keys: &Set<&str>) -> States {
    let mut states = States::new();
    if !keys
        .iter()
        .any(|key| key.starts_with("net_") && key.contains("__"))
    {
        return states;
    }
    for choice in replay_types::catalog() {
        if keys.contains(choice.key.as_str())
            && choice.state.is_some()
            && !keys.contains(replay_types::type_key(&choice.class).as_str())
        {
            states.entry(&choice.class).or_default().push(choice);
        }
    }
    states
}

fn observe(e: &Entity, options: &States) -> Option<Hit> {
    if e.left_stream() {
        return None;
    }
    let class = e.class().name();
    let choice = options.get(class)?.iter().find(|row| {
        row.state.as_ref().is_some_and(|(field, value)| {
            e.get_property(field)
                .ok()
                .and_then(|v| crate::replay::entity_index::state_value(field, v))
                == Some(*value)
        })
    })?;
    Some(Hit {
        class: class.to_owned(),
        serial: e.serial(),
        key: choice.key.clone(),
    })
}

struct Snapshots {
    ticks: Set<u32>,
    wanted: States,
    orbs: Set<String>,
    found: Map<u32, Hits>,
}
impl Observer for Snapshots {
    fn interests(&self) -> Interests {
        Interests::TICK_END | Interests::ENTITY_STATE
    }
    fn on_tick_end(&mut self, c: &Context) -> ObserverResult {
        if self.ticks.contains(&c.tick()) {
            let seconds = (!self.orbs.is_empty())
                .then(|| crate::replay::game_seconds(c))
                .flatten();
            let hits = c
                .entities()
                .iter()
                .filter_map(|e| {
                    let id = u16::try_from(e.index()).ok()?;
                    if !self.orbs.is_empty() && e.class().name() == "CItemXP" && !e.left_stream() {
                        let phase = crate::replay::orb_phase(e, seconds?)?;
                        return self.orbs.contains(phase).then(|| {
                            (
                                id,
                                Hit {
                                    class: "CItemXP".into(),
                                    serial: e.serial(),
                                    key: phase.into(),
                                },
                            )
                        });
                    }
                    Some((id, observe(e, &self.wanted)?))
                })
                .collect();
            self.found.insert(c.tick(), hits);
        }
        Ok(())
    }
}

pub(crate) fn snapshots(
    path: &Path,
    keys: &[String],
    ticks: impl IntoIterator<Item = u32>,
) -> Result<Map<u32, Hits>> {
    let selected = keys.iter().map(String::as_str).collect();
    let wanted = selected_states(&selected);
    let orbs: Set<_> = keys
        .iter()
        .filter(|key| matches!(key.as_str(), "soul_ready" | "soul_closed" | "soul_expired"))
        .cloned()
        .collect();
    if wanted.is_empty() && orbs.is_empty() {
        return Ok(Map::new());
    }
    let ticks: Set<_> = ticks.into_iter().collect();
    let end = ticks.last().copied().context("Missing recorded tick")?;
    let mut parser = Parser::from_reader(BufReader::new(File::open(path)?))?;
    let observer = parser.add_observer(Snapshots {
        ticks,
        wanted,
        orbs,
        found: Map::new(),
    });
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        parser.run_to_tick(end.saturating_add(1))
    }))
    .map_err(|_| anyhow::anyhow!("Cannot resolve selected replay states"))??;
    let mut data = observer.borrow_mut();
    ensure!(
        data.found.len() == data.ticks.len(),
        "Missing recorded state frame"
    );
    Ok(std::mem::take(&mut data.found))
}
pub(crate) struct Filter<'a> {
    keys: Set<&'a str>,
    units: &'a Map<u32, Vec<u8>>,
    specific_heroes: bool,
}
impl<'a> Filter<'a> {
    pub fn new(keys: &'a [String], units: &'a Map<u32, Vec<u8>>) -> Self {
        Self {
            keys: keys.iter().map(String::as_str).collect(),
            units,
            specific_heroes: keys.iter().any(|key| key.starts_with("hero_")),
        }
    }
    fn raw(&self, kind: &str, id: u16, serial: u32, hits: &Hits) -> bool {
        self.keys.contains(replay_types::type_key(kind).as_str())
            || hits.get(&id).is_some_and(|h| {
                h.serial == serial && h.class == kind && self.keys.contains(h.key.as_str())
            })
    }
    pub fn actor(&self, a: &Actor, hits: &Hits) -> bool {
        if let Some(hero) = a.hero
            && self.specific_heroes
        {
            return self.keys.contains(format!("hero_{hero}").as_str());
        }
        if self.raw(&a.kind, a.entity, a.serial, hits) {
            return true;
        }
        if a.kind == "CNecro_HauntingSkullEntity" {
            return self.keys.contains("deadhead");
        }
        a.token
            .and_then(|k| self.units.get(&k))
            .is_some_and(|teams| teams.contains(&a.team))
    }
    pub fn item(&self, m: &Item, hits: &Hits) -> bool {
        if m.kind == "CItemXP"
            && ["soul_ready", "soul_closed", "soul_expired"]
                .iter()
                .any(|k| self.keys.contains(k))
        {
            return hits.get(&m.entity).is_some_and(|h| {
                h.class == m.kind && h.serial == m.serial && self.keys.contains(h.key.as_str())
            });
        }
        if self.raw(&m.kind, m.entity, m.serial, hits) {
            return true;
        }
        let alias = match m.kind.as_str() {
            "CCitadel_Destroyable_Building" => {
                return self.keys.contains("destroyable_building")
                    || match m.team {
                        2 => self.keys.contains("shrine_amber"),
                        3 => self.keys.contains("shrine_sapphire"),
                        _ => false,
                    };
            }
            "CCitadel_Priest_SlideTrap" => "priest_slide_trap",
            "CCitadel_BreakableProp" => "breakable_prop",
            "CCitadel_Pickup_ArtistDrawing" => "pickup_artist_drawing",
            "CCitadel_Pickup_AssignedCurrencies" => "pickup_assigned_currencies",
            "CCitadel_Pickup_Gold" => "pickup_gold",
            "CCitadel_Pickup_Health" => "pickup_health",
            "CCitadel_Pickup_Modifier" => "pickup_modifier",
            "CCitadel_Pickup_NecroDeath" => "pickup_necro_death",
            "CCitadel_Pickup_SoulBag" => "pickup_soul_bag",
            "CCitadel_Hideout_Ball" => "citadel_hideout_ball",
            "CCitadelViscousBall" => "citadel_viscous_ball",
            "CCitadel_FissureWall" => "citadel_fissure_wall",
            "CCitadel_Bounce_Pad" => "citadel_bounce_pad",
            "CCitadel_CatAnimating" => "citadel_cat_animating",
            "CCitadel_SpiderAnimating" => "citadel_spider_animating",
            "CCitadel_Artist_StrokeBlocker" => "citadel_artist_strokeblocker",
            _ => return false,
        };
        self.keys.contains(alias)
    }
}
#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Item {
    pub entity: u16,
    pub serial: u32,
    pub kind: String,
    pub team: u8,
    pub drawable: bool,
    pub excluded: bool,
}

pub(crate) fn item_kind(class: &str) -> bool {
    use std::sync::LazyLock;
    static TYPES: LazyLock<Set<&'static str>> = LazyLock::new(|| {
        let types: replay_types::Types =
            serde_json::from_str(include_str!("../studio/replay-types-6965.json"))
                .expect("packaged scene types");
        replay_types::catalog()
            .iter()
            .filter(|c| c.state.is_none())
            .map(|c| c.class.as_str())
            .filter(|&name| {
                let ty = &types[name];
                (ty.contains_key("m_bRenderToCubemaps") || ty.contains_key("m_nRenderMode"))
                    && !name.starts_with("CNPC_")
                    && !name.contains("Trigger")
                    && !name.contains("Volume")
                    && (name.starts_with("CCitadel_")
                        || name.starts_with("CCitadelItemPickup")
                        || name.starts_with("CCitadelDruid")
                        || name.contains("Projectile")
                        || matches!(
                            name,
                            "CItemXP"
                                | "CItemExplosiveBarrel"
                                | "CItemCrate"
                                | "CPhysicsProp"
                                | "CDynamicProp"
                                | "CCitadelViscousBall"
                                | "CRagdollProp"
                                | "CRagdollPropAttached"
                                | "CPropParadeFloat"
                                | "CBreakable"
                                | "CBreakableProp"
                        ))
                    && !name.contains("Spawner")
                    && !name.contains("Ability")
            })
            .collect()
    });
    TYPES.contains(class)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires local state selection captures and their original 6965 recording"]
    fn original_state_pair_replays_the_same_frame_with_and_without_a_skull() -> Result<()> {
        use crate::client_receipt::Proof;
        let dir = std::path::PathBuf::from(std::env::var("REPLAYLAB_STATE_FIXTURES")?);
        let home = crate::home()?;
        let path = home.join("library/160831926/160831926.dem");
        let catalog = crate::npc::Catalog::current(&home)?;
        for (case, included) in [("state49-A", true), ("state49-B", false)] {
            let root = dir.join(case);
            let mut proof: Proof = crate::read(&root.join("visibility.json"))?;
            let frame: serde_json::Value = crate::read(&root.join("frame.json"))?;
            assert_eq!(frame["source"]["tick"], 3296);
            assert_eq!(
                frame["visibility_sha256"],
                crate::install::sha(&root.join("visibility.json"))?
            );
            assert_eq!(
                frame["png_sha256"],
                crate::install::sha(&root.join("frame.png"))?
            );
            let selection = proof.selection.as_mut().context("No render selection")?;
            selection.check(&proof.actors, &catalog)?;
            selection.check_states(&path, 3296)?;
            assert_eq!(selection.states.contains_key(&3267), included);
            assert_eq!(selection.excluded.contains(&3267), !included);
            assert_eq!(
                selection
                    .items
                    .iter()
                    .filter(|m| m.drawable && !m.excluded)
                    .count(),
                if included { 4 } else { 0 }
            );
            let active = proof
                .actors
                .iter()
                .filter(|a| a.drawable)
                .map(|a| a.entity)
                .collect::<Vec<_>>();
            let owners = crate::client_depth::restore(
                &root.join("depth"),
                &proof.passes,
                &active,
                1280,
                720,
            )?;
            let found = crate::dataset::bounds(&owners);
            assert_eq!(found.contains_key(&3267), included);
            if included {
                assert_eq!(found[&3267], ([653, 348, 701, 403], 1790))
            }
            let item = &mut selection.items[0];
            item.excluded = !item.excluded;
            assert!(selection.check(&proof.actors, &catalog).is_err());
        }
        Ok(())
    }
    #[test]
    fn known_targets_are_distinct_from_the_world_and_actor_probes() {
        for name in [
            "CItemXP",
            "CCitadel_Priest_SlideTrap",
            "CCitadel_Destroyable_Building",
            "CCitadel_BreakableProp",
            "CCitadel_Pickup_Health",
            "CDynamicProp",
            "CCitadel_Projectile_Guided_Arrow",
        ] {
            assert!(item_kind(name), "{name}");
        }
        for name in [
            "CWorld",
            "CCitadelPlayerPawn",
            "CNPC_Trooper",
            "CCitadelTeleportTrigger",
            "CNecro_HauntingSkullEntity",
            "CEnvironmentLight",
            "CCitadel_PickupItemSpawner",
            "Unknown",
        ] {
            assert!(!item_kind(name), "{name}");
        }
    }
    #[test]
    fn named_heroes_override_the_broad_player_type() {
        let mut actor = Actor {
            entity: 6,
            serial: 4,
            kind: "CCitadelPlayerPawn".into(),
            hero: Some(6),
            team: 2,
            token: None,
            model: None,
            origin: [0.; 3],
            drawable: true,
        };
        let keys = ["hero_2".into(), "net_ccitadelplayerpawn".into()];
        let teams = Map::new();
        let filter = Filter::new(&keys, &teams);
        assert!(!filter.actor(&actor, &Hits::new()));
        actor.hero = Some(2);
        assert!(filter.actor(&actor, &Hits::new()));
    }
    #[test]
    fn an_observation_never_follows_a_reused_slot() {
        let key = replay_types::state_key("CCitadel_Priest_SlideTrap", "m_bArmed", 1);
        let mut item = Item {
            entity: 16,
            serial: 78,
            kind: "CCitadel_Priest_SlideTrap".into(),
            team: 2,
            drawable: true,
            excluded: false,
        };
        let matches = Hits::from([(
            16,
            Hit {
                class: item.kind.clone(),
                serial: item.serial,
                key: key.clone(),
            },
        )]);
        let keys = [key];
        let units = Map::new();
        let filter = Filter::new(&keys, &units);
        assert!(!filter.item(&item, &Hits::new()));
        assert!(filter.item(&item, &matches));
        item.serial = 79;
        assert!(!filter.item(&item, &matches));
    }
}
