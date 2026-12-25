use super::{flag, integer, origin, play::Rules, time, uint};
use anyhow::{Context as _, Result, bail, ensure};
use source2_demo::prelude::*;
#[path = "idle.rs"]
mod idle;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::BufReader,
    path::Path,
};

const CONTROLLER: &str = "CBodyComponent.m_animationController";
const MODEL: &str = "CBodyComponent.m_skeletonInstance.m_modelState";
const DYNAMIC: &str = "CBodyComponent.m_animationController.m_SerializePoseRecipeAG2Dynamic.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecipeSource {
    pub tick: u32,
    pub net: u32,
}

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeated_from: Option<RecipeSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_from: Option<idle::Source>,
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

    fn repeat_source(&self, prev: &Self) -> Option<RecipeSource> {
        let fresh = prev.net.checked_add(1) == Some(self.net)
            && prev.tick.checked_add(1) == Some(self.tick)
            && prev.repeated_from.is_none()
            && prev.network_stamp() == Some(prev.net)
            && prev.graph_update_enabled == Some(true)
            && self.graph_update_enabled == Some(true)
            && self.graph_iteration.is_some()
            && self.interpolation_frame.is_some()
            && self.context_iteration == Some(1)
            && !prev.external_resources
            && !self.external_resources;
        if !fresh || !matches!(self.kind.as_str(), "CNPC_Trooper" | "CNPC_TrooperNeutral") {
            return None;
        }
        self.same_recipe(prev).then_some(RecipeSource {
            tick: prev.tick,
            net: prev.net,
        })
    }

    fn same_recipe(&self, prev: &Self) -> bool {
        prev.entity == self.entity
            && prev.serial == self.serial
            && prev.kind == self.kind
            && prev.model == self.model
            && prev.graph == self.graph
            && self.primary_graph_id.as_deref() == Some(format!("{:016x}", self.graph).as_str())
            && self.primary_graph_id == prev.primary_graph_id
            && prev.interpolation_frame == self.interpolation_frame
            && prev.graph_iteration == self.graph_iteration
            && prev.context_iteration == self.context_iteration
            && self.mesh_group_mask.is_some()
            && self.mesh_group_mask == prev.mesh_group_mask
            && self.material_group == prev.material_group
            && self.scale == prev.scale
            && self.parent_handle == prev.parent_handle
            && self.root_bone_offset == prev.root_bone_offset
            && prev.slot == self.slot
            && prev.algorithm == self.algorithm
            && prev.version == self.version
            && prev.dynamic == self.dynamic
            && prev.topology == self.topology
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

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct Format {
    pub algorithm: Option<u8>,
    pub version: Option<i32>,
}

impl Format {
    pub fn read(x: &Entity) -> Self {
        let anim = |name: &str| x.get_property(&format!("{CONTROLLER}.{name}")).ok();
        Self {
            algorithm: match anim("m_nAnimationAlgorithm") {
                Some(&FieldValue::Unsigned8(n)) => Some(n),
                _ => None,
            },
            version: match anim("m_nSerializePoseRecipeVersionAG2") {
                Some(&FieldValue::Signed32(n)) => Some(n),
                _ => None,
            },
        }
    }

    pub fn supported(self) -> bool {
        matches!((self.algorithm, self.version), (Some(2), Some(3)))
    }
}

pub(crate) type Unsupported = BTreeMap<(u32, [u32; 2]), Format>;

fn snapshot(x: &Entity, tick: u32, net: u32) -> Result<Snapshot> {
    let anim = |name: &str| x.get_property(&format!("{CONTROLLER}.{name}")).ok();
    let format = Format::read(x);
    let algorithm = format.algorithm.context("Missing animation algorithm")?;
    let version = format.version.context("Missing AG2 version")?;
    ensure!(
        format.supported(),
        "Unsupported animation algorithm {algorithm} and AG2 version {version}"
    );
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
        repeated_from: None,
        idle_from: None,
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

pub(crate) struct Samples {
    pub snapshots: Vec<Snapshot>,
    pub props: BTreeMap<u32, super::breakables::Frame>,
}

#[derive(Default)]
struct Motion {
    prop_selection: super::breakables::Selection,
    props: BTreeMap<u32, super::breakables::Frame>,
    at: BTreeMap<u32, BTreeSet<(u32, u32)>>,
    snapshots: Vec<Snapshot>,
    verify_repeats: bool,
    previous: BTreeMap<(u32, u32), Snapshot>,
    idle: Option<idle::History>,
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
        let mut interests = Interests::ENTITY_STATE | Interests::TICK_END;
        if self.idle.is_some() {
            interests |= Interests::ENTITY_EVENTS;
        }
        interests
    }
    fn on_entity(&mut self, _: &Context, event: EntityEvents, x: &Entity) -> ObserverResult {
        if let Some(history) = &mut self.idle {
            history.observe(event, x);
        }
        Ok(())
    }
    fn on_tick_end(&mut self, c: &Context) -> ObserverResult {
        let tick = c.tick();
        if let Some(history) = &mut self.idle {
            history.advance(c);
        }
        if self.prop_selection.ticks.remove(&tick) {
            self.props.insert(
                tick,
                super::breakables::Frame::read(c, self.prop_selection.include_vaults)?,
            );
        }
        let active = |entity: u32, serial: u32| {
            c.entities().get_by_index(entity as usize).ok().filter(|x| {
                x.index() == entity
                    && x.serial() == serial
                    && !x.left_stream()
                    && integer(x, "m_iHealth").is_some_and(|hp| hp > 0)
            })
        };
        if let Some(actors) = self.at.get_mut(&tick) {
            ensure!(!actors.is_empty(), "Repeated demo tick {tick}");
            for (entity, serial) in std::mem::take(actors) {
                let x = active(entity, serial).with_context(|| {
                    format!("Missing or inactive actor {entity}:{serial} at tick {tick}")
                })?;
                let mut s = snapshot(x, tick, c.net_tick()).with_context(|| {
                    format!("Invalid pose for {entity}:{serial} at tick {tick}")
                })?;
                if let Some(old) = self.previous.get(&(entity, serial)) {
                    s.repeated_from = s.repeat_source(old);
                }
                if let Some(history) = &self.idle {
                    s.idle_from = history.source(&s);
                }
                self.snapshots.push(s);
            }
        }
        if self.verify_repeats {
            self.previous.clear();
            if let Some(actors) = tick.checked_add(1).and_then(|next| self.at.get(&next)) {
                for &(entity, serial) in actors {
                    // A missing preceding sample leaves the normal timestamp hold in place.
                    if let Some(s) =
                        active(entity, serial).and_then(|x| snapshot(x, tick, c.net_tick()).ok())
                    {
                        self.previous.insert((entity, serial), s);
                    }
                }
            }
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
    Ok(sample_with_history(demo, mid, client, actors, false, false, Default::default())?.snapshots)
}

pub(crate) fn sample_with_history(
    demo: &Path,
    mid: u32,
    client: u32,
    actors: &[Selection],
    verify_repeats: bool,
    verify_idle: bool,
    prop_selection: super::breakables::Selection,
) -> Result<Samples> {
    let mut plan = Motion::select(actors)?;
    plan.verify_repeats = verify_repeats;
    plan.idle = verify_idle.then(|| idle::History::new(actors, verify_repeats));
    plan.prop_selection = prop_selection;
    let mut p = Parser::from_reader(BufReader::new(File::open(demo)?))?;
    let rules = p.register_observer::<Rules>();
    let motion = p.add_observer(plan);
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.run_to_end()))
        .map_err(|_| anyhow::anyhow!("Unrecognized replay encoding. Hold recording"))??;
    ensure!(
        p.context().game_build() == client,
        "Unexpected client in recording"
    );
    let play = rules.borrow().finish(mid)?;
    let mut motion = std::mem::take(&mut *motion.borrow_mut());
    for (tick, missing) in motion.at {
        play.check(tick)?;
        ensure!(missing.is_empty(), "Missing demo tick {tick}");
    }
    if verify_repeats || verify_idle {
        for sample in &mut motion.snapshots {
            sample.idle_from = sample.idle_from.filter(|source| play.contains(source.tick));
            sample.repeated_from = sample
                .repeated_from
                .filter(|source| play.check(source.tick).is_ok());
        }
    }
    ensure!(
        motion.prop_selection.ticks.is_empty(),
        "Missing breakable sample tick"
    );
    Ok(Samples {
        snapshots: motion.snapshots,
        props: motion.props,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adjacent() -> (Snapshot, Snapshot) {
        let prior = Snapshot {
            entity: 91,
            serial: 82,
            model: 27,
            graph: 43,
            kind: "CNPC_TrooperNeutral".to_owned(),
            graph_iteration: Some(1),
            context_iteration: Some(1),
            interpolation_frame: Some(2),
            graph_update_enabled: Some(true),
            mesh_group_mask: Some("0000000000000001".to_owned()),
            primary_graph_id: Some("000000000000002b".to_owned()),
            tick: 8,
            net: 64,
            dynamic: vec![64, 0, 0, 0, 65],
            topology: vec![3, 4],
            algorithm: 2,
            version: 3,
            origin: Some([10., 1., 2.]),
            root_angles: Some([1., 2., 3.]),
            scale: Some(1.0),
            ..Default::default()
        };
        let current = Snapshot {
            tick: 9,
            net: 65,
            origin: Some([10., 1., 3.]),
            root_angles: Some([1., 8., 3.]),
            ..prior.clone()
        };
        (prior, current)
    }

    #[test]
    fn only_a_proven_recipe_can_repeat_while_the_actor_moves_and_turns() {
        let (mut prior, mut current) = adjacent();
        for kind in ["CNPC_TrooperNeutral", "CNPC_Trooper"] {
            prior.kind = kind.into();
            current.kind = kind.into();
            assert_eq!(
                current.repeat_source(&prior),
                Some(RecipeSource { tick: 8, net: 64 })
            );
            assert_ne!(current.origin, prior.origin);
            assert_ne!(current.root_angles, prior.root_angles);
        }
        prior.kind = "CCitadelPlayerPawn".into();
        current.kind = prior.kind.clone();
        assert_eq!(current.repeat_source(&prior), None);
    }

    #[test]
    fn changes_in_recorded_bytes_identity_clocks_or_context_keep_the_hold() {
        let (prior, current) = adjacent();
        for edit in [
            (|s: &mut Snapshot| s.tick = 7) as fn(&mut Snapshot),
            |s| s.net = 63,
            |s| s.entity += 1,
            |s| s.serial += 1,
            |s| s.model += 1,
            |s| s.graph += 1,
            |s| s.primary_graph_id = None,
            |s| s.mesh_group_mask = None,
            |s| s.scale = None,
            |s| s.root_bone_offset = Some([0.; 3]),
            |s| s.material_group = Some(1),
            |s| s.parent_handle = Some(2),
            |s| s.graph_update_enabled = Some(false),
            |s| s.interpolation_frame = None,
            |s| s.graph_iteration = None,
            |s| s.external_resources = true,
            |s| s.context_iteration = Some(2),
            |s| s.dynamic[4] += 1,
            |s| s.dynamic.truncate(3),
            |s| s.dynamic[0] -= 1,
            |s| s.topology.push(0),
            |s| s.slot += 1,
            |s| s.algorithm += 1,
            |s| s.version += 1,
        ] {
            let mut s = prior.clone();
            edit(&mut s);
            assert!(current.repeat_source(&s).is_none());
            let mut s = current.clone();
            edit(&mut s);
            assert!(s.repeat_source(&prior).is_none());
        }
        let mut old = prior.clone();
        old.repeated_from = Some(RecipeSource { tick: 7, net: 63 });
        assert!(current.repeat_source(&old).is_none());
        let mut next = current.clone();
        next.tick += 1;
        next.net += 1;
        assert!(next.repeat_source(&current).is_none());
        assert!(next.repeat_source(&prior).is_none());
    }

    #[test]
    fn unknown_recipe_formats_cannot_reach_the_decoder() {
        let accepted = |algorithm, version| Format { algorithm, version }.supported();
        assert!(accepted(Some(2), Some(3)));
        for (algo, version) in [
            (Some(3), Some(3)),
            (Some(2), Some(4)),
            (Some(2), Some(0)),
            (Some(2), None),
            (None, Some(3)),
        ] {
            assert!(!accepted(algo, version));
        }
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
