//! Offline damage evidence. A missing message is never a negative label.
use super::{
    Recording,
    play::{Play, Rules},
    uint,
};
use crate::{install, npc};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use source2_demo::{prelude::*, proto::CCitadelUserMessageDamage as Damage};
use std::collections::{BTreeMap, BTreeSet};
use std::{fs::File, io::BufReader, path::Path};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Handle {
    pub(crate) id: u32,
    pub(crate) serial: u32,
}
impl From<&Entity> for Handle {
    fn from(x: &Entity) -> Self {
        Self {
            id: x.index(),
            serial: x.serial(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Exchange {
    #[serde(rename = "match")]
    pub(crate) mid: u32,
    pub(crate) kind: String,
    pub(crate) hero: Handle,
    pub(crate) unit: Handle,
    pub(crate) shot: u32,
    pub(crate) retaliation: Option<u32>,
}

#[derive(Serialize)]
struct Hit {
    tick: u32,
    net: u32,
    hero: Handle,
    unit: Handle,
    class: String,
    team: u8,
    hero_attacks: bool,
    kind: Option<i32>,
    lost: i32,
    bullet: bool,
}
#[derive(Default)]
struct Combat {
    catalog: Option<npc::Catalog>,
    hits: Vec<Hit>,
    unresolved: u64,
    unclassified: u64,
    unknown: BTreeMap<String, u64>,
    samples: BTreeMap<String, u32>,
    fields: BTreeMap<String, BTreeMap<String, u32>>,
}
fn bullet(kind: Option<i32>, lost: i32) -> bool {
    kind == Some(1) && lost > 0
}

impl Observer for Combat {
    fn interests(&self) -> Interests {
        Interests::CITADEL_USER_MESSAGE | Interests::ENTITY_STATE
    }
    fn on_citadel_user_message(
        &mut self,
        c: &Context,
        k: CitadelUserMessageIds,
        bytes: &[u8],
    ) -> ObserverResult {
        if !matches!(k, CitadelUserMessageIds::KEUserMsgDamage) {
            return Ok(());
        }
        let m = Damage::decode(bytes)?;
        let lost = m.health_lost.unwrap_or_default();
        if lost <= 0 || m.is_secondary_stat == Some(true) {
            return Ok(());
        }
        let find = |n: Option<i32>| c.entities().get_by_index(usize::try_from(n?).ok()?).ok();
        let (Some(a), Some(v)) = (find(m.entindex_attacker), find(m.entindex_victim)) else {
            self.unresolved += 1;
            return Ok(());
        };
        if a.left_stream()
            || v.left_stream()
            || !m
                .server_tick
                .and_then(|t| u32::try_from(t).ok())
                .is_some_and(|t| t.abs_diff(c.net_tick()) <= 1)
        {
            self.unresolved += 1;
            return Ok(());
        }
        let pawn = |x: &Entity| x.class().name() == "CCitadelPlayerPawn";
        let (hero, x, hero_attacks) = match (pawn(a), pawn(v)) {
            (true, false) => (a, v, true),
            (false, true) => (v, a, false),
            _ => return Ok(()),
        };
        let name = x.class().name();
        if !name.starts_with("CNPC_") && name != "CCitadel_Destroyable_Building" {
            return Ok(());
        }
        let team = |e: &Entity| match e.get_property("m_iTeamNum") {
            Ok(FieldValue::Unsigned8(t)) => Some(*t),
            _ => None,
        };
        let Some(side @ (2 | 3)) = team(hero) else {
            return Ok(());
        };
        if team(x) == Some(side) {
            return Ok(());
        }
        let model = match x.get_property("CBodyComponent.m_skeletonInstance.m_modelState.m_hModel")
        {
            Ok(FieldValue::Unsigned64(m)) => Some(*m),
            _ => None,
        };
        let u = self.catalog.as_ref().context("missing catalog")?.observed(
            uint(x, "m_nSubclassID"),
            model,
            team(x),
            name,
            true,
        );
        let Some(key) = u.class else {
            self.unclassified += 1;
            *self
                .unknown
                .entry(format!("{} {:?} {:?}", name, u.definition, u.reason))
                .or_default() += 1;
            return Ok(());
        };
        for ent in [hero, x] {
            let key = ent.class().name();
            let count = self.samples.entry(key.to_owned()).or_default();
            if *count >= 64 {
                continue;
            }
            *count += 1;
            let fields = self.fields.entry(key.to_owned()).or_default();
            for f in ent.fields() {
                if f.value.is_some()
                    && [
                        "anim",
                        "sequence",
                        "pose",
                        "bone",
                        "cycle",
                        "rotation",
                        "angeye",
                        "ragdoll",
                        "skeletoninstance.m_modelstate.m_hmodel",
                    ]
                    .iter()
                    .any(|q| f.name.to_ascii_lowercase().contains(q))
                {
                    *fields.entry(f.name).or_default() += 1;
                }
            }
        }
        self.hits.push(Hit {
            tick: c.tick(),
            net: c.net_tick(),
            hero: hero.into(),
            unit: x.into(),
            class: npc::visual(&key).into(),
            team: team(x).unwrap_or_default(),
            hero_attacks,
            kind: m.citadel_type,
            lost,
            bullet: hero_attacks && bullet(m.citadel_type, lost),
        });
        Ok(())
    }
}

fn verified_scan(recording: &Recording, catalog: npc::Catalog) -> Result<(Play, Combat)> {
    ensure!(
        recording.client() == catalog.source.client,
        "Client changed before combat scan"
    );
    let mut p = Parser::from_reader(BufReader::new(File::open(&recording.path)?))?;
    let rules = p.register_observer::<Rules>();
    let data = p.register_observer::<Combat>();
    data.borrow_mut().catalog = Some(catalog);
    p.run_to_end()?;
    let window = rules.borrow().finish(recording.match_id())?;
    ensure!(
        p.context().game_build() == recording.client(),
        "Client mismatch during combat scan"
    );
    recording.check()?;
    let mut data = std::mem::take(&mut *data.borrow_mut());
    data.hits.retain(|h| window.contains(h.tick));
    Ok((window, data))
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Encounters {
    #[default]
    Neutrals,
    Troopers,
    Summons,
    All,
}

impl Encounters {
    pub(crate) fn accepts(self, class: &str) -> bool {
        npc::target(class)
            && match self {
                Self::Neutrals => class.starts_with("neutral_"),
                Self::Troopers => class.starts_with("trooper_"),
                Self::Summons => class.starts_with("summon_"),
                Self::All => !class.starts_with("hero_"),
            }
    }

    fn eligible(self, hit: &Hit) -> bool {
        self.accepts(&hit.class)
            && if hit.class.starts_with("neutral_") {
                hit.team == 4
            } else {
                matches!(hit.team, 2 | 3)
                    && npc::validate_team(&hit.class, Some(u32::from(hit.team)))
            }
    }
}
fn pair_hits(encounters: Encounters, mid: u32, hits: &[Hit]) -> Vec<Exchange> {
    let mut last = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut pairs = Vec::new();
    for hit in hits {
        if !encounters.eligible(hit) {
            continue;
        }
        let key = (hit.class.as_str(), hit.team, hit.hero, hit.unit);
        if hit.class.starts_with("summon_") {
            if hit.bullet && seen.insert(key) {
                pairs.push(Exchange {
                    mid,
                    kind: hit.class.clone(),
                    hero: hit.hero,
                    unit: hit.unit,
                    shot: hit.tick,
                    retaliation: None,
                });
            }
            continue;
        }
        if hit.bullet {
            last.insert(key, hit);
        }
        if hit.hero_attacks {
            continue;
        }
        let Some(shot) = last.get(&key) else {
            continue;
        };
        let elapsed = hit.tick.saturating_sub(shot.tick);
        if !(1..=128).contains(&elapsed)
            || hit.net.checked_sub(shot.net) != Some(elapsed)
            || !seen.insert(key)
        {
            continue;
        }
        pairs.push(Exchange {
            mid,
            kind: hit.class.clone(),
            hero: hit.hero,
            unit: hit.unit,
            shot: shot.tick,
            retaliation: Some(hit.tick),
        });
    }
    pairs
}

pub(crate) fn exchanges(
    encounters: Encounters,
    recording: &Recording,
    catalog: npc::Catalog,
) -> Result<(Vec<Exchange>, npc::Catalog)> {
    let (_, data) = verified_scan(recording, catalog)?;
    let pairs = pair_hits(encounters, recording.match_id(), &data.hits);
    Ok((pairs, data.catalog.context("Missing unit catalog")?))
}

pub(crate) fn run(
    home: &Path,
    mid: u32,
    out: &Path,
    prepared: Option<install::Generation>,
) -> Result<()> {
    ensure!(!out.exists(), "Choose a new report");
    let study = install::Study::open(home, prepared)?;
    let recording = Recording::open(home, mid, study.source.client)?;
    let (window, data) = verified_scan(&recording, study.catalog()?)?;
    study.check()?;
    let cat = data.catalog.as_ref().context("Missing unit catalog")?;
    let report = serde_json::json!({"match_id":mid,"client":recording.client(),"demo":recording.digest(),"units":cat.digest,"play":window,"unresolved":data.unresolved,"unclassified":data.unclassified,"fields":data.fields,"samples":data.samples,"unknown":data.unknown,"hits":data.hits,"note":"Research only. Positive hero and NPC health loss events. A missing event cannot establish immunity."});
    let mut tmp = tempfile::NamedTempFile::new_in(out.parent().context("Missing parent")?)?;
    serde_json::to_writer(&mut tmp, &report)?;
    tmp.persist_noclobber(out)?;
    println!(
        "{mid}: {} interactions, {} bullet hits",
        data.hits.len(),
        data.hits.iter().filter(|h| h.bullet).count()
    );
    Ok(())
}
#[test]
fn health_loss_and_bullet_category_are_both_required() {
    assert!(bullet(Some(1), 1));
    for (kind, hp) in [
        (None, 2),
        (Some(1), 0),
        (Some(1), -2),
        (Some(2), 30),
        (Some(3), 4),
    ] {
        assert!(!bullet(kind, hp))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hit(tick: u32, hero_attacks: bool) -> Hit {
        Hit {
            tick,
            net: tick + 50,
            hero: Handle { id: 1, serial: 5 },
            unit: Handle { id: 2, serial: 6 },
            class: "neutral_plant".into(),
            team: 4,
            hero_attacks,
            kind: Some(1),
            lost: 2,
            bullet: hero_attacks,
        }
    }

    #[test]
    fn requires_a_hero_bullet_and_a_reply() {
        assert!(pair_hits(Encounters::Neutrals, 7, &[]).is_empty());
        assert!(pair_hits(Encounters::Neutrals, 7, &[hit(100, true)]).is_empty());
        assert!(pair_hits(Encounters::Neutrals, 7, &[hit(100, false)]).is_empty());
        let ability = Hit {
            kind: Some(2),
            bullet: false,
            ..hit(100, true)
        };
        assert!(pair_hits(Encounters::Neutrals, 7, &[ability, hit(101, false)]).is_empty());
    }

    #[test]
    fn both_clocks_must_advance_one_to_128_ticks() {
        for (tick, net) in [(99, 149), (100, 150), (101, 149), (130, 181), (229, 279)] {
            let reply = Hit {
                net,
                ..hit(tick, false)
            };
            assert!(pair_hits(Encounters::Neutrals, 7, &[hit(100, true), reply]).is_empty());
        }
        for tick in [101, 228] {
            assert_eq!(
                pair_hits(Encounters::Neutrals, 7, &[hit(100, true), hit(tick, false)]).len(),
                1
            );
        }
    }

    #[test]
    fn first_valid_reply_uses_the_last_bullet_once() {
        let hits = [
            hit(100, true),
            hit(120, true),
            hit(120, false),
            hit(130, false),
            hit(131, false),
            hit(140, true),
            hit(141, false),
        ];
        assert_eq!(
            json!(pair_hits(Encounters::Neutrals, 7, &hits)),
            json!([{
                "match": 7, "kind": "neutral_plant",
                "hero": {"id": 1, "serial": 5}, "unit": {"id": 2, "serial": 6},
                "shot": 120, "retaliation": 130
            }])
        );
    }

    #[test]
    fn separate_lives_match_in_reply_order() {
        let hero = Handle { id: 1, serial: 9 };
        let unit = Handle { id: 2, serial: 8 };
        let hits = [
            hit(100, true),
            Hit {
                hero,
                ..hit(101, false)
            },
            Hit {
                unit,
                ..hit(102, false)
            },
            Hit {
                hero,
                ..hit(103, true)
            },
            Hit {
                unit,
                ..hit(104, true)
            },
            Hit {
                unit,
                ..hit(105, false)
            },
            Hit {
                hero,
                ..hit(106, false)
            },
            hit(107, false),
        ];
        let pairs = pair_hits(Encounters::Neutrals, 7, &hits);
        let order: Vec<_> = pairs
            .iter()
            .map(|p| (p.shot, p.retaliation.unwrap()))
            .collect();
        assert_eq!(order, [(104, 105), (103, 106), (100, 107)]);
    }

    #[test]
    fn target_families_require_damage_correct_sides_and_exact_identity() {
        let lane = [hit(90, true), hit(91, false)].map(|h| Hit {
            class: "trooper_ranged_amber".into(),
            team: 2,
            ..h
        });
        assert!(pair_hits(Encounters::Neutrals, 1, &lane).is_empty());
        assert!(pair_hits(Encounters::Troopers, 1, &lane[..1]).is_empty());
        assert_eq!(
            pair_hits(Encounters::All, 1, &lane)[0].retaliation,
            Some(91)
        );
        let bad = lane.map(|h| Hit { team: 3, ..h });
        assert!(pair_hits(Encounters::All, 1, &bad).is_empty());
        let summons = [hit(5, false), hit(9, true), hit(10, true)].map(|h| Hit {
            class: "summon_turret".into(),
            team: 3,
            ..h
        });
        assert!(pair_hits(Encounters::Troopers, 1, &summons).is_empty());
        let paired = pair_hits(Encounters::Summons, 1, &summons);
        assert_eq!(paired.len(), 1);
        assert_eq!((paired[0].shot, paired[0].retaliation), (9, None));
        for key in [
            "hero_12",
            "guardian_amber",
            "walker_amber",
            "neutral_midboss",
            "summon_bishop",
            "neutral_sinners_sacrifice",
        ] {
            assert!(!Encounters::All.accepts(key));
        }
    }

    #[test]
    fn only_eligible_neutrals_on_team_four_can_pair() {
        for (team, class) in [
            (3, "neutral_plant"),
            (4, "neutral_midboss"),
            (4, "neutral_sinners_sacrifice"),
            (4, "summon_turret"),
        ] {
            let hits = [hit(100, true), hit(110, false)].map(|h| Hit {
                team,
                class: class.into(),
                ..h
            });
            assert!(pair_hits(Encounters::Neutrals, 7, &hits).is_empty());
        }
        let other = Hit {
            class: "neutral_lantern".into(),
            ..hit(110, false)
        };
        assert!(pair_hits(Encounters::Neutrals, 7, &[hit(100, true), other]).is_empty());
    }
}
