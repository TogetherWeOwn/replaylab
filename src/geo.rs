use crate::*;
use bytemuck::{Pod, Zeroable};
use glam::{DMat4, DVec3, Vec3};
use std::collections::BTreeMap;
use std::io::{Read, Write};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Tri {
    p: [[f32; 3]; 3],
    layer: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Node {
    lo: [f32; 3],
    a: u32,
    hi: [f32; 3],
    b: u32,
}
const LEAF: u32 = 1 << 31;
pub struct Map {
    tri: Vec<Tri>,
    nodes: Vec<Node>,
}
fn layer(mat: &str, alpha: gltf::material::AlphaMode, node: &str) -> u32 {
    let has = |s: &str, t: &str| t.split('|').any(|k| s.contains(k));
    if mat == "cosmic_veil" {
        1
    } else if mat == "cosmic_veil_doublesided" {
        2
    } else if has(
        node,
        "blocker_brush|tiny_trigger|breakable|prop_dynamic|func_brush|/entities/|moving_door|_interactive",
    ) {
        3
    } else if alpha == gltf::material::AlphaMode::Mask {
        4
    } else if has(mat, "glass|windowpane|refract|translucent|water_surface") {
        5
    } else if alpha == gltf::material::AlphaMode::Blend
        || has(
            mat,
            "particle|sprite|fog|smoke|beam|cloud|light_glow|skybox|decal|overlay|graffiti|snowflake|foliage|tree_lea|grass_|vine|shrub|cloth_flag|lamp_glow",
        )
    {
        6
    } else if mat.is_empty() {
        7
    } else {
        0
    }
}
#[derive(Default)]
struct Mesh {
    positions: BTreeMap<usize, Vec<[f32; 3]>>,
    tri: Vec<Tri>,
    materials: BTreeMap<String, [usize; 8]>,
    counts: [usize; 8],
}
impl Mesh {
    fn walk(
        &mut self,
        n: gltf::Node<'_>,
        parent: DMat4,
        buf: &[Vec<u8>],
        depth: usize,
    ) -> Result<()> {
        ensure!(depth < 128, "Invalid scene graph");
        let transform =
            parent * DMat4::from_cols_array_2d(&n.transform().matrix().map(|r| r.map(f64::from)));
        if let Some(m) = n.mesh() {
            let node =
                format!("{} {}", n.name().unwrap_or(""), m.name().unwrap_or("")).to_lowercase();
            for pr in m.primitives() {
                ensure!(
                    pr.mode() == gltf::mesh::Mode::Triangles,
                    "Unexpected mesh topology"
                );
                let material = pr.material();
                let name = material.name().unwrap_or("").to_lowercase();
                let k = layer(&name, material.alpha_mode(), &node);
                let tally = self.materials.entry(name).or_default();
                let r = pr.reader(|b| buf.get(b.index()).map(Vec::as_slice));
                let key = pr
                    .get(&gltf::Semantic::Positions)
                    .context("No positions")?
                    .index();
                let vertices = match self.positions.entry(key) {
                    std::collections::btree_map::Entry::Vacant(e) => {
                        e.insert(r.read_positions().context("No positions")?.collect())
                    }
                    std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                };
                let ids = r
                    .read_indices()
                    .context("Missing indices")?
                    .into_u32()
                    .collect::<Vec<_>>();
                ensure!(ids.len() % 3 == 0);
                for t in ids.chunks_exact(3) {
                    let at = |i: usize| {
                        vertices
                            .get(t[i] as usize)
                            .copied()
                            .map(|v| {
                                let q = transform.transform_point3(DVec3::from(v.map(f64::from)));
                                DVec3::new(q.z, q.x, q.y) / 0.0254
                            })
                            .context("Invalid index")
                    };
                    let (a, b, c) = (at(0)?, at(1)?, at(2)?);
                    ensure!(
                        a.is_finite() && b.is_finite() && c.is_finite(),
                        "Invalid vertex"
                    );
                    if (b - a).cross(c - a).length() * 0.0254f64.powi(2) <= 1e-7 {
                        continue;
                    }
                    self.tri.push(Tri {
                        p: [a, b, c].map(|p| p.as_vec3().to_array()),
                        layer: k,
                    });
                    tally[k as usize] += 1;
                    self.counts[k as usize] += 1;
                }
            }
        }
        for ch in n.children() {
            self.walk(ch, transform, buf, depth + 1)?;
        }
        Ok(())
    }
}
fn split(t: &mut [Tri], base: u32, nodes: &mut Vec<Node>) -> u32 {
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = -lo;
    for tri in t.iter() {
        for p in tri.p {
            let v = Vec3::from(p);
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    let idx = nodes.len() as u32;
    nodes.push(Node {
        lo: lo.to_array(),
        hi: hi.to_array(),
        a: base,
        b: LEAF | t.len() as u32,
    });
    if t.len() > 12 {
        let axis = (hi - lo).max_position();
        let mid = t.len() / 2;
        let center = |v: &Tri| v.p[0][axis] + v.p[1][axis] + v.p[2][axis];
        t.select_nth_unstable_by(mid, |a, b| center(a).total_cmp(&center(b)));
        let (l, r) = t.split_at_mut(mid);
        let a = split(l, base, nodes);
        let b = split(r, base + mid as u32, nodes);
        nodes[idx as usize].a = a;
        nodes[idx as usize].b = b;
    }
    idx
}
fn save<T: Pod>(d: &Path, v: &[T]) -> Result<()> {
    let mut f = fs::File::create(d)?;
    f.write_all(bytemuck::cast_slice(v))?;
    f.sync_all()?;
    Ok(())
}
fn load<T: Pod>(d: &Path) -> Result<Vec<T>> {
    let mut f = fs::File::open(d)?;
    let n = f.metadata()?.len() as usize;
    ensure!(n > 0 && n.is_multiple_of(size_of::<T>()));
    let mut v = vec![T::zeroed(); n / size_of::<T>()];
    f.read_exact(bytemuck::cast_slice_mut(&mut v))?;
    Ok(v)
}
pub fn build(d: &Path) -> Result<[usize; 8]> {
    let path = d.join("maps");
    let g = gltf::Gltf::open(path.join("dl_midtown.gltf"))?;
    let mut mesh = Mesh::default();
    let mut buf = Vec::new();
    for b in g.buffers() {
        let gltf::buffer::Source::Uri(uri) = b.source() else {
            bail!("Expected external buffers")
        };
        let f = path.join(uri).canonicalize()?;
        ensure!(f.starts_with(d.canonicalize()?));
        buf.push(fs::read(f)?);
    }
    for n in g
        .default_scene()
        .or_else(|| g.scenes().next())
        .context("No scene")?
        .nodes()
    {
        mesh.walk(n, DMat4::IDENTITY, &buf, 0)?;
    }
    drop(buf);
    drop(mesh.positions);
    write(&d.join("materials.json"), &mesh.materials)?;
    ensure!(
        mesh.tri.len() < LEAF as usize
            && mesh.counts[0] > 1000000
            && mesh.counts[1] > 0
            && mesh.counts[2] > 0,
        "Unrecognized geometry"
    );
    let mut nodes = Vec::new();
    split(&mut mesh.tri, 0, &mut nodes);
    let map = Map {
        tri: mesh.tri,
        nodes,
    };
    map.audit()?;
    save(&d.join("nodes"), &map.nodes)?;
    save(&d.join("triangles"), &map.tri)?;
    Ok(mesh.counts)
}
#[derive(Default, Debug, Serialize)]
pub struct Hits {
    pub wall: Option<f32>,
    #[serde(skip)]
    wall_front: bool,
    pub surface_mask: u32,
    pub front: bool,
    pub back: bool,
}
fn intersect(t: &Tri, o: Vec3, d: Vec3) -> Option<(f32, bool)> {
    let [a, b, c] = t.p.map(Vec3::from);
    let e = b - a;
    let f = c - a;
    let h = d.cross(f);
    let det = e.dot(h);
    if det.abs() < 1e-8 {
        return None;
    }
    let s = o - a;
    let u = s.dot(h) / det;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e);
    let v = d.dot(q) / det;
    if v < 0. || u + v > 1. {
        return None;
    }
    Some((f.dot(q) / det, det > 0.))
}
impl Map {
    pub fn open(d: &Path) -> Result<Self> {
        let m = Self {
            tri: load(&d.join("triangles"))?,
            nodes: load(&d.join("nodes"))?,
        };
        m.audit()?;
        Ok(m)
    }
    pub fn audit(&self) -> Result<()> {
        let mut tested = [0; 2];
        for t in &self.tri {
            if matches!(t.layer, 1 | 2) {
                let [a, b, c] = t.p.map(Vec3::from);
                let ctr = (a + b + c) / 3.;
                let n = (b - a).cross(c - a).normalize();
                for side in [-1., 1.] {
                    let (dist, front) =
                        intersect(t, ctr + n * side, -n * side).context("Failed veil test")?;
                    ensure!(
                        (dist - 1.).abs() < 0.02 && front == (side > 0.),
                        "Veil direction mismatch"
                    );
                }
                tested[t.layer as usize - 1] += 1;
            }
        }
        ensure!(tested[0] > 0 && tested[1] > 0);
        eprintln!("Verified both directions for {:?} veil triangles", tested);
        Ok(())
    }
    pub fn trace(&self, o: Vec3, end: Vec3) -> Hits {
        let mut hits = Hits::default();
        let len = o.distance(end);
        if len < 0.001 {
            return hits;
        }
        let dir = (end - o) / len;
        let inv = dir
            .to_array()
            .map(|v| if v.abs() < 1e-20 { 1e25 } else { v.recip() });
        let inv = Vec3::from(inv);
        let mut stack = vec![0usize];
        while let Some(i) = stack.pop() {
            let n = self.nodes[i];
            let a = (Vec3::from(n.lo) - o) * inv;
            let b = (Vec3::from(n.hi) - o) * inv;
            if a.min(b).max_element().max(0.) > a.max(b).min_element().min(len) {
                continue;
            }
            if n.b & LEAF == 0 {
                stack.extend([n.a as usize, n.b as usize]);
                continue;
            }
            for t in &self.tri[n.a as usize..(n.a + (n.b & !LEAF)) as usize] {
                if let Some((dist, front)) = intersect(t, o, dir)
                    && dist > 0.001
                    && dist < len - 0.001
                {
                    if t.layer == 0 {
                        if dist < hits.wall.unwrap_or(len) {
                            hits.wall = Some(dist);
                            hits.wall_front = front;
                        }
                    } else {
                        hits.surface_mask |= 1 << t.layer;
                        if t.layer == 1 {
                            hits.front |= front;
                            hits.back |= !front;
                        }
                    }
                }
            }
        }
        hits
    }
}
// The camera may be deep inside a solid, with no face close to the lens.
// Count first solid faces in all directions. Ignore transparent materials
// and sky openings. A vote is a review safeguard, never proof of visibility.
#[derive(Clone, Copy, Default, Debug, Serialize)]
pub struct Enclosure {
    pub front: u32,
    pub back: u32,
    pub suspect: bool,
}
impl Map {
    pub fn enclosure(&self, eye: [f32; 3]) -> Enclosure {
        let at = Vec3::from(eye);
        let mut view = Enclosure::default();
        for i in 0..64 {
            let z = (i as f32 + 0.5) / 32. - 1.;
            let r = (1. - z * z).sqrt();
            let (s, c) = (i as f32 * 2.399963).sin_cos();
            let hit = self.trace(at, at + Vec3::new(r * s, r * c, z) * 1800.);
            if hit.wall.is_some() {
                if hit.wall_front {
                    view.front += 1
                } else {
                    view.back += 1
                }
            }
        }
        view.suspect = view.back >= 16 && view.back > view.front;
        view
    }
}
#[test]
fn detect_inside_solid_and_ignore_farther_reversed_faces() {
    let mut tri = vec![];
    for (a, b, c) in [
        (Vec3::X, Vec3::Y, Vec3::Z),
        (Vec3::Y, Vec3::Z, Vec3::X),
        (Vec3::Z, Vec3::X, Vec3::Y),
    ] {
        for sign in [1., -1.] {
            let at = a * sign * 100.;
            let y = b * 100.;
            let z = c * 100. * sign;
            let v = [at - y - z, at + y - z, at + y + z, at - y + z];
            for (p, q) in [(1, 2), (2, 3)] {
                tri.push(Tri {
                    p: [v[0], v[p], v[q]].map(|v| v.to_array()),
                    layer: 0,
                });
            }
        }
    }
    let mut nodes = vec![];
    split(&mut tri, 0, &mut nodes);
    let mut m = Map { tri, nodes };
    let e = m.enclosure([0.; 3]);
    assert!(e.suspect && e.back == 64 && e.front == 0);
    let e = m.enclosure([145., 0., 0.]);
    assert!(!e.suspect && e.back == 0 && e.front > 0);
    for t in &mut m.tri {
        t.layer = 1;
    }
    let e = m.enclosure([0.; 3]);
    assert!(!e.suspect && e.front + e.back == 0);
}
#[test]
fn reverse_and_clip() {
    let mut tri = vec![
        Tri {
            p: [[-2., -2., 0.], [2., -2., 0.], [0., 2., 0.]],
            layer: 1
        };
        30
    ];
    tri[0].layer = 0;
    let mut nodes = vec![];
    split(&mut tri, 0, &mut nodes);
    let m = Map { tri, nodes };
    let h = m.trace(Vec3::Z, -Vec3::Z);
    assert!(h.front && h.wall == Some(1.));
    assert!(m.trace(-Vec3::Z, Vec3::Z).back);
    assert!(m.trace(Vec3::Z, 2. * Vec3::Z).wall.is_none());
}
#[test]
#[ignore = "Requires a local VRF export"]
fn local_mesh() -> Result<()> {
    let path = PathBuf::from(std::env::var("REPLAYLAB_FIXTURE")?);
    let counts = build(&path)?;
    eprintln!("{counts:?}");
    Ok(())
}
