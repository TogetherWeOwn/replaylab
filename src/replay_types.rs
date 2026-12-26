//! Stable keys for the replay's class table. A declared type or state alone does not establish visibility.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

pub type Types = BTreeMap<String, BTreeMap<String, BTreeSet<i32>>>;

#[derive(Clone, Debug, Serialize)]
pub struct Choice {
    pub key: String,
    pub name: String,
    pub group: String,
    pub class: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<(String, i32)>,
}
pub fn type_key(class: &str) -> String {
    format!("net_{}", class.to_ascii_lowercase())
}

pub fn item_alias(class: &str, team: u8) -> Option<&'static str> {
    Some(match class {
        "CCitadel_Destroyable_Building" => match team {
            2 => "shrine_amber",
            3 => "shrine_sapphire",
            _ => return None,
        },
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
        _ => return None,
    })
}

pub fn state_key(class: &str, field: &str, value: i32) -> String {
    let sign = if value < 0 { "minus_" } else { "" };
    format!(
        "{}__{}_{}{}",
        type_key(class),
        field.to_ascii_lowercase(),
        sign,
        value.unsigned_abs()
    )
}

fn display_class(class: &str) -> String {
    match class {
        "CCitadelPlayerPawn" => "Player".into(),
        "CNecro_HauntingSkullEntity" => "Graves · Deadhead".into(),
        "CCitadel_Priest_SlideTrap" => "Priest · Slide trap".into(),
        "CCitadel_Destroyable_Building" => "Shrine".into(),
        "CItemXP" => "Soul orb".into(),
        _ => words(
            class
                .strip_prefix("CCitadel_")
                .or_else(|| class.strip_prefix("CCitadel"))
                .or_else(|| class.strip_prefix('C'))
                .unwrap_or(class),
        ),
    }
}

fn words(tag: &str) -> String {
    let mut name = String::new();
    let mut prev = None;
    let mut chars = tag.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            prev = None;
            continue;
        }
        let boundary = prev.is_none_or(|p: char| {
            c.is_ascii_uppercase()
                && (p.is_ascii_lowercase() || chars.peek().is_some_and(|n| n.is_ascii_lowercase()))
        });
        if boundary && !name.is_empty() {
            name.push(' ')
        }
        name.push(if prev.is_none() {
            c.to_ascii_uppercase()
        } else {
            c
        });
        prev = Some(c);
    }
    name
}

fn state_title(tag: &str, v: i32) -> String {
    match (tag, v) {
        ("m_lifeState", 0) => return "Alive".into(),
        ("m_lifeState", 1) => return "Dying".into(),
        ("m_lifeState", 2) => return "Dead".into(),
        _ => (),
    }
    let short = tag.strip_prefix("m_").unwrap_or(tag);
    let labeled = short.len() > 1
        && matches!(short.as_bytes()[0], b'b' | b'n' | b'i' | b'e')
        && short.as_bytes()[1].is_ascii_uppercase();
    let name = words(if labeled { &short[1..] } else { short });
    if labeled && short.starts_with('b') && (0..=1).contains(&v) {
        return format!("{name} {}", if v == 1 { "on" } else { "off" });
    }
    format!("{name} {v}")
}

fn choices(types: &Types) -> Vec<Choice> {
    let mut list = Vec::new();
    for (class, states) in types {
        let title = display_class(class);
        let group = if class.contains("Ability") {
            "Abilities"
        } else if class.contains("Projectile") {
            "Projectiles"
        } else if class.contains("Pickup") || class == "CItemXP" {
            "Drops"
        } else if class.starts_with("CNPC_") {
            "Replay NPCs"
        } else {
            "Replay types"
        };
        list.push(Choice {
            key: type_key(class),
            name: format!("{title} · any state ({class})"),
            group: group.into(),
            class: class.clone(),
            state: None,
        });
        for (field, values) in states {
            for &value in values {
                list.push(Choice {
                    key: state_key(class, field, value),
                    name: format!("{title} · {}", state_title(field, value)),
                    group: format!("States · {title}"),
                    class: class.clone(),
                    state: Some((field.clone(), value)),
                });
            }
        }
    }
    list.push(Choice {
        key: "soul_expired".into(),
        name: "Soul orb · after the shooting window".into(),
        group: "Events".into(),
        class: "CItemXP".into(),
        state: Some(("launch_window".into(), 2)),
    });
    list
}
pub fn catalog() -> &'static [Choice] {
    static INDEX: LazyLock<Vec<Choice>> = LazyLock::new(|| {
        let types: Types = serde_json::from_str(include_str!("../studio/replay-types-6965.json"))
            .expect("packaged replay catalogue");
        choices(&types)
    });
    &INDEX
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
    static TYPES: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
        let types: Types = serde_json::from_str(include_str!("../studio/replay-types-6965.json"))
            .expect("packaged scene types");
        catalog()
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
    fn native_type_keys_are_readable_bounded_and_unique() {
        let mut keys = BTreeSet::new();
        for row in catalog() {
            let name = &row.key;
            assert!(
                name.len() <= 96
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                "{name}"
            );
            assert!(keys.insert(name), "{name}");
            assert!(!row.name.is_empty() && !row.group.is_empty());
        }
        assert_eq!(catalog().iter().filter(|r| r.state.is_none()).count(), 950);
        for state in 0..=5 {
            assert!(keys.contains(&state_key(
                "CNecro_HauntingSkullEntity",
                "m_eSkullState",
                state
            )));
        }
        assert!(keys.contains(&type_key("CCitadel_Priest_SlideTrap")));
        assert!(keys.contains(&type_key("CItemXP")));
    }
    #[test]
    fn display_names_and_ids_are_independent() {
        assert_eq!(words("BaseNPCState"), "Base NPC State");
        assert_eq!(display_class("CItemXP"), "Soul orb");
        assert_eq!(state_title("m_bArmed", 0), "Armed off");
        assert_eq!(state_title("m_bArmed", 1), "Armed on");
        assert_eq!(state_title("m_eSkullState", 4), "Skull State 4");
        assert_ne!(
            state_key("CItem", "m_eState", -1),
            state_key("CItem", "m_eState", 1)
        );
        assert_ne!(type_key("CUnit"), type_key("CUnitTwo"));
    }
}
