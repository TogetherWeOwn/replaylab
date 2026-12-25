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
#[path = "clip.rs"]
pub(crate) mod clip;
#[path = "skinning.rs"]
mod skinning;
pub(crate) const GEOMETRY_VERSION: u32 = 2;
pub(crate) const METERS_PER_UNIT: f64 = 0.0254;
const LEAF: u32 = 1 << 31;
// Retain the underlying material layer in the low bits. This flag
// distinguishes the tracked actor itself from a different dynamic prop.
const SHRINE_MESH: u32 = 1 << 8;
fn shrine_surface(layer: u32, start: Vec3, dir: Vec3, distance: f32, anchor: Option<Vec3>) -> bool {
    if layer & SHRINE_MESH == 0 {
        return false;
    }
    let Some(origin) = anchor else {
        return false;
    };
    shrine_extent(origin, start + dir * distance)
}
fn shrine_extent(origin: Vec3, point: Vec3) -> bool {
    let d = (point - origin) * 0.0254;
    // The four rig roots agree with replay coordinates. The wider asset
    // spans 5.35 m from its axis and reaches 11.28 m above its base.
    d.truncate().length_squared() <= 36. && (-0.05..=12.3).contains(&d.z)
}

pub struct Map {
    tri: Vec<Tri>,
    nodes: Vec<Node>,
    shrine_points: Vec<Vec3>,
}

impl Map {
    fn new(tri: Vec<Tri>, nodes: Vec<Node>) -> Self {
        // Keep real extremal vertices of each tagged mesh in horizontal
        // slices. The speakers and the book can enter a shot from the
        // side when every body and crown probe is outside it. Cell
        // boundaries only add samples. No boxes are derived from them.
        let mut cells = BTreeMap::new();
        let dirs = [
            Vec3::X,
            -Vec3::X,
            Vec3::Y,
            -Vec3::Y,
            Vec3::X + Vec3::Y,
            Vec3::X - Vec3::Y,
            -Vec3::X + Vec3::Y,
            -Vec3::X - Vec3::Y,
        ];
        for t in tri.iter().filter(|t| t.layer & SHRINE_MESH != 0) {
            for p in t.p.map(Vec3::from) {
                let key = (p / Vec3::new(640., 640., 80.))
                    .floor()
                    .as_ivec3()
                    .to_array();
                let support = cells.entry(key).or_insert([p; 8]);
                for (dir, old) in dirs.iter().zip(support) {
                    if dir.dot(p) > dir.dot(*old) {
                        *old = p;
                    }
                }
            }
        }
        let mut shrine_points: Vec<_> = cells.into_values().flatten().collect();
        shrine_points.sort_by_key(|p| p.to_array().map(f32::to_bits));
        shrine_points.dedup();
        Self {
            tri,
            nodes,
            shrine_points,
        }
    }
    pub(crate) fn shrine_probe(
        &self,
        base: Vec3,
        check: impl FnMut(Vec3) -> Option<[f32; 3]>,
    ) -> Option<[f32; 3]> {
        self.shrine_points
            .iter()
            .copied()
            .filter(|&p| shrine_extent(base, p))
            .find_map(check)
    }
}
#[test]
fn shrine_outline_uses_local_tagged_mesh_vertices() {
    // Measured in a front-on view of the Amber base. One speaker at
    // either edge was omitted even though parts of both were visible.
    let a = Vec3::new(299., -7535., 980.);
    let b = Vec3::new(-2859., -7535., 980.);
    let left = [240.91, -7615.3833, 1253.7384];
    let right = [-2861.53, -7605.0195, 1268.3536];
    let mesh = |p: [f32; 3], layer| Tri { p: [p; 3], layer };
    let m = Map::new(
        vec![
            mesh(left, 3 | SHRINE_MESH),
            mesh(right, 3 | SHRINE_MESH),
            mesh([265., -7600., 1190.], 3),
        ],
        vec![],
    );
    let q = |p: Vec3| Some(p.to_array());
    assert_eq!(m.shrine_probe(a, q), Some(left));
    assert_eq!(m.shrine_probe(b, q), Some(right));
    assert_eq!(m.shrine_probe(a, |_| None), None);
    assert_eq!(
        m.shrine_probe(a, |p| (p.x > 250.).then(|| p.to_array())),
        None
    );
    assert_eq!(m.shrine_probe(Vec3::ZERO, q), None);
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
        world: &[Option<DMat4>],
        buf: &[Vec<u8>],
        depth: usize,
    ) -> Result<()> {
        ensure!(depth < 128, "Invalid scene graph");
        let transform = world[n.index()].context("Unplaced mesh node")?;
        if let Some(m) = n.mesh() {
            let bones = n
                .skin()
                .map(|s| skinning::palette(s, world, buf))
                .transpose()?;
            let shrine = bones.is_some()
                && matches!(
                    m.name(),
                    Some("shrine_sapphire.shrine_sapphire_model" | "shrine_amber.shrine_amber")
                );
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
                // A moving prop at its rest pose cannot prove occlusion.
                let k = if bones.is_some() && k == 0 { 3 } else { k };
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
                // Only raw positions are shared by instances. Poses are per skin.
                let placed = bones
                    .as_ref()
                    .map(|b| skinning::positions(&pr, buf, vertices, b))
                    .transpose()?;
                let ids = r
                    .read_indices()
                    .context("Missing indices")?
                    .into_u32()
                    .collect::<Vec<_>>();
                ensure!(ids.len() % 3 == 0);
                for t in ids.chunks_exact(3) {
                    let at = |i: usize| -> Result<DVec3> {
                        let j = t[i] as usize;
                        let q = if let Some(v) = &placed {
                            *v.get(j).context("Invalid skinned index")?
                        } else {
                            let p = vertices.get(j).context("Invalid vertex index")?;
                            transform.transform_point3(DVec3::from(p.map(f64::from)))
                        };
                        Ok(DVec3::new(q.z, q.x, q.y) / 0.0254)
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
                        layer: if shrine { k | SHRINE_MESH } else { k },
                    });
                    tally[k as usize] += 1;
                    self.counts[k as usize] += 1;
                }
            }
        }
        for ch in n.children() {
            self.walk(ch, world, buf, depth + 1)?;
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
    let scene = g
        .default_scene()
        .or_else(|| g.scenes().next())
        .context("No scene")?;
    let world = skinning::globals(&scene, g.nodes().len())?;
    for n in scene.nodes() {
        mesh.walk(n, &world, &buf, 0)?;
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
    let map = Map::new(mesh.tri, nodes);
    map.audit_tree()?;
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
        let m = Self::new(load(&d.join("triangles"))?, load(&d.join("nodes"))?);
        m.audit()?;
        Ok(m)
    }
    /// The builder writes nodes in preorder and each leaf owns one
    /// contiguous range. Verify that traversal can reach every triangle.
    fn audit_tree(&self) -> Result<()> {
        let mut stack = vec![0_usize];
        let (mut visited, mut cursor) = (0, 0_usize);
        while let Some(i) = stack.pop() {
            ensure!(i == visited, "Repeated or skipped BVH node {i}");
            let node = self.nodes.get(i).context("Missing BVH node")?;
            visited += 1;
            let (lo, hi) = (Vec3::from(node.lo), Vec3::from(node.hi));
            ensure!(
                lo.is_finite() && hi.is_finite() && lo.cmple(hi).all(),
                "Invalid BVH bounds at {i}"
            );
            let contains = |p: Vec3| lo.cmple(p).all() && p.cmple(hi).all();
            if node.b & LEAF == 0 {
                for index in [node.b as usize, node.a as usize] {
                    let child = self.nodes.get(index).context("Missing BVH child")?;
                    ensure!(
                        contains(child.lo.into()) && contains(child.hi.into()),
                        "BVH child outside parent at {i}"
                    );
                    stack.push(index);
                }
            } else {
                let count = (node.b & !LEAF) as usize;
                ensure!(
                    count > 0 && node.a as usize == cursor,
                    "Gap or overlap at BVH leaf {i}"
                );
                let end = cursor.checked_add(count).context("BVH count overflow")?;
                let faces = self
                    .tri
                    .get(cursor..end)
                    .context("BVH range outside mesh")?;
                ensure!(
                    faces
                        .iter()
                        .all(|t| t.layer & !SHRINE_MESH < 8
                            && t.p.iter().all(|p| contains((*p).into()))),
                    "Surface outside BVH leaf {i}"
                );
                cursor = end;
            }
        }
        ensure!(
            visited == self.nodes.len() && cursor == self.tri.len(),
            "Unreachable BVH data"
        );
        Ok(())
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
        self.trace_to(o, end, None)
    }
    pub fn trace_to(&self, o: Vec3, end: Vec3, shrine: Option<Vec3>) -> Hits {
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
                    if shrine_surface(t.layer, o, dir, dist, shrine) {
                        continue;
                    }
                    let layer = t.layer & !SHRINE_MESH;
                    if layer == 0 {
                        if dist < hits.wall.unwrap_or(len) {
                            hits.wall = Some(dist);
                            hits.wall_front = front;
                        }
                    } else {
                        hits.surface_mask |= 1 << layer;
                        if layer == 1 {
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
// The eye can be outside a wall while the near plane cuts through it.
// Enclose all four lens corners so the clearance check is independent of rotation.
const LENS_RADIUS_SQ: f32 = 4.0 * 4.0 * (1.0 + 16.0 / 9.0 + 9.0 / 16.0);

fn touches_lens(t: &Tri, at: Vec3) -> bool {
    let [a, b, c] = t.p.map(|p| Vec3::from(p) - at);
    let n = (b - a).cross(c - a);
    let area_sq = n.length_squared();
    let height = n.dot(a);
    if height * height > LENS_RADIUS_SQ * area_sq {
        return false;
    }
    let mut inside = area_sq > 0.;
    for (p, q) in [(a, b), (b, c), (c, a)] {
        let line = q - p;
        let length_sq = line.length_squared();
        let closest = if length_sq > 0. {
            p + line * (-p.dot(line) / length_sq).clamp(0., 1.)
        } else {
            p
        };
        if closest.length_squared() <= LENS_RADIUS_SQ {
            return true;
        }
        inside &= p.cross(q).dot(n) >= 0.;
    }
    inside
}

impl Map {
    pub fn clips_lens(&self, eye: [f32; 3]) -> bool {
        let at = Vec3::from(eye);
        let mut stack = vec![0usize];
        while let Some(i) = stack.pop() {
            let node = self.nodes[i];
            let closest = at.clamp(node.lo.into(), node.hi.into());
            if at.distance_squared(closest) > LENS_RADIUS_SQ {
                continue;
            }
            if node.b & LEAF == 0 {
                stack.extend([node.a as usize, node.b as usize]);
                continue;
            }
            let start = node.a as usize;
            if self.tri[start..start + (node.b & !LEAF) as usize]
                .iter()
                .any(|t| t.layer & !SHRINE_MESH == 0 && touches_lens(t, at))
            {
                return true;
            }
        }
        false
    }
}

#[test]
fn lens_clearance_checks_faces_edges_and_corners_before_clipping() {
    let floor = Tri {
        p: [[-100., -100., 0.], [100., -100., 0.], [0., 100., 0.]],
        layer: 0,
    };
    let mut tri = vec![floor; 32];
    let mut nodes = vec![];
    split(&mut tri, 0, &mut nodes);
    let mut map = Map::new(tri, nodes);
    for point in [
        [0., 0., 0.8],
        [0., 0., -7.],
        [5., 0., 0.],
        [0., -106., 3.],
        [104., -104., 2.],
    ] {
        assert!(map.clips_lens(point), "{point:?}");
    }
    for point in [
        [0., 0., 8.],
        [90., 90., 0.],
        [0., -108., 0.],
        [106., -106., 0.],
    ] {
        assert!(!map.clips_lens(point), "{point:?}");
    }
    for t in &mut map.tri {
        t.layer = 1;
    }
    assert!(!map.clips_lens([0., 0., 1.]));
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
    let mut m = Map::new(tri, nodes);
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
    let m = Map::new(tri, nodes);
    let h = m.trace(Vec3::Z, -Vec3::Z);
    assert!(h.front && h.wall == Some(1.));
    assert!(m.trace(-Vec3::Z, Vec3::Z).back);
    assert!(m.trace(Vec3::Z, 2. * Vec3::Z).wall.is_none());
}
#[test]
fn no_hidden_or_repeated_bvh_ranges() -> Result<()> {
    let t = Tri {
        p: [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
        layer: 0,
    };
    let mut tri = vec![t; 16];
    let mut nodes = vec![];
    split(&mut tri, 0, &mut nodes);
    let mut map = Map::new(tri, nodes);
    map.audit_tree()?;
    let original = map.nodes.clone();
    map.nodes[0].b = 1;
    assert!(map.audit_tree().is_err());
    map.nodes.clone_from(&original);
    map.nodes[2].a = 7;
    assert!(map.audit_tree().is_err());
    map.nodes.clone_from(&original);
    map.nodes[0].hi[0] = 0.5;
    assert!(map.audit_tree().is_err());
    map.nodes.clone_from(&original);
    map.tri[4].p[0][1] = f32::NAN;
    assert!(map.audit_tree().is_err());
    Ok(())
}
#[test]
#[ignore = "Requires a local VRF export"]
fn local_mesh() -> Result<()> {
    let path = PathBuf::from(std::env::var("REPLAYLAB_FIXTURE")?);
    let counts = build(&path)?;
    let map = Map::open(&path)?;
    map.audit_tree()?;
    assert_eq!(map.tri.len(), counts.iter().sum::<usize>());
    // Bypass the BVH for the reference. Sample across the exported map.
    for i in 0..8 {
        let t = map.tri[i * map.tri.len() / 8..]
            .iter()
            .find(|t| t.layer == 0)
            .context("No solid wall")?;
        let [a, b, c] = t.p.map(Vec3::from);
        let point = (a + b + c) / 3.;
        let normal = (b - a).cross(c - a).normalize();
        let start = point + normal * 128.;
        let end = point - normal * 128.;
        let distance = start.distance(end);
        let dir = (end - start) / distance;
        let reference = map
            .tri
            .iter()
            .filter(|t| t.layer & !SHRINE_MESH == 0)
            .filter_map(|t| intersect(t, start, dir).map(|p| p.0))
            .filter(|&v| v > 0.001 && v < distance - 0.001)
            .min_by(f32::total_cmp);
        ensure!(
            reference.is_some() && reference == map.trace(start, end).wall,
            "Direct scan disagrees on ray {i}"
        );
    }
    eprintln!(
        "Verified {} nodes and eight full-mesh ray scans. Layers {counts:?}",
        map.nodes.len()
    );
    Ok(())
}

// One mesh, two rigs, a decoy mesh transform and a non-identity inverse bind.
// A blocker at the object origin here would hide an unrelated actor.
#[test]
fn bound_instances_move_out_of_the_street() -> Result<()> {
    let doc=gltf::Gltf::from_slice(br#"{
        "asset":{"version":"2.0"},"scenes":[{"nodes":[0,1,2,3]}],
        "nodes":[{"translation":[-6,0,0]},{"translation":[10,0,0]},
        {"translation":[30,0,0],"mesh":0,"skin":0},{"mesh":0,"skin":1}],
        "skins":[{"joints":[0],"inverseBindMatrices":4},{"joints":[1],"inverseBindMatrices":4}],
        "buffers":[{"uri":"a.bin","byteLength":132}],
        "bufferViews":[{"buffer":0,"byteLength":36},
        {"buffer":0,"byteOffset":36,"byteLength":12},
        {"buffer":0,"byteOffset":48,"byteLength":12},
        {"buffer":0,"byteOffset":60,"byteLength":6},
        {"buffer":0,"byteOffset":68,"byteLength":64}],
        "accessors":[{"bufferView":0,"count":3,"componentType":5126,"type":"VEC3","min":[-1,-1,0],"max":[1,1,0]},
        {"bufferView":1,"count":3,"componentType":5121,"type":"VEC4"},
        {"bufferView":2,"count":3,"componentType":5121,"normalized":true,"type":"VEC4"},
        {"bufferView":3,"count":3,"componentType":5123,"type":"SCALAR"},
        {"bufferView":4,"count":1,"componentType":5126,"type":"MAT4"}],
        "materials":[{"name":"solid"}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0,"JOINTS_0":1,"WEIGHTS_0":2},"indices":3,"material":0}]}]
    }"#)?;
    let mut buffer = Vec::new();
    for x in [-1_f32, -1., 0., 1., -1., 0., 0., 1., 0.] {
        buffer.extend(x.to_le_bytes());
    }
    buffer.extend([0; 12]);
    buffer.extend([255, 0, 0, 0].repeat(3));
    buffer.extend([0, 0, 1, 0, 2, 0, 0, 0]);
    for x in glam::Mat4::from_translation(-2. * Vec3::X).to_cols_array() {
        buffer.extend(x.to_le_bytes());
    }
    let scene = doc.scenes().next().unwrap();
    let world = skinning::globals(&scene, doc.nodes().len())?;
    let buf = [buffer];
    let mut mesh = Mesh::default();
    for n in scene.nodes() {
        mesh.walk(n, &world, &buf, 0)?;
    }
    assert_eq!(mesh.tri.len(), 2);
    let mut nodes = vec![];
    split(&mut mesh.tri, 0, &mut nodes);
    let map = Map::new(mesh.tri, nodes);
    for (offset, mask) in [(-8., 8), (0., 0), (8., 8), (22., 0)] {
        let at = Vec3::Y * offset / 0.0254;
        let hit = map.trace(at - Vec3::X, at + Vec3::X);
        assert!(hit.wall.is_none());
        assert_eq!(hit.surface_mask, mask);
    }
    Ok(())
}

#[test]
fn own_shrine_never_hides_another_surface() {
    let a = Tri {
        p: [[-2., -2., 0.], [2., -2., 0.], [0., 2., 0.]],
        layer: 3 | SHRINE_MESH,
    };
    let mut m = Map::new(vec![a, a], vec![]);
    split(&mut m.tri, 0, &mut m.nodes);
    let probe = |m: &Map, x| m.trace_to(Vec3::Z, -Vec3::Z, Some(Vec3::X * x));
    assert_eq!(m.trace(Vec3::Z, -Vec3::Z).surface_mask, 8);
    assert_eq!(probe(&m, 0.).surface_mask, 0);
    assert_eq!(probe(&m, 1000.).surface_mask, 8);
    m.tri[1].layer = 3;
    assert_eq!(probe(&m, 0.).surface_mask, 8);
    m.tri[1].layer = 0;
    assert_eq!(probe(&m, 0.).wall, Some(1.));
}
