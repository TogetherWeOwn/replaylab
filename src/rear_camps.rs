use super::{Recording, flag, integer, origin, time, uint};
use crate::{client_receipt::Actor, install::sha};
use anyhow::{Context as _, Result, ensure};
use source2_demo::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;

const LEAD: u32 = 8;

struct Camp {
    actor: Actor,
    model: u64,
    scale: f32,
}

fn behind([x, y, z, pitch, yaw]: [f64; 5], p: [f32; 3]) -> bool {
    let [px, py, pz] = p.map(f64::from);
    let (sy, cy) = yaw.to_radians().sin_cos();
    let (sp, cp) = pitch.to_radians().sin_cos();
    ((px - x) * cy + (py - y) * sy) * cp - (pz - z) * sp < -2048.
}

fn resting(x: &Entity) -> bool {
    let health = integer(x, "m_iHealth");
    health.is_some_and(|v| v > 0)
        && health == integer(x, "m_iMaxHealth")
        && matches!(x.get_property("m_lifeState"), Ok(FieldValue::Unsigned8(0)))
        && uint(x, "m_NPCState") == Some(2)
        && uint(x, "m_fEffects") == Some(0)
        && uint(x, "m_pModifierProp.m_bvEnabledStateMask.0001") == Some(18)
        && uint(x, "m_pModifierProp.m_bvEnabledStateMask.0005") == Some(4)
        && matches!(
            x.get_property("CBodyComponent.m_skeletonInstance.m_modelState.m_MeshGroupMask"),
            Ok(FieldValue::Unsigned64(2))
        )
}

#[derive(Default)]
pub(crate) struct Positions(BTreeMap<u32, Vec<[f32; 3]>>);

impl Positions {
    pub(super) fn new(ticks: impl Iterator<Item = u32>) -> Self {
        Self(ticks.map(|t| (t, Vec::new())).collect())
    }

    pub(crate) fn risk(&self, tick: u32, [x, y, z, pitch, yaw, _]: [f64; 6]) -> bool {
        self.0
            .get(&tick)
            .is_some_and(|camps| camps.iter().any(|&p| !behind([x, y, z, pitch, yaw], p)))
    }
}

impl Observer for Positions {
    fn interests(&self) -> Interests {
        Interests::ENTITY_STATE | Interests::TICK_END
    }
    fn on_tick_end(&mut self, c: &Context) -> ObserverResult {
        let Some(camps) = self.0.get_mut(&c.tick()) else {
            return Ok(());
        };
        for x in c.entities().iter() {
            if !x.left_stream()
                && x.class().name() == "CNPC_TrooperNeutral"
                && matches!(uint(x, "m_nSubclassID"), Some(2433738403 | 1599666197))
                && resting(x)
                && let Some(p) = origin(x)
            {
                camps.push(p);
            }
        }
        Ok(())
    }
}

fn same_actor(a: &Actor, x: &Entity) -> bool {
    !x.left_stream()
        && x.index() == u32::from(a.entity)
        && x.serial() == a.serial
        && x.class().name() == a.kind
        && matches!(x.get_property("m_iTeamNum"), Ok(FieldValue::Unsigned8(team)) if *team == a.team)
        && if let Some(hero) = a.hero {
            uint(x, "m_CCitadelHeroComponent.m_spawnedHero.m_nHeroID") == Some(hero)
        } else if a.kind == "CNecro_HauntingSkullEntity" {
            a.token == Some(0) && uint(x, "m_nSubclassID").is_none_or(|v| v == 0)
        } else {
            uint(x, "m_nSubclassID") == a.token
        }
}

fn check_cast(c: &Context, actors: &[Actor]) -> Result<BTreeSet<u16>> {
    let mut living = BTreeSet::new();
    let mut recorded = c.entities().iter().filter(|x| {
        let name = x.class().name();
        !x.left_stream()
            && (matches!(name, "CCitadelPlayerPawn" | "CNecro_HauntingSkullEntity")
                || name.starts_with("CNPC_"))
    });
    for a in actors {
        let x = recorded.next().context("Missing recorded actor")?;
        ensure!(
            same_actor(a, x),
            "Actor {} differs from recording at tick {}",
            a.entity,
            c.tick()
        );
        if matches!(
            a.kind.as_str(),
            "CNPC_TrooperBoss" | "CNPC_BarrackBoss" | "CNPC_Boss_Tier2" | "CNPC_Boss_Tier3"
        ) && integer(x, "m_iHealth").is_some_and(|hp| hp > 0)
            && matches!(x.get_property("m_lifeState"), Ok(FieldValue::Unsigned8(0)))
            && (a.kind != "CNPC_Boss_Tier3" || uint(x, "m_ePhase") == Some(0))
        {
            living.insert(a.entity);
        }
    }
    ensure!(
        recorded.next().is_none(),
        "Missing recorded actor at tick {}",
        c.tick()
    );
    Ok(living)
}

impl Camp {
    fn new(a: &Actor, [x, y, z, pitch, yaw, _, _]: [f64; 7]) -> Result<Self> {
        ensure!(
            !a.drawable
                && a.hero.is_none()
                && a.kind == "CNPC_TrooperNeutral"
                && a.team == 4
                && behind([x, y, z, pitch, yaw], a.origin),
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
        if !same_actor(a, x) || origin(x) != Some(a.origin) {
            return false;
        }
        resting(x)
            && matches!(x.get_property("m_MoveType"), Ok(FieldValue::Unsigned8(0)))
            && flag(x, "m_bAnimGraphUpdateEnabled") == Some(false)
            && time(x, "CBodyComponent.m_skeletonInstance.m_flScale") == Some(self.scale)
            && uint(x, "CBodyComponent.m_skeletonInstance.m_hParent") == Some(16777215)
            && matches!(x.get_property("CBodyComponent.m_skeletonInstance.m_modelState.m_hModel"),
                Ok(FieldValue::Unsigned64(model)) if *model==self.model)
    }
}

struct History {
    actors: Vec<Actor>,
    camps: Vec<Camp>,
    living: BTreeSet<u16>,
    lead: u32,
    tick: u32,
    net: u32,
    checked: u32,
}

impl Observer for History {
    fn interests(&self) -> Interests {
        Interests::ENTITY_STATE | Interests::TICK_END
    }
    fn on_tick_end(&mut self, c: &Context) -> ObserverResult {
        let Some(delta) = self.tick.checked_sub(c.tick()).filter(|&n| n <= self.lead) else {
            return Ok(());
        };
        ensure!(
            delta + self.checked == self.lead && c.net_tick().checked_add(delta) == Some(self.net),
            "Recording clock differs at tick {}",
            c.tick()
        );
        if delta == 0 {
            self.living = check_cast(c, &self.actors)?;
        }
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

pub(crate) enum Demo<'a> {
    Public(Recording),
    Practice { path: PathBuf, digest: &'a str },
}

pub(crate) fn verify(
    demo: Demo<'_>,
    actors: &[Actor],
    camera: [f64; 7],
    tick: u32,
    net: u32,
) -> Result<BTreeSet<u16>> {
    let camps = actors
        .iter()
        .filter(|a| !a.drawable && a.model.is_some())
        .map(|a| Camp::new(a, camera))
        .collect::<Result<Vec<_>>>()?;
    let lead = if camps.is_empty() { 0 } else { LEAD };
    let (path, expected_build) = match &demo {
        Demo::Public(rec) => (&rec.path, rec.client()),
        Demo::Practice { path, .. } => (path, 0),
    };
    let mut parser = Parser::from_reader(BufReader::new(File::open(path)?))?;
    let history = parser.add_observer(History {
        actors: actors.to_vec(),
        camps,
        lead,
        tick,
        net,
        checked: 0,
        living: BTreeSet::new(),
    });
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        parser.run_to_tick(tick.saturating_add(1))
    }))
    .map_err(|_| anyhow::anyhow!("Unrecognized actor replay encoding"))??;
    ensure!(
        parser.context().game_build() == expected_build && history.borrow().checked == lead + 1,
        "Incomplete recorded actor history"
    );
    match demo {
        Demo::Public(rec) => rec.check()?,
        Demo::Practice { path, digest } => ensure!(
            sha(&path)? == digest,
            "Practice recording changed during replay study"
        ),
    }
    Ok(std::mem::take(&mut history.borrow_mut().living))
}

#[test]
fn an_unshielded_camp_affects_only_its_recorded_tick_and_camera() {
    let mut positions = Positions::new([41, 42].into_iter());
    positions
        .0
        .get_mut(&42)
        .unwrap()
        .extend([[-2049., 0., 0.], [-2048., 0., 0.]]);
    assert!(!positions.risk(41, [0.; 6]));
    assert!(positions.risk(42, [0.; 6]));
    assert!(!positions.risk(42, [1., 0., 0., 0., 0., 0.]));
    assert!(positions.risk(42, [1., 0., 0., 0., 180., 0.]));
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
