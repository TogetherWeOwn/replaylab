use super::{flag, integer, origin, play::Rules, time, uint};
use anyhow::{Context as _, Result, bail, ensure};
use source2_demo::prelude::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::BufReader,
    path::Path,
};

const CONTROLLER: &str = "CBodyComponent.m_animationController";
const MODEL: &str = "CBodyComponent.m_skeletonInstance.m_modelState";
const DYNAMIC: &str = "CBodyComponent.m_animationController.m_SerializePoseRecipeAG2Dynamic.";

#[derive(Clone, serde::Serialize)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct Snapshot {
    pub entity: u32,
    pub serial: u32,
    pub tick: u32,
    pub net: u32,
    #[serde(skip)]
    pub model: u64,
    #[serde(skip)]
    pub graph: u64,
    pub algorithm: u8,
    pub version: i32,
    pub slot: u32,
    pub topology: Vec<u8>,
    pub dynamic: Vec<u8>,
    pub kind: String,
    pub origin: Option<[f32; 3]>,
    pub eye_angles: Option<[f32; 3]>,
    pub root_angles: Option<[f32; 3]>,
    pub scale: Option<f32>,
    pub parent_handle: Option<u32>,
    pub material_group: Option<u32>,
    pub interpolation_frame: Option<u8>,
    pub graph_update_enabled: Option<bool>,
    pub graph_iteration: Option<i32>,
    pub context_iteration: Option<i32>,
    pub external_resources: bool,
    pub primary_graph_id: Option<String>,
    pub mesh_group_mask: Option<String>,
    pub root_bone_offset: Option<[f32; 3]>,
}

impl Snapshot {
    pub(crate) fn network_stamp(&self) -> Option<u32> {
        Some(u32::from_le_bytes(*self.dynamic.first_chunk()?))
    }
}

fn dynamic_bytes<'a>(
    fields: impl IntoIterator<Item = (String, Option<&'a FieldValue>)>,
) -> Result<Vec<u8>> {
    let mut bytes = BTreeMap::new();
    for (name, value) in fields {
        let Some(index) = name.strip_prefix(DYNAMIC) else {
            continue;
        };
        ensure!(
            index.len() == 4 && index.bytes().all(|b| b.is_ascii_digit()),
            "Invalid AG2 byte index {index}"
        );
        let Some(FieldValue::Unsigned8(byte)) = value else {
            bail!("Missing or invalid AG2 byte {index}")
        };
        ensure!(
            bytes.insert(index.parse::<usize>()?, *byte).is_none(),
            "Repeated AG2 byte {index}"
        );
    }
    ensure!(
        !bytes.is_empty() && bytes.keys().copied().eq(0..bytes.len()),
        "Missing AG2 dynamic bytes"
    );
    Ok(bytes.into_values().collect())
}

fn check_format(algorithm: u8, version: i32) -> Result<()> {
    ensure!(
        (algorithm, version) == (2, 3),
        "Unsupported animation algorithm {algorithm} and AG2 version {version}"
    );
    Ok(())
}

fn snapshot(x: &Entity, tick: u32, net: u32) -> Result<Snapshot> {
    let anim = |name: &str| x.get_property(&format!("{CONTROLLER}.{name}")).ok();
    let Some(&FieldValue::Unsigned8(algorithm)) = anim("m_nAnimationAlgorithm") else {
        bail!("Missing animation algorithm")
    };
    let Some(&FieldValue::Signed32(version)) = anim("m_nSerializePoseRecipeVersionAG2") else {
        bail!("Missing AG2 version")
    };
    check_format(algorithm, version)?;
    let Some(&FieldValue::Unsigned32(slot)) = anim("m_nSerializePoseRecipeAG2ActiveSlot") else {
        bail!("Missing AG2 active slot")
    };
    let Some(FieldValue::BinaryBlock(topology)) = anim(&format!(
        "m_SerializePoseRecipeAG2Slots.{slot:04}.m_topology"
    )) else {
        bail!("Missing AG2 topology for slot {slot}")
    };
    ensure!(!topology.is_empty(), "Empty AG2 topology for slot {slot}");
    let id = |key: &str| match x.get_property(key) {
        Ok(FieldValue::Unsigned64(v)) => Some(*v),
        _ => None,
    };
    let model = id(&format!("{MODEL}.m_hModel")).context("Missing model")?;
    let graph = id(&format!("{CONTROLLER}.m_hGraphDefinitionAG2"))
        .context("Missing AG2 graph definition")?;
    ensure!(
        !matches!(model, 0 | u64::MAX) && !matches!(graph, 0 | u64::MAX),
        "Invalid model or AG2 graph definition"
    );
    let angles = |key: &str| match x.get_property(key) {
        Ok(FieldValue::Vector3D(v)) if v.iter().all(|a| a.is_finite()) => Some(*v),
        _ => None,
    };
    let offset = |axis| time(x, &format!("{MODEL}.m_flRootBoneOffset_{axis}"));
    Ok(Snapshot {
        entity: x.index(),
        serial: x.serial(),
        tick,
        net,
        model,
        graph,
        algorithm,
        version,
        slot,
        topology: topology.clone(),
        dynamic: dynamic_bytes(x.fields().into_iter().map(|f| (f.name, f.value)))?,
        kind: x.class().name().into(),
        origin: origin(x),
        eye_angles: angles("m_angEyeAngles"),
        root_angles: angles("CBodyComponent.m_skeletonInstance.m_angRotation"),
        scale: time(x, "CBodyComponent.m_skeletonInstance.m_flScale"),
        parent_handle: uint(x, "CBodyComponent.m_skeletonInstance.m_hParent"),
        material_group: uint(x, "m_materialGroup"),
        interpolation_frame: match x.get_property("m_ubInterpolationFrame") {
            Ok(FieldValue::Unsigned8(v)) => Some(*v),
            _ => None,
        },
        graph_update_enabled: flag(x, "m_bAnimGraphUpdateEnabled"),
        graph_iteration: integer(x, &format!("{CONTROLLER}.m_nServerGraphInstanceIteration")),
        context_iteration: integer(
            x,
            &format!("{CONTROLLER}.m_nServerSerializationContextIteration"),
        ),
        external_resources: x.fields().iter().any(|f| {
            f.name
                .strip_prefix(CONTROLLER)
                .is_some_and(|s| s.to_ascii_lowercase().contains("external"))
                && f.value.is_some()
        }),
        primary_graph_id: id(&format!("{CONTROLLER}.m_primaryGraphId"))
            .map(|h| format!("{h:016x}")),
        mesh_group_mask: id(&format!("{MODEL}.m_MeshGroupMask")).map(|m| format!("{m:016x}")),
        root_bone_offset: match [offset('x'), offset('y'), offset('z')] {
            [Some(x), Some(y), Some(z)] => Some([x, y, z]),
            _ => None,
        },
    })
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub entity: u32,
    pub serial: u32,
    pub ticks: Vec<u32>,
}

#[derive(Default)]
struct Motion {
    at: BTreeMap<u32, BTreeSet<(u32, u32)>>,
    snapshots: Vec<Snapshot>,
}
impl Motion {
    fn select(actors: &[Selection]) -> Result<Self> {
        ensure!(!actors.is_empty(), "No actors requested");
        let mut motion = Self::default();
        for actor in actors {
            ensure!(!actor.ticks.is_empty(), "No pose ticks requested");
            for &tick in &actor.ticks {
                ensure!(
                    motion
                        .at
                        .entry(tick)
                        .or_default()
                        .insert((actor.entity, actor.serial)),
                    "Select distinct ticks for each actor"
                );
            }
        }
        Ok(motion)
    }
}

impl Observer for Motion {
    fn interests(&self) -> Interests {
        Interests::ENTITY_STATE | Interests::TICK_END
    }
    fn on_tick_end(&mut self, c: &Context) -> ObserverResult {
        let tick = c.tick();
        let Some(actors) = self.at.get_mut(&tick) else {
            return Ok(());
        };
        ensure!(!actors.is_empty(), "Repeated demo tick {tick}");
        for (entity, serial) in std::mem::take(actors) {
            let x = c
                .entities()
                .get_by_index(entity as usize)
                .ok()
                .filter(|x| {
                    x.index() == entity
                        && x.serial() == serial
                        && !x.left_stream()
                        && integer(x, "m_iHealth").is_some_and(|hp| hp > 0)
                })
                .with_context(|| {
                    format!("Missing or inactive actor {entity}:{serial} at tick {tick}")
                })?;
            self.snapshots.push(
                snapshot(x, tick, c.net_tick()).with_context(|| {
                    format!("Invalid pose for {entity}:{serial} at tick {tick}")
                })?,
            );
        }
        Ok(())
    }
}

pub(crate) fn sample(
    demo: &Path,
    mid: u32,
    client: u32,
    actors: &[Selection],
) -> Result<Vec<Snapshot>> {
    let plan = Motion::select(actors)?;
    let mut p = Parser::from_reader(BufReader::new(File::open(demo)?))?;
    let rules = p.register_observer::<Rules>();
    let motion = p.register_observer::<Motion>();
    *motion.borrow_mut() = plan;
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.run_to_end()))
        .map_err(|_| anyhow::anyhow!("Unrecognized replay encoding. Hold recording"))??;
    ensure!(
        p.context().game_build() == client,
        "Unexpected client in recording"
    );
    let play = rules.borrow().finish(mid)?;
    let motion = std::mem::take(&mut *motion.borrow_mut());
    for (tick, missing) in motion.at {
        play.check(tick)?;
        ensure!(missing.is_empty(), "Missing demo tick {tick}");
    }
    Ok(motion.snapshots)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_recipe_formats_cannot_reach_the_decoder() {
        assert!(check_format(2, 3).is_ok());
        assert!(check_format(3, 3).is_err());
        assert!(check_format(2, 4).is_err());
    }

    #[test]
    fn batch_keeps_identity_and_rejects_repeated_requests() -> Result<()> {
        let a = |entity, serial, ticks| Selection {
            entity,
            serial,
            ticks,
        };
        let plan = Motion::select(&[a(3, 5, vec![4, 1]), a(2, 7, vec![1]), a(3, 7, vec![8])])?;
        assert_eq!(plan.at[&1], BTreeSet::from([(2, 7), (3, 5)]));
        assert_eq!(plan.at[&8], BTreeSet::from([(3, 7)]));
        assert!(Motion::select(&[]).is_err());
        assert!(Motion::select(&[a(1, 2, vec![])]).is_err());
        assert!(Motion::select(&[a(3, 5, vec![1]), a(3, 5, vec![1])]).is_err());
        Ok(())
    }

    #[test]
    fn reads_dynamic_bytes_by_index_and_keeps_zeroes() {
        let fields = [
            (format!("{DYNAMIC}0002"), FieldValue::Unsigned8(255)),
            ("m_iHealth".into(), FieldValue::Signed32(80)),
            (format!("{DYNAMIC}0000"), FieldValue::Unsigned8(13)),
            (format!("{DYNAMIC}0001"), FieldValue::Unsigned8(0)),
        ];
        let borrowed = fields.iter().map(|(key, value)| (key.clone(), Some(value)));
        assert_eq!(dynamic_bytes(borrowed).unwrap(), [13, 0, 255]);
    }

    #[test]
    fn holds_missing_repeated_or_malformed_dynamic_bytes() {
        let one = FieldValue::Unsigned8(1);
        let byte = Some(&one);
        let first = (format!("{DYNAMIC}0000"), byte);
        assert!(dynamic_bytes([]).is_err());
        assert!(dynamic_bytes([(format!("{DYNAMIC}0001"), byte)]).is_err());
        for (index, value) in [
            ("0000", byte),
            ("0002", byte),
            ("1", byte),
            ("000x", byte),
            ("0001", None),
            ("0001", Some(&FieldValue::Unsigned32(1))),
        ] {
            assert!(dynamic_bytes([first.clone(), (format!("{DYNAMIC}{index}"), value)]).is_err());
        }
    }
}
