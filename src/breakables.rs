//! Record only the ordinary breakables present on the camera's body clock.
use super::{integer, origin, time, uint};
use anyhow::{Result, ensure};
use serde::Serialize;
use source2_demo::prelude::*;

#[derive(Serialize)]
pub(crate) struct Instance {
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

fn instance(x: &Entity) -> Option<Instance> {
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
    pub(crate) fn read(context: &Context) -> Result<Self> {
        let mut frame = Frame {
            engine: context.net_tick(),
            ..Self::default()
        };
        for x in context.entities().iter().filter(|x| !x.left_stream()) {
            let kind = x.class().name();
            if kind != "CCitadel_BreakableProp" {
                frame.other_subclasses += usize::from(kind.starts_with("CCitadel_BreakableProp_"));
                continue;
            }
            let life = match x.get_property("m_lifeState") {
                Ok(FieldValue::Unsigned8(n)) => Some(*n),
                _ => None,
            };
            match (integer(x, "m_iHealth"), life) {
                (Some(health), Some(0)) if health > 0 => {
                    if let Some(obj) = instance(x) {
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
            "Duplicate active breakable"
        );
        Ok(frame)
    }
}
