use super::camera::{Matrix, inverse, product};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::array::from_fn;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
pub(super) struct Asset {
    pub model: String,
    model_id: String,
    model_record: PathBuf,
    model_sha256: String,
}

#[derive(Deserialize)]
struct Record {
    name: String,
    id: String,
    glb: PathBuf,
}

#[derive(Deserialize)]
pub(super) struct Actor {
    pub entity: u32,
    pub serial: u32,
    pub kind: String,
    pub tick: u32,
    pub net: u32,
    pub assets: String,
    pub mesh_group_mask: Option<String>,
    pub material_group: Option<serde_json::Value>,
    pub measurement: Option<Measurement>,
    pub origin: Option<[f64; 3]>,
    pub root_angles: Option<[f64; 3]>,
    pub scale: Option<f64>,
}

#[derive(Deserialize)]
pub(super) struct Measurement {
    joints: Vec<Joint>,
}
#[derive(Deserialize)]
struct Joint {
    node: usize,
    name: Option<String>,
    world_columns: Matrix,
}

type Bone = [f32; 12];
struct Bind {
    node: usize,
    name: Option<String>,
    parent: i16,
    world: Matrix,
}

pub(super) struct Rig(Vec<Bind>);

impl Asset {
    pub fn rig(&self, cache: &Path) -> Result<Rig> {
        let path = self.model_record.canonicalize()?;
        let root = path.parent().context("Missing model root")?;
        ensure!(
            root.starts_with(cache)
                && path.file_name().is_some_and(|s| s == "model.json")
                && root.file_name().and_then(|s| s.to_str()) == Some(self.model_id.as_str()),
            "Model outside the prepared assets"
        );
        let m: Record = serde_json::from_slice(&std::fs::read(path.as_path())?)?;
        let dir = root.join("data");
        let model = dir.join(m.glb).canonicalize()?;
        ensure!(
            m.name == self.model && m.id == self.model_id && model.starts_with(dir),
            "Unexpected model record"
        );
        let raw = std::fs::read(model)?;
        ensure!(
            raw.starts_with(b"glTF") && format!("{:x}", Sha256::digest(&raw)) == self.model_sha256,
            "Exported model changed"
        );
        Rig::load(&raw)
    }
}

impl Rig {
    fn load(raw: &[u8]) -> Result<Self> {
        let glb = gltf::Gltf::from_slice(raw)?;
        let data = glb.blob.as_deref().context("Missing model buffer")?;
        let skin = glb.skins().next().context("Missing model skin")?;
        let ids = skin.joints().map(|j| j.index()).collect::<Vec<_>>();
        let count = ids.len();
        ensure!(
            (1..1024).contains(&count) && ids.iter().collect::<BTreeSet<_>>().len() == count,
            "Invalid joint count"
        );
        let mut parents = BTreeMap::new();
        for (index, node) in skin.joints().enumerate() {
            for j in node.children() {
                ensure!(
                    parents.insert(j.index(), index as i16).is_none(),
                    "Ambiguous parent"
                );
            }
        }
        let acc = skin
            .inverse_bind_matrices()
            .context("Missing inverse binds")?;
        ensure!(
            acc.count() == count
                && acc.data_type() == gltf::accessor::DataType::F32
                && acc.dimensions() == gltf::accessor::Dimensions::Mat4,
            "Invalid inverse binds"
        );
        let matrices = skin
            .reader(|b| (b.index() == 0).then_some(data))
            .read_inverse_bind_matrices()
            .context("Invalid bind buffer")?;
        let mut bones = Vec::with_capacity(count);
        for (j, columns) in skin.joints().zip(matrices) {
            let node = j.index();
            let matrix = from_fn(|i| columns.map(|c| f64::from(c[i])));
            bones.push(Bind {
                node,
                name: j.name().map(str::to_owned),
                parent: *parents.get(&node).unwrap_or(&-1),
                world: inverse(matrix)?,
            });
        }
        ensure!(bones.len() == count, "Truncated model skeleton");
        Ok(Self(bones))
    }

    pub fn solve(
        &self,
        root: Bone,
        parents: &[i16],
        initial: &[Bone],
        measurement: &Measurement,
    ) -> Result<Vec<Bone>> {
        ensure!(
            parents.iter().copied().eq(self.0.iter().map(|b| b.parent))
                && initial.len() == self.0.len(),
            "Skeleton hierarchy differs"
        );
        let joints = measurement
            .joints
            .iter()
            .map(|j| (j.node, j))
            .collect::<BTreeMap<_, _>>();
        ensure!(
            joints.len() == self.0.len() && joints.len() == measurement.joints.len(),
            "Joint list differs"
        );
        let mut out = Vec::with_capacity(self.0.len());
        for (base, bind) in initial.iter().zip(&self.0) {
            let joint = joints.get(&bind.node).context("Missing joint")?;
            ensure!(joint.name == bind.name, "Wrong joint name");
            let expected = convert(root, bind.world);
            ensure!(
                base.iter()
                    .zip(expected)
                    .all(|(&a, b)| (f64::from(a) - b).abs() < 0.015),
                "Invalid model bind"
            );
            let world = from_fn(|i| joint.world_columns.map(|c| c[i]));
            let pose = convert(root, world).map(|v| v as f32);
            ensure!(
                pose.iter().all(|v| v.is_finite()),
                "Invalid joint transform"
            );
            out.push(pose);
        }
        Ok(out)
    }
}

pub(super) fn mask(s: &str) -> Result<u64> {
    ensure!(
        s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid mesh group mask"
    );
    Ok(u64::from_str_radix(s, 16)?)
}

pub(super) fn transform([x, y, z]: [f64; 3], angles: [f64; 3], k: f64) -> Result<Bone> {
    ensure!(k > 0., "Invalid model scale");
    let [(sp, cp), (sy, cy), (sr, cr)] = angles.map(|v| v.to_radians().sin_cos());
    let tr = [
        k * cp * cy,
        k * (sr * sp * cy - cr * sy),
        k * (cr * sp * cy + sr * sy),
        x,
        k * cp * sy,
        k * (sr * sp * sy + cr * cy),
        k * (cr * sp * sy - sr * cy),
        y,
        -k * sp,
        k * cp * sr,
        k * cp * cr,
        z,
    ]
    .map(|v| v as f32);
    ensure!(tr.iter().all(|v| v.is_finite()), "Invalid model transform");
    Ok(tr)
}

fn convert(tr: Bone, world: Matrix) -> [f64; 12] {
    let identity = [0., 0., 0., 1.];
    let mut m = [world[2], world[0], world[1], identity];
    let mut root = [identity; 4];
    for i in 0..3 {
        m[i][3] /= 0.0254;
        root[i] = from_fn(|j| tr[i * 4 + j] as f64);
    }
    let posed = product(root, m);
    from_fn(|i| posed[i / 4][i % 4])
}

#[derive(Deserialize)]
pub(super) struct Props {
    models: Vec<PropModel>,
    frames: BTreeMap<u32, PropFrame>,
}
#[derive(Deserialize)]
struct PropModel {
    model_id: String,
    mesh_mask: String,
    model: String,
    bind_pose: bool,
}
#[derive(Deserialize)]
struct PropFrame {
    engine: u32,
    active: Vec<Prop>,
    held: Vec<[u32; 2]>,
    inactive: usize,
    other_subclasses: usize,
}
#[derive(Deserialize)]
pub(super) struct Prop {
    pub entity: u32,
    serial: u32,
    model: String,
    kind: Option<String>,
    pub mesh_mask: String,
    pub origin: [f64; 3],
    pub angles: [f64; 3],
    pub scale: f64,
}

pub(super) struct Objects<'a> {
    pub props: Vec<(&'a str, &'a Prop)>,
    pub receipt: serde_json::Value,
}
impl Props {
    pub fn at(&self, tick: u32, engine: u32, actors: &[&Actor]) -> Result<Objects<'_>> {
        let frame = self.frames.get(&tick).context("No breakable frame")?;
        ensure!(frame.engine == engine, "Breakable clock mismatch");
        let models = self
            .models
            .iter()
            .map(|m| ((&m.model_id, &m.mesh_mask), m))
            .collect::<BTreeMap<_, _>>();
        ensure!(
            models.len() == self.models.len(),
            "Duplicate breakable model"
        );
        let mut used = actors.iter().map(|a| a.entity).collect::<BTreeSet<_>>();
        ensure!(
            used.len() == actors.len() && !used.contains(&0),
            "Duplicate or invalid actor"
        );
        let mut props = Vec::new();
        let mut bind_pose = 0;
        let mut vaults = Vec::new();
        for p in &frame.active {
            ensure!(
                p.entity > 0 && used.insert(p.entity),
                "Duplicate breakable entity"
            );
            match p.kind.as_deref().unwrap_or("standard") {
                "standard" => (),
                "vault" => vaults.push([p.entity, p.serial]),
                _ => anyhow::bail!("Unknown prop class"),
            }
            let model = models
                .get(&(&p.model, &p.mesh_mask))
                .context("Unknown breakable model or mesh group")?;
            ensure!(model.model.ends_with(".vmdl"), "Invalid prop model");
            props.push((model.model.as_str(), p));
            bind_pose += usize::from(model.bind_pose);
        }
        let receipt = serde_json::json!({"engine":engine, "active":props.len(), "vaults":vaults.len(), "vault_actors":vaults,
            "held":frame.held.len(),"inactive":frame.inactive,"other_subclasses":frame.other_subclasses,"bind_pose":bind_pose});
        Ok(Objects { props, receipt })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn solve_checks_axis_order_scale_and_bind_before_applying_joints() -> Result<()> {
        let tr = transform([10., 20., 30.], [0.; 3], 2.)?;
        let w = from_fn(|i| from_fn(|j| if i == j { 1. } else { 0. }));
        let rig = Rig(vec![Bind {
            node: 3,
            name: None,
            parent: -1,
            world: w,
        }]);
        let mut columns = w;
        columns[3] = [0.0254, 0.0508, -0.0254, 1.];
        let mut m = Measurement {
            joints: vec![Joint {
                node: 3,
                name: None,
                world_columns: columns,
            }],
        };
        let initial = [[0., 0., 2., 10., 2., 0., 0., 20., 0., 2., 0., 30.]];
        assert_eq!(
            rig.solve(tr, &[-1], &initial, &m)?,
            [[0., 0., 2., 8., 2., 0., 0., 22., 0., 2., 0., 34.]]
        );
        assert!(rig.solve(tr, &[0], &initial, &m).is_err());
        assert!(rig.solve(tr, &[-1], &[[0.; 12]], &m).is_err());
        m.joints[0].name = Some("unknown".to_owned());
        assert!(rig.solve(tr, &[-1], &initial, &m).is_err());
        assert!(transform([0.; 3], [0.; 3], 0.).is_err());
        assert!(mask("FF").is_err());
        assert_eq!(mask("ffffffffffffffff")?, u64::MAX);
        Ok(())
    }
}
