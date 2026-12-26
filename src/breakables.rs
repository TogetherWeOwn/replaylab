//! Record physical occluders on the same body clock as the measured actors.
use super::{integer, origin, time, uint};
use anyhow::{Result, ensure};
use serde::Serialize;
use source2_demo::prelude::*;
use std::collections::BTreeSet;

#[derive(Default)]
pub(crate) struct Selection {
    pub ticks: BTreeSet<u32>,
    pub include_vaults: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    #[default]
    Standard,
    Vault,
}

impl Kind {
    fn select(class: &str, include_vaults: bool) -> Option<Self> {
        match class {
            "CCitadel_BreakableProp" => Some(Self::Standard),
            "CNPC_Neutral_SinnersSacrifice" if include_vaults => Some(Self::Vault),
            _ => None,
        }
    }

    fn standard(&self) -> bool {
        *self == Self::Standard
    }
}

#[derive(Serialize)]
pub(crate) struct Instance {
    #[serde(skip_serializing_if = "Kind::standard")]
    pub kind: Kind,
    pub entity: u32,
    pub serial: u32,
    pub subclass: u32,
    #[serde(serialize_with = "hex")]
    pub model: u64,
    #[serde(serialize_with = "hex")]
    pub mesh_mask: u64,
    pub origin: [f32; 3],
    pub angles: [f32; 3],
    pub scale: f32,
}

fn hex<S: serde::Serializer>(n: &u64, writer: S) -> Result<S::Ok, S::Error> {
    writer.collect_str(&format_args!("{n:016x}"))
}

#[derive(Default, Serialize)]
pub(crate) struct Frame {
    pub engine: u32,
    pub active: Vec<Instance>,
    pub inactive: usize,
    pub held: Vec<[u32; 2]>,
    pub other_subclasses: usize,
}

fn instance(x: &Entity, kind: Kind) -> Option<Instance> {
    let id = |name: &str| match x.get_property(name) {
        Ok(FieldValue::Unsigned64(v)) => Some(*v),
        _ => None,
    };
    let Ok(FieldValue::Vector3D(angles)) =
        x.get_property("CBodyComponent.m_skeletonInstance.m_angRotation")
    else {
        return None;
    };
    let obj = Instance {
        kind,
        entity: x.index(),
        serial: x.serial(),
        subclass: uint(x, "m_nSubclassID")?,
        model: id("CBodyComponent.m_skeletonInstance.m_modelState.m_hModel")?,
        mesh_mask: id("CBodyComponent.m_skeletonInstance.m_modelState.m_MeshGroupMask")?,
        origin: origin(x)?,
        angles: *angles,
        scale: time(x, "CBodyComponent.m_skeletonInstance.m_flScale")?,
    };
    (uint(x, "CBodyComponent.m_skeletonInstance.m_hParent") == Some(0x00ff_ffff)
        && uint(x, "m_fEffects") == Some(0)
        && obj.scale > 0.
        && obj.origin.iter().chain(&obj.angles).all(|x| x.is_finite())
        && !matches!(obj.model, 0 | u64::MAX))
    .then_some(obj)
}

impl Frame {
    pub(crate) fn read(context: &Context, include_vaults: bool) -> Result<Self> {
        let mut frame = Frame {
            engine: context.net_tick(),
            ..Self::default()
        };
        for x in context.entities().iter().filter(|x| !x.left_stream()) {
            let class = x.class().name();
            let Some(kind) = Kind::select(class, include_vaults) else {
                frame.other_subclasses += usize::from(class.starts_with("CCitadel_BreakableProp_"));
                continue;
            };
            let life = match x.get_property("m_lifeState") {
                Ok(FieldValue::Unsigned8(n)) => Some(*n),
                _ => None,
            };
            match (integer(x, "m_iHealth"), life) {
                (Some(health), Some(0)) if health > 0 => {
                    if let Some(obj) = instance(x, kind) {
                        frame.active.push(obj)
                    } else {
                        frame.held.push([x.index(), x.serial()])
                    }
                }
                (Some(_), Some(_)) => frame.inactive += 1,
                _ => frame.held.push([x.index(), x.serial()]),
            }
        }
        frame.active.sort_by_key(|x| (x.entity, x.serial));
        frame.held.sort_unstable();
        ensure!(
            frame.active.windows(2).all(|w| w[0].entity != w[1].entity),
            "Duplicate active scene prop"
        );
        Ok(frame)
    }
}

#[test]
fn vaults_only_join_native_occluders() {
    let v = "CNPC_Neutral_SinnersSacrifice";
    assert_eq!(Kind::select(v, false), None);
    assert_eq!(Kind::select(v, true), Some(Kind::Vault));
    for include in [false, true] {
        assert_eq!(
            Kind::select("CCitadel_BreakableProp", include),
            Some(Kind::Standard)
        );
        for other in [
            "CNPC_TrooperNeutral",
            "CCitadel_BreakableProp_PunchableTroll",
            "CNPC_Neutral_SinnersSacrifice_Unknown",
        ] {
            assert_eq!(Kind::select(other, include), None);
        }
    }
}
