//! Use one ordered inventory for every measurement and suppress unselected actors before output.
use super::{
    ffi::*,
    files::Component,
    player::Player,
    view::{Entity, Held, require_view},
};
use crate::client_receipt::Actor;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, Serialize, Clone, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub classes: Vec<String>,
    pub units: BTreeMap<u32, Vec<u8>>,
}
impl Selection {
    pub fn check(&self) -> Result<()> {
        ensure!(
            !self.classes.is_empty()
                && self.classes.iter().all(|n| !n.is_empty()
                    && n.len() <= 96
                    && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
                && self.classes.iter().collect::<BTreeSet<_>>().len() == self.classes.len(),
            "Invalid render keys"
        );
        ensure!(
            self.units
                .values()
                .all(|v| !v.is_empty() && v.iter().all(|t| *t <= 4)),
            "Invalid unit selection"
        );
        Ok(())
    }
    pub fn includes(&self, actor: &Actor) -> bool {
        if let Some(hero) = actor.hero {
            return self.classes.contains(&format!("hero_{hero}"));
        }
        if actor.kind == "CNecro_HauntingSkullEntity" {
            return self.classes.iter().any(|k| k == "deadhead");
        }
        actor
            .token
            .and_then(|k| self.units.get(&k))
            .is_some_and(|teams| teams.contains(&actor.team))
    }
}
const SUMMONS: [(&str, &[u8]); 2] = [
    ("CNPC_FamiliarHelper@@", b"npc_familiar_helper"),
    ("CNPC_NurseLeech@@", b"npc_nurse_leech"),
];
fn kind(name: &str, label: &[u8], slot: u16, serial: u32) -> Result<Option<String>> {
    let player = name == "C_CitadelPlayerPawn@@";
    ensure!(player == (label == b"player"), "Changed player class");
    if player {
        return Ok(Some("CCitadelPlayerPawn".into()));
    }
    let skull = matches!(
        name,
        "CNecro_HauntingSkullEntity@@" | "C_Necro_HauntingSkullEntity@@"
    );
    ensure!(
        skull == (label == b"npc_necro_hauntingskull"),
        "Changed Deadhead class"
    );
    if skull {
        return Ok(Some("CNecro_HauntingSkullEntity".into()));
    }
    for (class, expected) in SUMMONS {
        ensure!(
            (name == class) == (label == expected),
            "Changed summon class"
        );
        if class == name {
            return Ok(Some(class.trim_end_matches("@@").into()));
        }
    }
    if let Some(npc) = name
        .strip_prefix("C_NPC_")
        .and_then(|n| n.strip_suffix("@@"))
    {
        let canonical = format!("CNPC_{npc}");
        ensure!(
            !SUMMONS
                .iter()
                .any(|(s, _)| s.trim_end_matches("@@") == canonical),
            "Changed summon class"
        );
        return Ok(Some(canonical));
    }
    if name.starts_with("CNPC_") || label.starts_with(b"npc_") {
        return Err(Held(format!("Unrecognized NPC class #{slot} serial {serial}")).into());
    }
    Ok(None)
}
pub(super) fn rear(a: &Actor, pose: &[f64; 6]) -> bool {
    if a.kind != "CNPC_TrooperNeutral" || a.team != 4 {
        return false;
    }
    let expected = match a.token {
        Some(2433738403) => "models/npc/neutral_drain_creature/neutral_drain_creature.vmdl",
        Some(1599666197) => "models/npc/neutral_drain_creature/neutral_drain_creature_large.vmdl",
        _ => return false,
    };
    if a.model.as_deref() != Some(expected) {
        return false;
    }
    let [x, y, z, pitch, yaw, _] = *pose;
    let [px, py, pz] = a.origin.map(f64::from);
    let (sy, cy) = yaw.to_radians().sin_cos();
    let (sp, cp) = pitch.to_radians().sin_cos();
    ((px - x) * cy + (py - y) * sy) * cp - (pz - z) * sp < -2048.
}
pub(super) fn cast(p: &Player, pose: Option<&[f64; 6]>, settled: bool) -> Result<Vec<Actor>> {
    let mut actors = Vec::new();
    for entity in p.members()?.indices() {
        let Entity { obj, serial, label } = p.entity(entity)?;
        let Some(kind) = kind(&p.rt.class_id(obj)?, &label, entity, serial)? else {
            continue;
        };
        let player = kind == "CCitadelPlayerPawn";
        let node = ptr(obj + 0x330);
        let rc = ptr(obj + 0x338);
        ensure!(
            node != 0 && ptr(node + 0x30) == obj && rc != 0 && ptr(rc + 8) == obj,
            "Unknown scene node"
        );
        let origin = read::<[f32; 3]>(node + 0xc8);
        ensure!(
            origin.iter().all(|n| n.is_finite()),
            "Invalid actor coordinates"
        );
        let drawable = flag(rc + 0x58) && (settled || flag(rc + 0xa8));
        let flags = int(obj + 0x528);
        let suppressed = flags & 0x20 != 0;
        let team = byte(obj + 0x3ef);
        let token = (!player).then(|| read::<u32>(obj + 0x388));
        let hero = player.then(|| read::<u32>(obj + 0x1640));
        let mut a = Actor {
            entity,
            serial,
            kind,
            team,
            hero,
            token,
            origin,
            drawable,
            model: None,
        };
        if settled && (drawable || !suppressed) {
            require_view(
                drawable
                    || (pose.is_some()
                        && a.kind == "CNPC_TrooperNeutral"
                        && team == 4
                        && flags == 0),
                format!("Unproven non-rendering actor {entity}"),
            )?;
            let resource = ptr(node + 0x1e0);
            let path = ptr(node + 0x1e8);
            require_view(
                !suppressed
                    && resource != 0
                    && ptr(resource) != 0
                    && path != 0
                    && flag(rc + 0xa8)
                    && !flag(node + 0x103),
                format!("Unsettled drawable actor {entity}"),
            )?;
            let model = cstring(path)?;
            ensure!(
                (6..=249).contains(&model.len())
                    && model.ends_with(".vmdl")
                    && !model.contains("..")
                    && model.bytes().all(
                        |b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-')
                    ),
                "Unrecognized actor model"
            );
            a.model = Some(model);
            require_view(
                drawable || pose.is_some_and(|c| rear(&a, c)),
                format!("Unverified off-camera actor {entity}"),
            )?;
        }
        actors.push(a);
    }
    ensure!(
        (1..=1024).contains(&actors.len())
            && actors.iter().filter(|a| a.hero.is_some()).count() == 12,
        "Incomplete actor list"
    );
    Ok(actors)
}
pub(super) fn layout(p: &Player) -> Result<Component> {
    let client = p.rt.host.module("client")?;
    p.rt.host
        .files
        .measurement
        .as_ref()
        .context("No reviewed visibility layout")?
        .bind(client.base, client.len)
}
pub(super) fn show(
    p: &Player,
    members: &[Actor],
    binding: &Component,
    visible: bool,
) -> Result<()> {
    for a in members {
        show_member(p, a.entity, a.serial, binding, visible)?;
    }
    Ok(())
}
pub(super) fn show_member(
    p: &Player,
    id: u16,
    serial: u32,
    binding: &Component,
    visible: bool,
) -> Result<()> {
    let entity = p.entity(id)?;
    let rc = ptr(entity.obj + 0x338);
    ensure!(
        entity.serial == serial
            && rc != 0
            && ptr(rc) == binding.render_type
            && ptr(rc + 8) == entity.obj
            && flag(rc + 0x58) != visible
            && flag(rc + 0xa8),
        "Render component changed for actor {}",
        id
    );
    let children = int(rc + 0x38);
    ensure!(
        (0..=48).contains(&children) && (children == 0 || ptr(rc + 0x40) != 0),
        "Invalid render attachment list"
    );
    call!(binding.enable_rendering,(),P=>rc,B=>visible);
    ensure!(flag(rc + 0x58) == visible, "Rendering state did not change");

    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recognized_actors_have_matching_labels() -> Result<()> {
        assert_eq!(
            kind("C_CitadelPlayerPawn@@", b"player", 1, 8)?.as_deref(),
            Some("CCitadelPlayerPawn")
        );
        assert_eq!(
            kind(
                "CNecro_HauntingSkullEntity@@",
                b"npc_necro_hauntingskull",
                2,
                4
            )?
            .as_deref(),
            Some("CNecro_HauntingSkullEntity")
        );
        assert_eq!(
            kind("C_NPC_TrooperNeutral@@", b"npc_trooper", 3, 6)?.as_deref(),
            Some("CNPC_TrooperNeutral")
        );
        for (c, l) in [
            ("C_NPC_Unexpected@@", "player"),
            ("C_NPC_Unknown@@", "npc_necro_hauntingskull"),
            ("C_Other@@", "npc_unknown"),
            ("C_NPC_NurseLeech@@", "npc_nurse_leech"),
        ] {
            assert!(kind(c, l.as_bytes(), 3, 22).is_err());
        }
        Ok(())
    }
}
