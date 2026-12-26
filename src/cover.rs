//! Experimental sightlines through standard replay breakables. Map and actor
//! counts stay independent so neither can silently gain or lose samples.
use super::sight;
use super::{METERS_PER_UNIT, Pinhole, Projection};
use crate::{
    assets::Library,
    install,
    replay::breakables::{Frame, Instance},
    rig,
};
use anyhow::{Context, Result, ensure};
use glam::{DQuat, DVec3, EulerRot};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap as Map, BTreeSet};

#[derive(Serialize)]
pub(in crate::pose) struct Scene {
    note: &'static str,
    pub frames: Map<u32, Frame>,
    models: Vec<Model>,
    #[serde(skip)]
    geometry: Map<(u64, u64), Shape>,
}

#[derive(Serialize)]
struct Model {
    model_id: String,
    mesh_mask: String,
    model: String,
    glb_sha256: String,
    lod0_mesh_indices: Vec<usize>,
    triangles: usize,
    bind_pose: bool,
}

#[derive(Serialize, Deserialize, Default)]
pub(crate) struct Coverage {
    map_clear_samples: u32,
    intercepted_samples: u32,
    remaining_samples: u32,
    pub(crate) intercepted_front_samples: u32,
    pub(crate) remaining_front_samples: u32,
    pub(crate) remaining_front_centers_xyxy_in_source: Option<[u32; 4]>,
    first_hits: Vec<Hit>,
}

impl Coverage {
    pub(crate) fn actors(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.first_hits.iter().map(|h| (h.entity, h.serial))
    }
    pub(crate) fn check(&self, clear: u32, front: u32, bounds: Option<[u32; 4]>) -> Result<()> {
        let n = self.remaining_front_samples;
        ensure!(
            self.map_clear_samples == clear
                && self.remaining_samples.checked_add(self.intercepted_samples) == Some(clear)
                && self.intercepted_front_samples.checked_add(n) == Some(front)
                && self.intercepted_front_samples <= self.intercepted_samples
                && n <= self.remaining_samples
                && self.first_hits.iter().all(|h| h.samples > 0)
                && self
                    .first_hits
                    .iter()
                    .try_fold(0u32, |a, h| a.checked_add(h.samples))
                    == Some(self.intercepted_samples)
                && self.remaining_front_centers_xyxy_in_source.is_some() == (n > 0)
                && (self.intercepted_front_samples > 0
                    || bounds == self.remaining_front_centers_xyxy_in_source),
            "Inconsistent breakable counts"
        );
        if let Some(b) = self.remaining_front_centers_xyxy_in_source {
            let original = bounds.context("Missing front extent")?;
            ensure!(
                (0..2).all(|axis| original[axis] <= b[axis]
                    && b[axis] <= b[axis + 2]
                    && b[axis + 2] <= original[axis + 2])
                    && b.iter().all(|x| x % 4 == 2),
                "Invalid remaining front extent"
            );
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Hit {
    entity: u32,
    serial: u32,
    samples: u32,
    bind_pose: bool,
}

#[derive(Default)]
struct Shape {
    radius: f64,
    triangles: Vec<[DVec3; 3]>,
    bind_pose: bool,
}

impl Shape {
    fn load(model: &rig::Evidence, indices: &[usize]) -> Result<Self> {
        let file = gltf::Gltf::open(&model.glb)?;
        let bytes = file.blob.as_deref().context("Missing prop geometry")?;
        let mut shape = Self::default();
        for &idx in indices {
            let mut matching = file
                .nodes()
                .filter(|n| n.mesh().is_some_and(|m| m.index() == idx));
            let node = matching.next().context("Missing breakable mesh node")?;
            ensure!(
                matching.next().is_none()
                    && node.transform().matrix() == glam::Mat4::IDENTITY.to_cols_array_2d()
                    && !file
                        .nodes()
                        .any(|n| n.children().any(|c| c.index() == node.index())),
                "Unsupported breakable node transform"
            );
            shape.bind_pose |= node.skin().is_some();
            for prim in node.mesh().unwrap().primitives() {
                ensure!(
                    prim.mode() == gltf::mesh::Mode::Triangles,
                    "Expected breakable triangles"
                );
                let reader = prim.reader(|b| (b.index() == 0).then_some(bytes));
                let positions = reader
                    .read_positions()
                    .context("Missing breakable vertices")?
                    .map(|v| {
                        let [x, y, z] = v.map(f64::from);
                        DVec3::new(z, x, y) / METERS_PER_UNIT
                    })
                    .collect::<Vec<_>>();
                ensure!(
                    positions.iter().all(|v| v.is_finite()),
                    "Invalid breakable vertices"
                );
                let ids = reader
                    .read_indices()
                    .context("Missing breakable indices")?
                    .into_u32()
                    .collect::<Vec<_>>();
                ensure!(
                    !ids.is_empty()
                        && ids.len() % 3 == 0
                        && ids.iter().all(|&i| (i as usize) < positions.len()),
                    "Invalid breakable triangle list"
                );
                for v in ids.chunks_exact(3) {
                    shape.triangles.push([
                        positions[v[0] as usize],
                        positions[v[1] as usize],
                        positions[v[2] as usize],
                    ]);
                }
            }
        }
        shape.radius = shape
            .triangles
            .iter()
            .flatten()
            .map(|p| p.length())
            .fold(0., f64::max);
        ensure!(
            shape.radius.is_finite() && shape.radius > 0.,
            "Empty breakable shape"
        );
        ensure!(
            install::sha(&model.glb)? == model.digest,
            "Breakable model changed"
        );
        Ok(shape)
    }
}

// Double sided. A ray ends at the subject surface, never beyond it.
fn intersection([a, b, c]: [DVec3; 3], eye: DVec3, ray: DVec3) -> Option<f64> {
    let ab = b - a;
    let ac = c - a;
    let p = ray.cross(ac);
    let det = ab.dot(p);
    if det == 0. {
        return None;
    }
    let v = eye - a;
    let u = v.dot(p) / det;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = v.cross(ab);
    let w = ray.dot(q) / det;
    if w < 0. || u + w > 1. {
        return None;
    }
    Some(ac.dot(q) / det)
}

struct Ray {
    delta: DVec3,
    near: f64,
    front: f64,
    index: Option<usize>,
    actor_front: Option<[u32; 2]>,
}

fn trace(
    eye: DVec3,
    rays: &mut [Ray],
    max_distance: f64,
    shape: &Shape,
    obj: &Instance,
    index: usize,
) {
    let shift = eye - DVec3::from(obj.origin.map(f64::from));
    let scale = f64::from(obj.scale);
    let radius = shape.radius * scale + 1e-5;
    if shift.length() > max_distance + radius {
        return;
    }
    let [p, y, r] = obj.angles.map(|x| f64::from(x).to_radians());
    let inverse = DQuat::from_euler(EulerRot::ZYX, y, p, r).conjugate();
    let local_eye = inverse * shift / scale;
    for ray in rays {
        let d = ray.delta;
        let t = (-shift.dot(d) / d.length_squared()).clamp(0., 1.);
        if (shift + t * d).length_squared() > radius * radius {
            continue;
        }
        let local_ray = inverse * d / scale;
        for &triangle in &shape.triangles {
            if let Some(hit) = intersection(triangle, local_eye, local_ray)
                && hit >= ray.near
                && hit < ray.front
            {
                ray.front = hit;
                ray.index = Some(index);
            }
        }
    }
}

impl Scene {
    pub(in crate::pose) fn load(
        frames: Map<u32, Frame>,
        models: &Map<u64, rig::Evidence>,
        library: &Library,
    ) -> Result<Self> {
        let mut scene = Self {
            note: "Standard breakables and, for native studies, active Sinner's Sacrifice vaults. Counts are before actor occlusion. Skinned models use their bind pose. Surfaces are double-sided and opaque. A missing hit cannot establish visibility.",
            frames,
            models: Vec::new(),
            geometry: Map::new(),
        };
        let pairs: BTreeSet<_> = scene
            .frames
            .values()
            .flat_map(|frame| frame.active.iter().map(|p| (p.model, p.mesh_mask)))
            .collect();
        for (id, mask) in pairs {
            let model = models.get(&id).context("No breakable model")?;
            let mesh_mask = format!("{mask:016x}");
            let lod = model.layout.select(&mesh_mask)?;
            let name = &library.asset(id, ".vmdl")?.name;
            let shape = Shape::load(model, &lod)
                .with_context(|| format!("Breakable geometry for {name}"))?;
            scene.models.push(Model {
                model_id: format!("{id:016x}"),
                mesh_mask,
                model: name.clone(),
                glb_sha256: model.digest.clone(),
                lod0_mesh_indices: lod,
                triangles: shape.triangles.len(),
                bind_pose: shape.bind_pose,
            });
            scene.geometry.insert((id, mask), shape);
        }
        Ok(scene)
    }
    pub(super) fn measure(
        &self,
        projection: &mut Projection,
        depths: &sight::ActorDepths,
    ) -> Result<()> {
        let view = projection.camera;
        let props = self.frames.get(&view.tick).context("Missing prop frame")?;
        ensure!(props.engine == view.engine, "Breakable clock mismatch");
        let Some(sight) = projection.map_sightlines.as_ref() else {
            return Ok(());
        };
        let pin = Pinhole::new(view.pose);
        let mut rays = sight
            .clear_centers(depths)
            .map(|(p, front)| {
                let (start, end) = pin.sightline(p);
                Ray {
                    delta: end - start,
                    near: 8. * METERS_PER_UNIT / p[2],
                    front: 1.,
                    index: None,
                    actor_front: front.then_some([p[0] as u32, p[1] as u32]),
                }
            })
            .collect::<Vec<_>>();
        ensure!(
            rays.len() == sight.clear_samples as usize,
            "Breakable pass needs original map depths"
        );
        let max_distance = rays.iter().map(|r| r.delta.length()).fold(0., f64::max);
        if !rays.is_empty() {
            for (index, obj) in props.active.iter().enumerate() {
                trace(
                    pin.eye,
                    &mut rays,
                    max_distance,
                    &self.geometry[&(obj.model, obj.mesh_mask)],
                    obj,
                    index,
                );
            }
        }
        let mut counts = Map::<usize, u32>::new();
        let mut intercepted_front_samples = 0;
        let mut remaining_front_samples = 0;
        let mut remaining_front_centers_xyxy_in_source = None;
        for ray in rays {
            if let Some(i) = ray.index {
                *counts.entry(i).or_default() += 1;
                intercepted_front_samples += u32::from(ray.actor_front.is_some());
            } else if let Some(center) = ray.actor_front {
                remaining_front_samples += 1;
                sight::include(&mut remaining_front_centers_xyxy_in_source, center);
            }
        }
        let intercepted_samples = counts.values().sum();
        let first_hits = counts
            .into_iter()
            .map(|(i, samples)| {
                let obj = &props.active[i];
                Hit {
                    entity: obj.entity,
                    serial: obj.serial,
                    samples,
                    bind_pose: self.geometry[&(obj.model, obj.mesh_mask)].bind_pose,
                }
            })
            .collect();
        projection.breakable_sightlines = Some(Coverage {
            map_clear_samples: sight.clear_samples,
            intercepted_samples,
            remaining_samples: sight.clear_samples - intercepted_samples,
            intercepted_front_samples,
            remaining_front_samples,
            remaining_front_centers_xyxy_in_source,
            first_hits,
        });
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::super::{Camera, sight::Footprint};
    use super::*;
    use crate::geo::Hits;
    fn plane() -> Shape {
        Shape {
            triangles: vec![[
                DVec3::new(0., -2., -2.),
                DVec3::new(0., 2., -2.),
                DVec3::new(0., 0., 2.),
            ]],
            radius: 3.,
            bind_pose: false,
        }
    }
    fn instance(x: f32) -> Instance {
        Instance {
            kind: Default::default(),
            entity: 14,
            serial: 82,
            subclass: 10,
            model: 11,
            mesh_mask: u64::MAX,
            origin: [x, 0., 0.],
            angles: [0.; 3],
            scale: 1.,
        }
    }
    fn ray(end: DVec3) -> Ray {
        Ray {
            delta: end,
            near: 8. / end.length(),
            front: 1.,
            index: None,
            actor_front: None,
        }
    }

    #[test]
    fn clips_behind_before_near_and_beyond_the_subject() {
        let mut rays = [ray(DVec3::X * 100.)];
        for x in [-5., 0., 7.99, 100., 200.] {
            trace(DVec3::ZERO, &mut rays, 100., &plane(), &instance(x), 0);
            assert!(rays[0].index.is_none(), "unexpected hit at {x}");
        }
        trace(DVec3::ZERO, &mut rays, 100., &plane(), &instance(8.), 4);
        assert_eq!(rays[0].index, Some(4));
    }
    #[test]
    fn the_nearest_shape_wins_in_both_orders() {
        for order in [[0, 1], [1, 0]] {
            let mut rays = [ray(DVec3::X * 100.)];
            for index in order {
                trace(
                    DVec3::ZERO,
                    &mut rays,
                    100.,
                    &plane(),
                    &instance([30., 20.][index]),
                    index,
                );
            }
            assert_eq!(rays[0].index, Some(1));
            assert!((rays[0].front - 0.2).abs() < 1e-10);
        }
    }
    #[test]
    fn twist_scale_and_offset_are_in_source_space() {
        let mut prop = instance(10.);
        prop.origin[1] = 50.;
        prop.angles[1] = 90.;
        let mut rays = [ray(DVec3::new(23., 100., 0.))];
        trace(DVec3::ZERO, &mut rays, 103., &plane(), &prop, 3);
        assert!(rays[0].index.is_none());
        prop.scale = 2.;
        trace(DVec3::ZERO, &mut rays, 103., &plane(), &prop, 3);
        assert_eq!(rays[0].index, Some(3));
        assert!((rays[0].front - 0.5).abs() < 1e-10);
    }

    #[test]
    fn both_windings_hit_but_an_off_axis_triangle_does_not() {
        let [a, b, c] = plane().triangles[0];
        let eye = -DVec3::X;
        let dir = DVec3::X * 2.;
        for face in [[a, b, c], [b, a, c]] {
            assert_eq!(intersection(face, eye, dir), Some(0.5));
            assert_eq!(intersection(face, eye + DVec3::Z * 5., dir), None);
        }
    }
    #[test]
    fn only_map_clear_samples_are_tested_and_camera_clocks_must_match() -> Result<()> {
        let scene = Scene {
            frames: Map::from([(
                2,
                Frame {
                    engine: 102,
                    active: vec![instance(20.)],
                    ..Frame::default()
                },
            )]),
            geometry: Map::from([((11, u64::MAX), plane())]),
            models: vec![],
            note: "",
        };
        let mut grid = Footprint::new(crate::viewport::StudyFrame::Inset.viewport());
        grid.observe([
            [1278., 718., 2.54],
            [1290., 718., 2.54],
            [1278., 730., 2.54],
        ]);
        let mut view = Projection {
            camera: Camera {
                tick: 2,
                engine: 101,
                pose: [0.; 6],
            },
            source_size: [2560, 1440],
            inset_rect: [128., 72., 2432., 1368.],
            unbounded_xyxy: None,
            inset_xyxy_in_source: None,
            map_sightlines: Some(grid.measure(|p| {
                let mut hit = Hits::default();
                hit.surface_mask = u32::from(p[0] > 1280.);
                hit
            })),
            breakable_sightlines: None,
            actor_sightlines: None,
            measured_actor_sightlines: None,
            outside_inset: None,
            hold: None,
        };
        assert!(scene.measure(&mut view, &Default::default()).is_err());
        view.camera.engine = 102;
        let before = serde_json::to_value(&view.map_sightlines)?;
        scene.measure(&mut view, &Default::default())?;
        assert_eq!(serde_json::to_value(&view.map_sightlines)?, before);
        let b = view.breakable_sightlines.as_ref().unwrap();
        assert!(b.map_clear_samples > 0 && b.intercepted_samples == b.map_clear_samples);
        assert_eq!(b.remaining_samples, 0);
        assert_eq!(b.intercepted_front_samples, b.map_clear_samples);
        assert!(b.remaining_front_centers_xyxy_in_source.is_none());
        assert_eq!(b.first_hits.len(), 1);
        assert_eq!(b.first_hits[0].entity, 14);
        assert_eq!(b.first_hits[0].samples, b.map_clear_samples);
        assert!(view.map_sightlines.as_ref().unwrap().uncertain_samples > 0);
        Ok(())
    }
}
