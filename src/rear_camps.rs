use super::{Recording, flag, integer, origin, time, uint};
use crate::client_receipt::Actor;
use anyhow::{Context as _, Result, ensure};
use source2_demo::prelude::*;
use std::fs::File;
use std::io::BufReader;

const LEAD: u32 = 8;

struct Camp {
    actor: Actor,
    model: u64,
    scale: f32,
}

fn behind(camera: [f64; 7], p: [f32; 3]) -> bool {
    let [x, y, z, pitch, yaw, _, _] = camera;
    let [px, py, pz] = p.map(f64::from);
    let (sy, cy) = yaw.to_radians().sin_cos();
    let (sp, cp) = pitch.to_radians().sin_cos();
    ((px - x) * cy + (py - y) * sy) * cp - (pz - z) * sp < -2048.
}

impl Camp {
    fn new(a: &Actor, camera: [f64; 7]) -> Result<Self> {
        ensure!(
            !a.drawable
                && a.hero.is_none()
                && a.kind == "CNPC_TrooperNeutral"
                && a.team == 4
                && behind(camera, a.origin),
            "Actor {} is not a disabled neutral behind the camera",
            a.entity
        );
        let (model, scale) = match (a.token, a.model.as_deref()) {
            (
                Some(2433738403),
                Some("models/npc/neutral_drain_creature/neutral_drain_creature.vmdl"),
            ) => (0x4d2fac42bc11f3af, 0.375),
            (
                Some(1599666197),
                Some("models/npc/neutral_drain_creature/neutral_drain_creature_large.vmdl"),
            ) => (0xb4a3f79e81526fb5, 0.6),
            _ => anyhow::bail!("Unknown disabled neutral {}", a.entity),
        };
        Ok(Self {
            actor: a.clone(),
            model,
            scale,
        })
    }

    fn matches(&self, x: &Entity) -> bool {
        let a = &self.actor;
        if x.left_stream()
            || x.index() != u32::from(a.entity)
            || x.serial() != a.serial
            || x.class().name() != a.kind
            || uint(x, "m_nSubclassID") != a.token
            || !matches!(x.get_property("m_iTeamNum"), Ok(FieldValue::Unsigned8(4)))
            || origin(x) != Some(a.origin)
        {
            return false;
        }
        let health = integer(x, "m_iHealth");
        health.is_some_and(|v| v > 0)
            && health == integer(x, "m_iMaxHealth")
            && matches!(x.get_property("m_lifeState"), Ok(FieldValue::Unsigned8(0)))
            && matches!(x.get_property("m_MoveType"), Ok(FieldValue::Unsigned8(0)))
            && uint(x, "m_NPCState") == Some(2)
            && uint(x, "m_fEffects") == Some(0)
            && uint(x, "m_pModifierProp.m_bvEnabledStateMask.0001") == Some(18)
            && uint(x, "m_pModifierProp.m_bvEnabledStateMask.0005") == Some(4)
            && flag(x, "m_bAnimGraphUpdateEnabled") == Some(false)
            && time(x, "CBodyComponent.m_skeletonInstance.m_flScale") == Some(self.scale)
            && uint(x, "CBodyComponent.m_skeletonInstance.m_hParent") == Some(16777215)
            && matches!(x.get_property("CBodyComponent.m_skeletonInstance.m_modelState.m_hModel"),
                Ok(FieldValue::Unsigned64(model)) if *model==self.model)
            && matches!(
                x.get_property("CBodyComponent.m_skeletonInstance.m_modelState.m_MeshGroupMask"),
                Ok(FieldValue::Unsigned64(2))
            )
    }
}

struct History {
    camps: Vec<Camp>,
    tick: u32,
    net: u32,
    checked: u32,
}

impl Observer for History {
    fn interests(&self) -> Interests {
        Interests::ENTITY_STATE | Interests::TICK_END
    }
    fn on_tick_end(&mut self, c: &Context) -> ObserverResult {
        let Some(delta) = self.tick.checked_sub(c.tick()).filter(|&n| n <= LEAD) else {
            return Ok(());
        };
        ensure!(
            delta + self.checked == LEAD && c.net_tick().checked_add(delta) == Some(self.net),
            "Off-camera evidence lacks a continuous recording clock at tick {}",
            c.tick()
        );
        for camp in &self.camps {
            let id = camp.actor.entity;
            let unit = c
                .entities()
                .get_by_index(usize::from(id))
                .ok()
                .context("Missing recorded neutral")?;
            ensure!(
                camp.matches(unit),
                "Off-camera neutral {id} differs from recording at tick {}",
                c.tick()
            );
        }
        self.checked += 1;
        Ok(())
    }
}

pub(crate) fn verify(
    rec: &Recording,
    actors: &[Actor],
    camera: [f64; 7],
    tick: u32,
    net: u32,
) -> Result<()> {
    let camps = actors
        .iter()
        .filter(|a| !a.drawable && a.model.is_some())
        .map(|a| Camp::new(a, camera))
        .collect::<Result<Vec<_>>>()?;
    if camps.is_empty() {
        return Ok(());
    }
    let mut parser = Parser::from_reader(BufReader::new(File::open(&rec.path)?))?;
    let history = parser.add_observer(History {
        camps,
        tick,
        net,
        checked: 0,
    });
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        parser.run_to_tick(tick.saturating_add(1))
    }))
    .map_err(|_| anyhow::anyhow!("Unrecognized off-camera replay encoding"))??;
    ensure!(
        parser.context().game_build() == rec.client() && history.borrow().checked == LEAD + 1,
        "Incomplete off-camera neutral history"
    );
    rec.check()
}

#[test]
fn a_distant_camp_is_eligible_only_behind_the_actual_camera() -> Result<()> {
    let camera = [100., 0., 0., 0., 0., 0., 106.];
    let actor = Actor {
        entity: 3219,
        serial: 502,
        kind: "CNPC_TrooperNeutral".into(),
        hero: None,
        team: 4,
        token: Some(2433738403),
        model: Some("models/npc/neutral_drain_creature/neutral_drain_creature.vmdl".into()),
        origin: [-2000., 0., 0.],
        drawable: false,
    };
    Camp::new(&actor, camera)?;
    let mut reverse = camera;
    reverse[4] = 180.;
    assert!(Camp::new(&actor, reverse).is_err());
    let mut pitched = camera;
    pitched[3] = 45.;
    assert!(Camp::new(&actor, pitched).is_err());
    for candidate in [
        Actor {
            origin: [-1948., 0., 0.],
            ..actor.clone()
        },
        Actor {
            team: 3,
            ..actor.clone()
        },
        Actor {
            token: Some(1599666197),
            ..actor.clone()
        },
        Actor {
            drawable: true,
            ..actor.clone()
        },
        Actor {
            hero: Some(10),
            ..actor.clone()
        },
        Actor {
            model: None,
            ..actor.clone()
        },
    ] {
        assert!(Camp::new(&candidate, camera).is_err());
    }
    Ok(())
}
