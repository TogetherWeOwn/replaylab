use super::skinning;
use anyhow::{Context, Result, bail, ensure};
use glam::{DMat4, DQuat, DVec3};
use gltf::accessor::{DataType, Dimensions};
use gltf::animation::{Interpolation, Property, util::ReadOutputs};
use gltf::scene::Transform;
use serde::Serialize;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[path = "look.rs"]
mod look;
#[path = "original_pose.rs"]
pub(crate) mod original_pose;
#[path = "reach.rs"]
mod reach;

#[derive(Debug)]
pub(crate) struct PoseHold(pub &'static str);
impl std::fmt::Display for PoseHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for PoseHold {}

#[derive(Serialize)]
pub(crate) struct Measurement {
    #[serde(skip_serializing_if = "Option::is_none")]
    seconds: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_seconds: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    binding: Option<Binding>,
    touched_nodes: usize,
    touched_joints: usize,
    max_joint_translation: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    limb_distances: Vec<reach::Residual>,
    meshes: Vec<MeshMeasurement>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    joints: Vec<Joint>,
}

#[derive(Serialize)]
struct Joint {
    node: usize,
    name: Option<String>,
    world_columns: [[f64; 4]; 4],
}

#[derive(Serialize)]
struct MeshMeasurement {
    node: usize,
    mesh: usize,
    vertex_count: usize,
    aabb_min: [f64; 3],
    aabb_max: [f64; 3],
    max_vertex_displacement: f64,
}
impl Measurement {
    pub(crate) fn mesh_bounds(&self) -> impl Iterator<Item = (DVec3, DVec3)> + '_ {
        self.meshes
            .iter()
            .map(|m| (DVec3::from(m.aabb_min), DVec3::from(m.aabb_max)))
    }

    pub(crate) fn select(&mut self, indices: &[usize]) {
        self.meshes.retain(|mesh| indices.contains(&mesh.mesh));
    }
}

#[derive(Serialize)]
struct Binding {
    source_bones: usize,
    matched: usize,
    different_reference_frames: usize,
}

#[derive(Default)]
struct Tracks {
    translation: Option<[f32; 3]>,
    rotation: Option<[f32; 4]>,
    scale: Option<[f32; 3]>,
    weights: Option<Vec<f32>>,
}

impl Tracks {
    fn matrix(&self, node: &gltf::Node<'_>) -> Result<DMat4> {
        let Transform::Decomposed {
            translation,
            rotation,
            scale,
        } = node.transform()
        else {
            bail!("Animated node {} has a matrix instead of TRS", node.index())
        };
        let local = Transform::Decomposed {
            translation: self.translation.unwrap_or(translation),
            rotation: self.rotation.unwrap_or(rotation),
            scale: self.scale.unwrap_or(scale),
        };
        Ok(DMat4::from_cols_array_2d(
            &local.matrix().map(|r| r.map(f64::from)),
        ))
    }
}

fn sample<T: Copy>(
    times: &[f32],
    values: impl Iterator<Item = Result<T>>,
    mode: Interpolation,
    seconds: f32,
    interpolate: impl FnOnce(T, T, f64) -> T,
) -> Result<T> {
    ensure!(
        !times.is_empty()
            && times.iter().all(|t| t.is_finite() && *t >= 0.)
            && times.windows(2).all(|p| p[0] < p[1]),
        "Invalid animation times"
    );
    let values = values.collect::<Result<Vec<_>>>()?;
    ensure!(
        times.len() == values.len(),
        "Mismatched animation key counts"
    );
    let right = times.partition_point(|&time| time <= seconds);
    let left = right.saturating_sub(1);
    if right == 0 || right == times.len() || mode == Interpolation::Step || times[left] == seconds {
        return Ok(values[left]);
    }
    let from = f64::from(times[left]);
    let t = (f64::from(seconds) - from) / (f64::from(times[right]) - from);
    Ok(interpolate(values[left], values[right], t))
}

fn vector(v: [f32; 3]) -> Result<DVec3> {
    let v = DVec3::from(v.map(f64::from));
    ensure!(v.is_finite(), "Invalid animation vector");
    Ok(v)
}

fn rotation(v: [f32; 4]) -> Result<DQuat> {
    let q = DQuat::from_array(v.map(f64::from));
    // Normalized byte accessors can introduce quantization error in a unit quaternion.
    ensure!((q.length() - 1.).abs() < 0.01, "Invalid rotation key");
    Ok(q.normalize())
}

fn read_tracks(
    animation: gltf::Animation<'_>,
    rest: &[Option<DMat4>],
    data: &[u8],
    seconds: f32,
) -> Result<(Vec<Option<Tracks>>, f32)> {
    let mut tracks: Vec<Option<Tracks>> = (0..rest.len()).map(|_| None).collect();
    let mut duration = 0_f32;
    ensure!(animation.channels().next().is_some(), "Empty animation");
    for channel in animation.channels() {
        let index = channel.target().node().index();
        ensure!(
            rest[index].is_some(),
            "Animation targets node {index} outside the scene"
        );
        let node = tracks[index].get_or_insert_with(Tracks::default);
        let sampler = channel.sampler();
        let input = sampler.input();
        let output = sampler.output();
        ensure!(
            input.data_type() == DataType::F32
                && input.dimensions() == Dimensions::Scalar
                && input.count() > 0,
            "Invalid time accessor"
        );
        let mode = sampler.interpolation();
        ensure!(
            matches!(mode, Interpolation::Linear | Interpolation::Step),
            "Unsupported animation interpolation"
        );
        let property = channel.target().property();
        let mut stride = 1;
        match property {
            Property::Translation | Property::Scale => ensure!(
                output.dimensions() == Dimensions::Vec3 && output.data_type() == DataType::F32,
                "Invalid vector accessor"
            ),
            Property::Rotation => ensure!(
                output.dimensions() == Dimensions::Vec4
                    && (output.data_type() == DataType::F32
                        || (output.normalized()
                            && matches!(
                                output.data_type(),
                                DataType::I8 | DataType::U8 | DataType::I16 | DataType::U16
                            ))),
                "Invalid rotation accessor"
            ),
            Property::MorphTargetWeights => {
                stride = channel
                    .target()
                    .node()
                    .mesh()
                    .and_then(|mesh| mesh.primitives().next())
                    .context("Morph track has no mesh")?
                    .morph_targets()
                    .len();
                ensure!(
                    stride > 0
                        && output.dimensions() == Dimensions::Scalar
                        && output.data_type() == DataType::F32,
                    "Invalid morph weight accessor"
                );
            }
        }
        ensure!(
            input.count().checked_mul(stride) == Some(output.count()),
            "Mismatched animation key counts"
        );
        let reader = channel.reader(|_| Some(data));
        let times: Vec<_> = reader
            .read_inputs()
            .context("Missing animation times")?
            .collect();
        let duplicate = match reader.read_outputs().context("Missing animation keys")? {
            ReadOutputs::Translations(keys) | ReadOutputs::Scales(keys) => {
                let keys = keys.map(vector);
                let key = sample(&times, keys, mode, seconds, DVec3::lerp)?;
                let slot = if property == Property::Translation {
                    &mut node.translation
                } else {
                    &mut node.scale
                };
                slot.replace(key.as_vec3().to_array()).is_some()
            }
            ReadOutputs::Rotations(keys) => {
                let key = sample(
                    &times,
                    keys.into_f32().map(rotation),
                    mode,
                    seconds,
                    DQuat::slerp,
                )?;
                node.rotation
                    .replace(key.normalize().as_quat().to_array())
                    .is_some()
            }
            ReadOutputs::MorphTargetWeights(keys) => {
                let values = keys.into_f32().collect::<Vec<_>>();
                ensure!(
                    values.len() == output.count() && values.iter().all(|v| v.is_finite()),
                    "Invalid morph weight"
                );
                let weights = (0..stride)
                    .map(|k| {
                        sample(
                            &times,
                            values[k..].iter().step_by(stride).copied().map(Ok),
                            mode,
                            seconds,
                            |a, b, t| (f64::from(a) * (1. - t) + f64::from(b) * t) as f32,
                        )
                    })
                    .collect::<Result<Vec<_>>>()?;
                node.weights.replace(weights).is_some()
            }
        };
        ensure!(!duplicate, "Duplicate animation channel for node {index}");
        duration = duration.max(times[times.len() - 1]);
    }
    ensure!(
        seconds <= duration,
        "Sample exceeds clip duration of {duration} seconds"
    );
    Ok((tracks, duration))
}

fn morph<'a>(
    primitive: &gltf::Primitive<'_>,
    data: &[u8],
    raw: &'a [[f32; 3]],
    weights: Option<&[f32]>,
) -> Result<Cow<'a, [[f32; 3]]>> {
    let Some(weights) = weights else {
        return Ok(Cow::Borrowed(raw));
    };
    ensure!(
        weights.len() == primitive.morph_targets().len() && weights.iter().all(|w| w.is_finite()),
        "Invalid mesh morph weights"
    );
    let mut result = Cow::Borrowed(raw);
    let reader = primitive.reader(|_| Some(data));
    for ((deltas, _, _), &weight) in reader.read_morph_targets().zip(weights) {
        if weight == 0. {
            continue;
        }
        let Some(deltas) = deltas else { continue };
        ensure!(deltas.len() == raw.len(), "Mismatched morph vertex count");
        for (xyz, delta) in result.to_mut().iter_mut().zip(deltas) {
            for (p, d) in xyz.iter_mut().zip(delta) {
                *p += weight * d;
            }
        }
    }
    Ok(result)
}

type ObserveMesh<'a> = dyn FnMut(&[DVec3], &[u32]) -> Result<()> + 'a;

fn compare_mesh(
    node: &gltf::Node<'_>,
    mesh: gltf::Mesh<'_>,
    buffers: &[Vec<u8>],
    rest: &[Option<DMat4>],
    posed: &[Option<DMat4>],
    weights: Option<&[f32]>,
    observe: &mut Option<&mut ObserveMesh<'_>>,
) -> Result<MeshMeasurement> {
    let defaults = node.weights().or_else(|| mesh.weights());
    let index = node.index();
    let palette = |world: &[Option<DMat4>]| {
        node.skin()
            .map(|skin| skinning::palette(skin, world, buffers))
            .transpose()
    };
    let rest_bones = palette(rest)?;
    let posed_bones = palette(posed)?;
    let mut vertex_count = 0;
    let mut min = DVec3::splat(f64::INFINITY);
    let mut max = -min;
    let mut displacement = 0_f64;
    for primitive in mesh.primitives() {
        let reader = primitive.reader(|_| Some(buffers[0].as_slice()));
        let raw: Vec<_> = reader
            .read_positions()
            .context("Missing mesh positions")?
            .collect();
        let positions = |bones: Option<&[DMat4]>,
                         transform: Option<DMat4>,
                         morph_weights: Option<&[f32]>|
         -> Result<Vec<DVec3>> {
            let raw = morph(&primitive, &buffers[0], &raw, morph_weights)?;
            if let Some(bones) = bones {
                return skinning::positions(&primitive, buffers, &raw, bones);
            }
            let transform = transform.context("Unplaced mesh")?;
            Ok(raw
                .iter()
                .map(|p| transform.transform_point3(DVec3::from(p.map(f64::from))))
                .collect())
        };
        let before = positions(rest_bones.as_deref(), rest[index], defaults)?;
        let after = positions(posed_bones.as_deref(), posed[index], weights.or(defaults))?;
        if let Some(visit) = observe {
            ensure!(
                primitive.mode() == gltf::mesh::Mode::Triangles,
                "Expected triangles"
            );
            let indices: Vec<_> = match reader.read_indices() {
                Some(ids) => ids.into_u32().collect(),
                None => (0..u32::try_from(after.len())?).collect(),
            };
            ensure!(
                !indices.is_empty()
                    && indices.len().is_multiple_of(3)
                    && indices.iter().all(|i| (*i as usize) < after.len()),
                "Invalid mesh indices"
            );
            visit(&after, &indices)?;
        }
        vertex_count += raw.len();
        for (a, b) in before.into_iter().zip(after) {
            let distance = a.distance(b);
            ensure!(distance.is_finite(), "Invalid vertex displacement");
            min = min.min(b);
            max = max.max(b);
            displacement = displacement.max(distance);
        }
    }
    ensure!(vertex_count > 0, "Empty mesh");
    Ok(MeshMeasurement {
        node: index,
        mesh: mesh.index(),
        vertex_count,
        aabb_min: min.to_array(),
        aabb_max: max.to_array(),
        max_vertex_displacement: displacement,
    })
}

pub(crate) fn measure(path: &Path, clip: &str, seconds: f32) -> Result<Measurement> {
    measure_glb(gltf::Gltf::open(path)?, clip, seconds)
}

fn measure_glb(glb: gltf::Gltf, clip: &str, seconds: f32) -> Result<Measurement> {
    Sampler::new(glb)?.named(clip, seconds)
}

struct Frame {
    overrides: Vec<Option<DMat4>>,
    tracks: Vec<Option<Tracks>>,
    time: Option<(f32, f32)>,
    binding: Option<Binding>,
    limb_distances: Vec<reach::Residual>,
}

pub(crate) struct Sampler {
    glb: gltf::Gltf,
    buffers: [Vec<u8>; 1],
    rest: Vec<Option<DMat4>>,
    scene_index: usize,
}

impl Sampler {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        Self::new(gltf::Gltf::open(path)?)
    }
    fn new(mut glb: gltf::Gltf) -> Result<Self> {
        let mut data = glb.blob.take().context("Expected a binary glTF file")?;
        let buffer = glb.buffers().next().context("Missing GLB buffer")?;
        ensure!(
            glb.buffers().len() == 1 && matches!(buffer.source(), gltf::buffer::Source::Bin),
            "Expected one embedded buffer"
        );
        ensure!(
            data.len() >= buffer.length() && data.len() - buffer.length() <= 3,
            "Incorrect GLB buffer length"
        );
        data.truncate(buffer.length());
        let buffers = [data];
        let scene = match glb.default_scene() {
            Some(scene) => scene,
            None => {
                ensure!(
                    glb.scenes().len() == 1,
                    "Expected one scene or a default scene"
                );
                glb.scenes().next().context("Missing scene")?
            }
        };
        let scene_index = scene.index();
        let rest = skinning::globals(&scene, glb.nodes().len())?;
        Ok(Self {
            glb,
            buffers,
            rest,
            scene_index,
        })
    }

    fn named(&self, clip: &str, seconds: f32) -> Result<Measurement> {
        ensure!(seconds.is_finite() && seconds >= 0., "Invalid sample time");
        let mut matches = self.glb.animations().filter(|a| a.name() == Some(clip));
        let animation = matches.next().context("No exact clip name match")?;
        ensure!(matches.next().is_none(), "Ambiguous clip name");
        let (tracks, duration) = read_tracks(animation, &self.rest, &self.buffers[0], seconds)?;
        let overrides = self
            .glb
            .nodes()
            .zip(&tracks)
            .map(|(node, tracks)| tracks.as_ref().map(|t| t.matrix(&node)).transpose())
            .collect::<Result<_>>()?;
        self.measure_frame(
            Frame {
                overrides,
                tracks,
                time: Some((seconds, duration)),
                binding: None,
                limb_distances: vec![],
            },
            None,
            None,
        )
    }

    pub(crate) fn original(
        &self,
        rig: &crate::animation::Skeleton,
        solved: original_pose::Solved,
        time: Option<(f32, f32)>,
        selected: &[usize],
        observe: Option<&mut ObserveMesh<'_>>,
    ) -> Result<Measurement> {
        ensure!(
            solved.world.len() == rig.names.len(),
            "Source skeleton size changed"
        );
        let mut names = BTreeMap::new();
        for (i, key) in rig.names.iter().enumerate() {
            if key.is_empty() || names.insert(key.to_ascii_lowercase(), i).is_some() {
                return Err(PoseHold("ambiguous_source_bone").into());
            }
        }
        let mut mapped = BTreeSet::new();
        let mut overrides = vec![None; self.rest.len()];
        let mut different = 0;
        let mut seen = BTreeSet::new();
        for node in self.glb.nodes().filter(|n| self.rest[n.index()].is_some()) {
            let Some(skin) = node.skin() else { continue };
            for joint in skin.joints() {
                let id = joint.index();
                if !seen.insert(id) {
                    continue;
                }
                let Some(name) = joint.name() else { continue };
                let Some(&j) = names.get(&name.to_ascii_lowercase()) else {
                    continue;
                };
                if !mapped.insert(j) {
                    return Err(PoseHold("ambiguous_model_bone").into());
                }
                let reference = rig.reference(name).context("Missing reference transform")?;
                let rest = self.rest[id].context("Unplaced joint")?;
                different += usize::from(!look::same_reference(reference, rest));
                overrides[id] = Some(solved.world[j]);
            }
        }
        if mapped.is_empty() {
            return Err(PoseHold("no_matching_joints").into());
        }
        let binding = Some(Binding {
            source_bones: rig.names.len(),
            matched: mapped.len(),
            different_reference_frames: different,
        });
        self.measure_frame(
            Frame {
                overrides,
                tracks: vec![],
                time,
                binding,
                limb_distances: solved.limb_distances,
            },
            Some(selected),
            observe,
        )
    }

    fn measure_frame(
        &self,
        frame: Frame,
        selected: Option<&[usize]>,
        mut observe: Option<&mut ObserveMesh<'_>>,
    ) -> Result<Measurement> {
        let Frame {
            overrides,
            tracks,
            time,
            binding,
            limb_distances,
        } = frame;
        let glb = &self.glb;
        let scene = glb
            .scenes()
            .nth(self.scene_index)
            .context("Missing scene")?;
        let rest = &self.rest;
        let buffers = &self.buffers;
        let values = if binding.is_some() {
            skinning::Overrides::World(&overrides)
        } else {
            skinning::Overrides::Local(&overrides)
        };
        let posed = skinning::globals_with(&scene, rest.len(), values)?;
        let mut joints = BTreeSet::new();
        let mut meshes = Vec::new();
        for node in glb.nodes().filter(|node| rest[node.index()].is_some()) {
            if let Some(mesh) = node.mesh() {
                if let Some(skin) = node.skin() {
                    joints.extend(skin.joints().map(|joint| joint.index()));
                }
                if selected.is_some_and(|indices| !indices.contains(&mesh.index())) {
                    continue;
                }
                let weights = tracks
                    .get(node.index())
                    .and_then(Option::as_ref)
                    .and_then(|t| t.weights.as_deref());
                meshes.push(compare_mesh(
                    &node,
                    mesh,
                    buffers,
                    rest,
                    &posed,
                    weights,
                    &mut observe,
                )?);
            }
        }
        ensure!(!meshes.is_empty(), "No meshes in scene");
        let mut max_joint_translation = 0_f64;
        for &i in &joints {
            let a = rest[i].context("Unplaced rest joint")?.w_axis.truncate();
            let b = posed[i].context("Unplaced sample joint")?.w_axis.truncate();
            let distance = a.distance(b);
            ensure!(distance.is_finite(), "Invalid joint displacement");
            max_joint_translation = max_joint_translation.max(distance);
        }
        let matrices = if binding.is_some() {
            glb.nodes()
                .filter(|n| joints.contains(&n.index()))
                .map(|n| {
                    let matrix = posed[n.index()].context("Unplaced joint")?;
                    ensure!(matrix.is_finite(), "Invalid world transform");
                    Ok(Joint {
                        node: n.index(),
                        name: n.name().map(str::to_owned),
                        world_columns: matrix.to_cols_array_2d(),
                    })
                })
                .collect::<Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        Ok(Measurement {
            binding,
            seconds: time.map(|t| t.0),
            duration_seconds: time.map(|t| t.1),
            joints: matrices,
            touched_nodes: overrides.iter().flatten().count(),
            touched_joints: joints.iter().filter(|&&i| overrides[i].is_some()).count(),
            max_joint_translation,
            limb_distances,
            meshes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn fixture() -> (Value, Vec<u8>) {
        let doc = json!({
            "asset": {"version":"2.0"},
            "scenes": [{"nodes":[0,2]}],
            "nodes": [
                {"translation":[2,0,0],"children":[1,3]},
                {"translation":[1,0,0]},
                {"translation":[100,0,0],"skin":0,"mesh":0},
                {"translation":[0,0,3],"mesh":1}
            ],
            "skins": [{"joints":[1]}],
            "meshes": [
                {"primitives":[{"mode":0,"attributes":{"POSITION":0,"JOINTS_0":1,"WEIGHTS_0":2}}]},
                {"primitives":[{"mode":0,"attributes":{"POSITION":0}}]}
            ],
            "buffers": [{"byteLength":116}],
            "bufferViews": [
                {"buffer":0,"byteLength":12},
                {"buffer":0,"byteOffset":12,"byteLength":4},
                {"buffer":0,"byteOffset":16,"byteLength":4},
                {"buffer":0,"byteOffset":20,"byteLength":8},
                {"buffer":0,"byteOffset":28,"byteLength":24},
                {"buffer":0,"byteOffset":52,"byteLength":32},
                {"buffer":0,"byteOffset":84,"byteLength":8},
                {"buffer":0,"byteOffset":92,"byteLength":24}
            ],
            "accessors": [
                {"bufferView":0,"count":1,"componentType":5126,"type":"VEC3","min":[1,0,0],"max":[1,0,0]},
                {"bufferView":1,"count":1,"componentType":5121,"type":"VEC4"},
                {"bufferView":2,"count":1,"componentType":5121,"normalized":true,"type":"VEC4"},
                {"bufferView":3,"count":2,"componentType":5126,"type":"SCALAR","min":[0],"max":[2]},
                {"bufferView":4,"count":2,"componentType":5126,"type":"VEC3"},
                {"bufferView":5,"count":2,"componentType":5126,"type":"VEC4"},
                {"bufferView":6,"count":2,"componentType":5126,"type":"SCALAR","min":[0.5],"max":[1.5]},
                {"bufferView":7,"count":2,"componentType":5126,"type":"VEC3"}
            ],
            "animations": [{"name":"test","samplers":[
                {"input":3,"output":4},
                {"input":3,"output":5},
                {"input":6,"output":7,"interpolation":"STEP"}
            ],"channels":[
                {"sampler":0,"target":{"node":0,"path":"translation"}},
                {"sampler":1,"target":{"node":1,"path":"rotation"}},
                {"sampler":2,"target":{"node":1,"path":"scale"}}
            ]}]
        });
        let mut data = vec![0_u8; 20];
        data[..4].copy_from_slice(&1_f32.to_le_bytes());
        data[16] = 255;
        let c = std::f32::consts::FRAC_1_SQRT_2;
        let times = [0., 2.];
        let parent_translation = [2., 0., 0., 6., 0., 0.];
        let joint_rotation_negated_end = [0., 0., 0., 1., 0., 0., -c, -c];
        let scale_times = [0.5, 1.5];
        let scale = [1., 1., 1., 2., 2., 2.];
        for track in [
            &times[..],
            &parent_translation,
            &joint_rotation_negated_end,
            &scale_times,
            &scale,
        ] {
            data.extend(track.iter().flat_map(|x| x.to_le_bytes()));
        }
        (doc, data)
    }

    fn fixture_glb(doc: &Value, data: &[u8]) -> Result<gltf::Gltf> {
        let mut glb = gltf::Gltf::from_slice(&serde_json::to_vec(doc)?)?;
        glb.blob = Some(data.to_vec());
        Ok(glb)
    }

    fn run(doc: &Value, data: &[u8], seconds: f32) -> Result<Measurement> {
        measure_glb(fixture_glb(doc, data)?, "test", seconds)
    }

    fn follow_fixture() -> (Value, Vec<u8>) {
        let (mut doc, data) = fixture();
        let c = std::f32::consts::FRAC_1_SQRT_2;
        doc["scenes"][0]["nodes"] = json!([5]);
        doc["nodes"][0] = json!({
            "name":"parent","children":[1],"scale":[2,1,3],
            "rotation":[0,0.38268343,0,0.92387953]
        });
        doc["nodes"][1]["name"] = json!("driven");
        doc["nodes"][1]["children"] = json!([3]);
        doc["nodes"][3]["name"] = json!("child");
        doc["nodes"].as_array_mut().unwrap().extend([
            json!({"name":"reference","translation":[4,5,6]}),
            json!({"children":[0,2,4],"translation":[10,20,30],"rotation":[c,0,0,c]}),
            json!({"name":"outside"}),
        ]);
        doc["skins"][0]["joints"] = json!([1, 3, 4]);
        for i in [1, 2] {
            doc["animations"][0]["channels"][i]["target"]["node"] = json!(4);
        }
        (doc, data)
    }

    fn add_morph_track(doc: &mut Value) {
        doc["meshes"][0]["primitives"][0]["targets"] = json!([{"POSITION":0}]);
        doc["animations"][0]["samplers"]
            .as_array_mut()
            .unwrap()
            .push(json!({"input":3,"output":6}));
        doc["animations"][0]["channels"]
            .as_array_mut()
            .unwrap()
            .push(json!({"sampler":3,"target":{"node":2,"path":"weights"}}));
    }

    #[test]
    fn use_global_joint_frames_across_different_parent_layouts() -> Result<()> {
        let (mut doc, data) = follow_fixture();
        let rig: crate::animation::Skeleton = serde_json::from_value(json!({
            "id":"a","names":["Reference","DRIVEN","not_in_model"],"parents":[-1,0,1],"coarse":3,
            "masks":[],"has_secondary":false,"prop":false,"game_bones":[],"local":[],
            "world":[[0,0,0,1,0,0,0,1],[0,0,0,1,0,0,0,1],[0,0,0,1,0,0,0,1]]
        }))?;
        let pose = || original_pose::Solved {
            world: vec![
                DMat4::IDENTITY,
                DMat4::from_translation(DVec3::new(1., 2., 3.)),
                DMat4::IDENTITY,
            ],
            limb_distances: vec![],
        };
        let run = |doc: &Value| {
            Sampler::new(fixture_glb(doc, &data)?)?.original(&rig, pose(), None, &[0, 1], None)
        };
        let got = run(&doc)?;
        let binding = got.binding.unwrap();
        assert_eq!((binding.matched, binding.source_bones), (2, 3));
        assert_eq!(binding.different_reference_frames, 2);
        let pos = |n: &str| {
            got.joints
                .iter()
                .find(|j| j.name.as_deref() == Some(n))
                .unwrap()
                .world_columns[3]
        };
        assert_eq!(pos("driven"), [1., 2., 3., 1.]);
        assert_eq!(pos("child"), [1., 2., 6., 1.]);
        assert_eq!(pos("reference"), [0., 0., 0., 1.]);
        assert_eq!(got.meshes[0].aabb_min, [2., 2., 3.]);
        doc["nodes"][3]["name"] = json!("driven");
        assert!(run(&doc).is_err());
        doc["nodes"][1]["name"] = json!("x");
        doc["nodes"][3]["name"] = json!("y");
        doc["nodes"][4]["name"] = json!("z");
        assert!(run(&doc).is_err());
        Ok(())
    }

    #[test]
    fn compares_joint_and_rigid_vertices_in_world_coordinates() -> Result<()> {
        let (doc, data) = fixture();
        let start = run(&doc, &data, 0.)?;
        assert_eq!(start.meshes[0].aabb_min, [4., 0., 0.]);
        assert_eq!(start.meshes[0].max_vertex_displacement, 0.);
        let mid = run(&doc, &data, 1.)?;
        assert_eq!(mid.duration_seconds, Some(2.));
        assert_eq!((mid.touched_nodes, mid.touched_joints), (2, 1));
        assert_eq!(mid.max_joint_translation, 2.);
        let c = std::f64::consts::FRAC_1_SQRT_2;
        let mesh = &mid.meshes[0];
        assert_eq!(mesh.vertex_count, 1);
        assert_eq!(mesh.aabb_min, mesh.aabb_max);
        assert!((mesh.aabb_min[0] - (5. + c)).abs() < 1e-6);
        assert!((mesh.aabb_min[1] - c).abs() < 1e-6);
        assert!((mesh.max_vertex_displacement - (2. + 2. * c).sqrt()).abs() < 1e-6);
        assert_eq!(mid.meshes[1].aabb_max, [5., 0., 3.]);
        assert_eq!(mid.meshes[1].max_vertex_displacement, 2.);
        let step = run(&doc, &data, 1.5)?;
        assert!(
            (step.meshes[0].aabb_min[1] - 2. * (3. * std::f64::consts::PI / 8.).sin()).abs() < 1e-6
        );
        let end = run(&doc, &data, 2.)?;
        assert!((end.meshes[0].max_vertex_displacement - 13_f64.sqrt()).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn samples_morph_weights_before_joint_skinning() -> Result<()> {
        let (mut doc, data) = fixture();
        add_morph_track(&mut doc);
        doc["meshes"][0]["weights"] = json!([0.75]);
        doc["nodes"][2]["weights"] = json!([0.25]);
        let begin = run(&doc, &data, 0.)?;
        assert_eq!(begin.meshes[0].aabb_min, [4.5, 0., 0.]);
        assert_eq!(begin.meshes[0].max_vertex_displacement, 0.25);
        let mid = run(&doc, &data, 1.)?;
        let xy = mid.meshes[0].aabb_min;
        assert!((xy[0] - 5. - 2_f64.sqrt()).abs() < 1e-6);
        assert!((xy[1] - 2_f64.sqrt()).abs() < 1e-6);
        doc["meshes"][0]["primitives"][0]["targets"] = json!([{"POSITION":0},{"POSITION":0}]);
        assert!(run(&doc, &data, 1.).is_err());
        Ok(())
    }

    #[test]
    fn rejects_invalid_samples_channels_and_ambiguous_names() {
        let (doc, data) = fixture();
        for time in [-1., f32::NAN, f32::INFINITY, 2.01] {
            assert!(run(&doc, &data, time).is_err());
        }
        for (offset, value) in [(24, 0_f32), (40, f32::NAN), (64, 0.)] {
            let mut bad = data.clone();
            bad[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            assert!(run(&doc, &bad, 0.).is_err());
        }
        let mut bad = doc.clone();
        bad["animations"][0]["channels"][2] = doc["animations"][0]["channels"][0].clone();
        assert!(run(&bad, &data, 1.).is_err());
        bad = doc.clone();
        bad["animations"][0]["samplers"][0]["interpolation"] = json!("CUBICSPLINE");
        assert!(run(&bad, &data, 1.).is_err());
        bad = doc.clone();
        bad["animations"][0]["channels"][2]["target"]["path"] = json!("weights");
        assert!(run(&bad, &data, 1.).is_err());
        bad = doc.clone();
        bad["buffers"][0]["uri"] = json!("external.bin");
        assert!(run(&bad, &data, 1.).is_err());
        bad = doc.clone();
        bad["animations"][0]["name"] = json!("Test");
        assert!(run(&bad, &data, 1.).is_err());
        bad = doc.clone();
        bad["animations"] = json!([doc["animations"][0], doc["animations"][0]]);
        assert!(run(&bad, &data, 1.).is_err());
        bad = doc.clone();
        bad["scenes"] = json!([{"nodes":[0,2]}, {"nodes":[0]}]);
        assert!(run(&bad, &data, 1.).is_err());
        bad["scene"] = json!(0);
        assert!(run(&bad, &data, 1.).is_ok());
    }
}
