use crate::{
    geo::{METERS_PER_UNIT, Map},
    plan,
    replay::motion::Snapshot,
    viewport::Viewport,
};
use anyhow::{Result, ensure};
use glam::{DQuat, DVec2, DVec3};
use serde::{Deserialize, Serialize};

#[path = "cover.rs"]
pub(super) mod cover;
#[path = "sight.rs"]
mod sight;

const SOURCE: [u32; 2] = [2560, 1440];

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Camera {
    pub tick: u32,
    pub engine: u32,
    pub pose: [f64; 6],
}

impl Camera {
    pub fn check(&self, samples: &[Snapshot]) -> Result<()> {
        ensure!(
            samples
                .iter()
                .any(|s| (s.tick, s.net) == (self.tick, self.engine)),
            "No sample matches both camera clocks"
        );
        ensure!(
            self.pose.iter().all(|n| n.abs() <= f64::from(f32::MAX))
                && self.pose[5] == 0.
                && self.pose[3].abs() <= 90.
                && self.pose[4].abs() <= 360.,
            "Expected finite fly camera with zero roll"
        );
        Ok(())
    }
}

struct Pinhole {
    eye: DVec3,
    dir: DVec3,
    right: DVec3,
    down: DVec3,
}

impl Pinhole {
    const CENTER: DVec2 = DVec2::new(SOURCE[0] as f64 * 0.5, SOURCE[1] as f64 * 0.5);
    const FOCAL: f64 = SOURCE[0] as f64 * plan::View::FOCAL_WIDTH_RATIO as f64;

    fn new([x, y, z, pitch, yaw, _]: [f64; 6]) -> Self {
        let (sy, cy) = yaw.to_radians().sin_cos();
        let (sp, cp) = pitch.to_radians().sin_cos();
        let dir = DVec3::new(cp * cy, cp * sy, -sp);
        let right = DVec3::new(sy, -cy, 0.);
        Self {
            eye: DVec3::new(x, y, z),
            dir,
            right,
            down: dir.cross(right),
        }
    }

    fn project(&self, p: DVec3) -> Option<[f64; 3]> {
        let q = p - self.eye;
        let z = q.dot(self.dir);
        if z < 8. || !z.is_finite() || p.abs().max_element() > f64::from(f32::MAX) {
            return None;
        }
        let xy = Self::CENTER + DVec2::new(q.dot(self.right), q.dot(self.down)) * Self::FOCAL / z;
        Some([xy.x, xy.y, z * METERS_PER_UNIT])
    }

    fn sightline(&self, [x, y, depth_m]: [f64; 3]) -> (DVec3, DVec3) {
        let d = (DVec2::new(x, y) - Self::CENTER) / Self::FOCAL;
        let ray = self.dir + self.right * d.x + self.down * d.y;
        (self.eye, self.eye + ray * (depth_m / METERS_PER_UNIT))
    }
}

struct Transform {
    origin: DVec3,
    scale: f64,
    rotation: DQuat,
}

impl Transform {
    fn new(
        origin: Option<[f32; 3]>,
        angles: Option<[f32; 3]>,
        scale: Option<f32>,
        parent: Option<u32>,
        offset: Option<[f32; 3]>,
    ) -> Result<Self, &'static str> {
        if parent != Some(0x00ff_ffff) {
            return Err("unresolved_parent");
        }
        if offset != Some([0.; 3]) {
            return Err("unresolved_root_offset");
        }
        let Some([0., yaw, 0.]) = angles else {
            return Err("unsupported_root_rotation");
        };
        let scale = scale
            .filter(|x| x.is_finite() && *x > 0.)
            .ok_or("invalid_scale")?;
        Ok(Self {
            origin: DVec3::from(origin.ok_or("unknown_origin")?.map(f64::from)),
            scale: f64::from(scale),
            rotation: DQuat::from_rotation_z(f64::from(yaw).to_radians()),
        })
    }

    fn place(&self, v: DVec3) -> DVec3 {
        self.origin + self.rotation * (DVec3::new(v.z, v.x, v.y) * (self.scale / METERS_PER_UNIT))
    }
}

#[derive(Serialize, Debug)]
struct Outside {
    plane: &'static str,
    clearance_units: f64,
    meshes: usize,
}

impl Pinhole {
    fn outside(
        &self,
        actor: &Transform,
        [l, t, r, b]: [f64; 4],
        bounds: impl Iterator<Item = (DVec3, DVec3)>,
    ) -> Option<Outside> {
        let planes = [
            ("behind_camera", self.dir),
            (
                "left",
                self.right + self.dir * ((Self::CENTER.x - l) / Self::FOCAL),
            ),
            (
                "right",
                -self.right + self.dir * ((r - Self::CENTER.x) / Self::FOCAL),
            ),
            (
                "above",
                self.down + self.dir * ((Self::CENTER.y - t) / Self::FOCAL),
            ),
            (
                "below",
                -self.down + self.dir * ((b - Self::CENTER.y) / Self::FOCAL),
            ),
        ]
        .map(|(name, n)| (name, n.normalize()));
        let mut upper = [f64::NEG_INFINITY; 5];
        let mut meshes = 0;
        for (min, max) in bounds {
            if !min.is_finite() || !max.is_finite() || !min.cmple(max).all() {
                return None;
            }
            let center = actor.place((min + max) * 0.5);
            let half = (max - min) * (actor.scale * 0.5 / METERS_PER_UNIT);
            let radii = DVec3::new(half.z, half.x, half.y);
            if !center.is_finite()
                || !radii.is_finite()
                || center.abs().max_element() + radii.length() > f64::from(f32::MAX)
            {
                return None;
            }
            // The farthest corner of this posed box along the inward plane normal.
            for ((_, n), edge) in planes.iter().zip(&mut upper) {
                let local = actor.rotation.conjugate() * *n;
                let maximum = (center - self.eye).dot(*n) + local.abs().dot(radii);
                if !maximum.is_finite() {
                    return None;
                }
                *edge = edge.max(maximum);
            }
            meshes += 1;
        }
        // Keep a full world unit of clearance even at the last mesh.
        planes
            .into_iter()
            .zip(upper)
            .find_map(|((plane, _), distance)| {
                (meshes > 0 && distance < -1.).then_some(Outside {
                    plane,
                    clearance_units: -distance,
                    meshes,
                })
            })
    }
}

#[derive(Default)]
struct Bounds(Option<[f64; 4]>);

impl Bounds {
    fn add(&mut self, p: DVec2) {
        let [l, t, r, b] = self.0.get_or_insert([p.x, p.y, p.x, p.y]);
        *l = l.min(p.x);
        *t = t.min(p.y);
        *r = r.max(p.x);
        *b = b.max(p.y);
    }

    fn clipped_triangle(&mut self, vertices: [DVec2; 3], rect: [f64; 4]) {
        let [l, t, r, b] = rect;
        if vertices
            .iter()
            .all(|p| p.x >= l && p.x <= r && p.y >= t && p.y <= b)
        {
            for p in vertices {
                self.add(p);
            }
            return;
        }
        let mut polygon = [DVec2::ZERO; 7];
        polygon[..3].copy_from_slice(&vertices);
        let mut n = 3;
        for (axis, limit, sign) in [(0, l, 1.), (1, t, 1.), (0, r, -1.), (1, b, -1.)] {
            let input = polygon;
            let mut last = input[n - 1];
            let mut a = sign * (last[axis] - limit);
            let len = n;
            n = 0;
            for &p in &input[..len] {
                let v = sign * (p[axis] - limit);
                if (a < 0. && v > 0.) || (a > 0. && v < 0.) {
                    let mut edge = (p * a - last * v) / (a - v);
                    edge[axis] = limit;
                    polygon[n] = edge;
                    n += 1;
                }
                if v >= 0. {
                    polygon[n] = p;
                    n += 1;
                }
                last = p;
                a = v;
            }
            if n < 3 {
                return;
            }
        }
        if (1..n - 1).any(|i| (polygon[i] - polygon[0]).perp_dot(polygon[i + 1] - polygon[0]) != 0.)
        {
            for &p in &polygon[..n] {
                self.add(p);
            }
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Projection {
    camera: Camera,
    source_size: [u32; 2],
    inset_rect: [f64; 4],
    unbounded_xyxy: Option<[f64; 4]>,
    inset_xyxy_in_source: Option<[f64; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    map_sightlines: Option<sight::Sight>,
    #[serde(skip_serializing_if = "Option::is_none")]
    breakable_sightlines: Option<cover::Coverage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actor_sightlines: Option<sight::ActorSight>,
    #[serde(skip_serializing_if = "Option::is_none")]
    measured_actor_sightlines: Option<sight::ActorSight>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outside_inset: Option<Outside>,
    hold: Option<&'static str>,
}

#[cfg(test)]
fn compare_actors(projections: &mut [&mut Projection], missing: usize) {
    compare_scene(projections, missing, None).unwrap()
}

pub(super) fn compare_scene(
    projections: &mut [&mut Projection],
    missing: usize,
    scene: Option<&cover::Scene>,
) -> Result<()> {
    let peer_count = projections.len().saturating_sub(1) + missing;
    let held_peers = missing
        + projections
            .iter()
            .filter(|p| p.map_sightlines.is_none())
            .count();
    let measured_peers = peer_count.saturating_sub(held_peers);
    let mut depths = sight::ActorDepths::default();
    if measured_peers > 0 {
        for map in projections.iter().filter_map(|p| p.map_sightlines.as_ref()) {
            depths.observe(map);
        }
    }
    for projection in projections {
        if let Some(scene) = scene {
            scene.measure(projection, &depths)?;
        }
        if let Some(map) = &mut projection.map_sightlines {
            let measured = depths.measure(map, measured_peers);
            if held_peers == 0 {
                projection.actor_sightlines = measured;
            } else {
                projection.actor_sightlines = Some(sight::ActorSight::held(peer_count, held_peers));
                projection.measured_actor_sightlines = measured;
            }
        }
    }
    Ok(())
}

struct CameraState<'a> {
    camera: Camera,
    view: Pinhole,
    raw: Bounds,
    inside: Bounds,
    footprint: Option<(&'a Map, sight::Footprint)>,
    failed: bool,
}

pub(crate) struct Views<'a> {
    actor: Transform,
    inset: [f64; 4],
    cameras: Vec<CameraState<'a>>,
}

impl<'a> Views<'a> {
    pub fn new(
        s: &Snapshot,
        cameras: &[Camera],
        map: Option<&'a Map>,
        area: Viewport,
    ) -> Result<Self, &'static str> {
        let actor = Transform::new(
            s.origin,
            s.root_angles,
            s.scale,
            s.parent_handle,
            s.root_bone_offset,
        )?;
        let [x, y] = area.offset;
        let [w, h] = area.size;
        let cameras = cameras
            .iter()
            .map(|&camera| CameraState {
                camera,
                view: Pinhole::new(camera.pose),
                raw: Bounds::default(),
                inside: Bounds::default(),
                footprint: map.map(|m| (m, sight::Footprint::new(area))),
                failed: false,
            })
            .collect();
        Ok(Self {
            actor,
            inset: [x, y, x + w, y + h].map(f64::from),
            cameras,
        })
    }

    pub fn observe(&mut self, points: &[DVec3], indices: &[u32]) -> Result<()> {
        let world: Vec<_> = points.iter().map(|&v| self.actor.place(v)).collect();
        for state in &mut self.cameras {
            if state.failed {
                continue;
            }
            let projected: Vec<_> = world.iter().map(|&v| state.view.project(v)).collect();
            for tri in indices.chunks_exact(3) {
                let [Some(a), Some(b), Some(c)] =
                    [tri[0], tri[1], tri[2]].map(|i| projected[i as usize])
                else {
                    state.failed = true;
                    state.footprint = None;
                    break;
                };
                let vertices = [a, b, c];
                let [a, b, c] = vertices.map(|[x, y, _]| DVec2::new(x, y));
                if (b - a).perp_dot(c - a) == 0. {
                    continue;
                }
                for p in [a, b, c] {
                    state.raw.add(p);
                }
                state.inside.clipped_triangle([a, b, c], self.inset);
                if let Some((_, grid)) = &mut state.footprint {
                    grid.observe(vertices);
                }
            }
        }
        Ok(())
    }

    pub fn finish(self, check: Option<&crate::geo::clip::Measurement>) -> Vec<Projection> {
        self.cameras
            .into_iter()
            .map(|state| {
                let outside_inset = check.filter(|_| state.failed).and_then(|measurement| {
                    state
                        .view
                        .outside(&self.actor, self.inset, measurement.mesh_bounds())
                });
                let map_sightlines = if outside_inset.is_some() {
                    Some(sight::Sight::empty())
                } else {
                    state.footprint.map(|(map, grid)| {
                        grid.measure(|sample| {
                            let (eye, point) = state.view.sightline(sample);
                            map.trace(eye.as_vec3(), point.as_vec3())
                        })
                    })
                };
                Projection {
                    camera: state.camera,
                    source_size: SOURCE,
                    inset_rect: self.inset,
                    unbounded_xyxy: if state.failed { None } else { state.raw.0 },
                    inset_xyxy_in_source: if state.failed { None } else { state.inside.0 },
                    map_sightlines,
                    actor_sightlines: None,
                    measured_actor_sightlines: None,
                    breakable_sightlines: None,
                    hold: if outside_inset.is_some() {
                        Some("no_area_in_inset")
                    } else if state.failed {
                        Some("near_plane_or_invalid_point")
                    } else if state.inside.0.is_none() {
                        Some("no_area_in_inset")
                    } else {
                        None
                    },
                    outside_inset,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::Hits;
    use serde_json::json;

    #[test]
    fn only_a_common_exterior_plane_proves_an_empty_crop() {
        let view = Pinhole::new([0.; 6]);
        let actor = Transform {
            origin: DVec3::ZERO,
            rotation: DQuat::IDENTITY,
            scale: METERS_PER_UNIT,
        };
        let classify = |boxes: &[(DVec3, DVec3)]| {
            view.outside(&actor, [128., 72., 2432., 1368.], boxes.iter().copied())
        };
        let unit = |x, y, z| {
            let center = DVec3::new(x, y, z);
            (center - DVec3::ONE, center + DVec3::ONE)
        };
        let back = unit(0., 0., -4.);
        let left = unit(64., 0., 20.);
        let inside = unit(0., 0., 20.);
        for (box_, plane) in [
            (back, "behind_camera"),
            (left, "left"),
            (unit(-64., 0., 20.), "right"),
            (unit(0., 64., 20.), "above"),
            (unit(0., -64., 20.), "below"),
        ] {
            let proof = classify(&[box_]).unwrap();
            assert_eq!(proof.plane, plane);
            assert!(proof.clearance_units > 1.);
            assert!(classify(&[box_, inside]).is_none());
        }
        assert!(classify(&[left, unit(-64., 0., 20.)]).is_none());
        assert!(classify(&[unit(0., 0., -2.)]).is_none());
        assert!(classify(&[unit(0., 0., 0.)]).is_none());
        assert!(classify(&[unit(0., 0., 6.)]).is_none());
        assert!(classify(&[unit(24., 0., 20.)]).is_none());
        assert!(classify(&[]).is_none());
        assert!(classify(&[back, (DVec3::NAN, DVec3::ONE)]).is_none());
        assert!(classify(&[back, (DVec3::ONE, DVec3::ZERO)]).is_none());
        assert!(classify(&[back, unit(0., 0., -1e39)]).is_none());
        let hit = classify(&[unit(0., 0., -5.), back]).unwrap();
        assert_eq!((hit.meshes, hit.clearance_units), (2, 3.));
    }

    #[test]
    fn a_rotated_scaled_mesh_uses_the_world_corner_nearest_the_inset() {
        let inset = [128., 72., 2432., 1368.];
        let actor = Transform {
            origin: DVec3::new(1., 2., 3.),
            rotation: DQuat::from_rotation_z(std::f64::consts::FRAC_PI_2),
            scale: 2. * METERS_PER_UNIT,
        };
        let view = Pinhole::new([1., 2., 3., 0., 0., 0.]);
        let bounds = (DVec3::new(2., -3., -4.), DVec3::new(8., 3., 4.));
        let p = view.outside(&actor, inset, [bounds].into_iter()).unwrap();
        assert_eq!(p.plane, "behind_camera");
        assert!((p.clearance_units - 4.).abs() < 1e-10);
        let turn = Pinhole::new([1., 2., 3., 0., 180., 0.]);
        assert!(turn.outside(&actor, inset, [bounds].into_iter()).is_none());
    }

    #[test]
    fn reading_a_saved_camera_preserves_the_projection_inputs() -> Result<()> {
        let shot = Camera {
            tick: 9602,
            engine: 9624,
            pose: [501.13848876953125, -127.25, 125., 18., 23., 0.],
        };
        let saved = serde_json::to_vec_pretty(&shot)?;
        let loaded: Camera = serde_json::from_reader(&saved[..])?;
        assert_eq!(loaded.pose, shot.pose);
        Ok(())
    }

    #[test]
    fn oblique_sightline_recovers_the_projected_world_point() {
        for (pose, point) in [
            ([0.; 6], DVec3::new(960., -120., 60.)),
            (
                [-103., 223.5, 121., 24., 137., 0.],
                DVec3::new(-510., 418., 30.),
            ),
        ] {
            let view = Pinhole::new(pose);
            let sample = view.project(point).unwrap();
            let (eye, end) = view.sightline(sample);
            assert_eq!(eye, DVec3::new(pose[0], pose[1], pose[2]));
            assert!(end.distance(point) < 1e-10);
            let planned = plan::recorded_view(pose)
                .project(point.as_vec3(), SOURCE[0], SOURCE[1])
                .unwrap();
            for (measured, reference) in sample.into_iter().zip(planned) {
                assert!((measured - f64::from(reference)).abs() < 0.001);
            }
        }
    }

    #[test]
    fn subpixel_camera_position_and_yaw_survive_projection() {
        let y = 8192_f64.next_up();
        let view = Pinhole::new([0., y, 0., 0., 90.000_000_1, 0.]);
        let sample = view.project(DVec3::new(0., y + 960., 0.)).unwrap();
        assert!(sample[0] > 1280.);
        assert_eq!(view.sightline(sample).0.y, y);
    }

    #[test]
    fn near_plane_keeps_the_boundary_and_rejects_the_world_step_before_it() {
        let view = Pinhole::new([8192., 0., 0., 0., 0., 0.]);
        assert!(view.project(DVec3::new(8200., 0., 0.)).is_some());
        for x in [8200_f64.next_down(), f64::NAN, f64::INFINITY] {
            assert!(view.project(DVec3::new(x, 0., 0.)).is_none());
        }
    }

    #[test]
    fn a_world_step_either_side_of_a_cell_center_changes_coverage() {
        let view = Pinhole::new([0., 8192., 0., 0., 0., 0.]);
        let project = |y, z| view.project(DVec3::new(960., y, z)).unwrap();
        for (edge, expected) in [(8190_f64.next_down(), 0), (8190_f64.next_up(), 1)] {
            let mut grid = sight::Footprint::new(crate::viewport::StudyFrame::Inset.viewport());
            grid.observe([project(edge, -1.), project(edge, -3.), project(8189., -2.)]);
            let sight = grid.measure(|_| Hits::default());
            assert_eq!(sight.covered_samples, expected);
            assert_eq!(
                sight.clear_centers_xyxy_in_source,
                (expected == 1).then_some([1282, 722, 1282, 722])
            );
        }
    }

    fn projection(depths: &[f64], trace: impl FnMut([f64; 3]) -> Hits) -> Projection {
        let mut grid = sight::Footprint::new(crate::viewport::StudyFrame::Inset.viewport());
        let centers = [[130., 74.], [134., 74.], [130., 78.]];
        for ([x, y], &z) in centers.into_iter().zip(depths) {
            grid.observe([
                [x - 2., y - 2., z],
                [x + 2., y - 2., z],
                [x - 2., y + 2., z],
            ]);
        }
        let bounds = (!depths.is_empty()).then_some([128., 72., 136., 80.]);
        Projection {
            camera: Camera {
                tick: 1,
                engine: 1,
                pose: [0.; 6],
            },
            source_size: SOURCE,
            inset_rect: [128., 72., 2432., 1368.],
            unbounded_xyxy: bounds,
            inset_xyxy_in_source: bounds,
            map_sightlines: Some(grid.measure(trace)),
            actor_sightlines: None,
            measured_actor_sightlines: None,
            breakable_sightlines: None,
            hold: depths.is_empty().then_some("no_area_in_inset"),
            outside_inset: None,
        }
    }

    #[test]
    fn only_a_tie_at_the_nearest_depth_counts_in_any_actor_order() {
        let expected = |x, y| {
            json!({
                "peer_count": 2, "held_peers": 0,
                "nearer_actor_samples": 1, "tied_samples": 1, "front_samples": 1,
                "front_centers_xyxy_in_source": [x, y, x, y]
            })
        };
        for shift in 0..3 {
            let mut a = projection(&[2., 2., 2.], |_| Hits::default());
            let mut b = projection(&[1., 2., 4.], |_| Hits::default());
            let mut c = projection(&[2., 3., 5.], |_| Hits::default());
            let mut actors = [&mut a, &mut c, &mut b];
            actors.rotate_left(shift);
            compare_actors(&mut actors, 0);
            assert_eq!(json!(a)["actor_sightlines"], expected(130, 78));
            assert_eq!(json!(b)["actor_sightlines"], expected(130, 74));
            assert!(json!(a).get("measured_actor_sightlines").is_none());
            assert_eq!(
                json!(c)["actor_sightlines"],
                json!({
                    "peer_count": 2, "held_peers": 0,
                    "nearer_actor_samples": 3, "tied_samples": 0, "front_samples": 0,
                    "front_centers_xyxy_in_source": null
                })
            );
        }
    }

    #[test]
    fn a_single_double_precision_depth_step_separates_actors() {
        let mut a = projection(&[2.], |_| Hits::default());
        let mut b = projection(&[2_f64.next_up()], |_| Hits::default());
        compare_actors(&mut [&mut a, &mut b], 0);
        assert_eq!(json!(a)["actor_sightlines"]["front_samples"], 1);
        assert_eq!(json!(b)["actor_sightlines"]["nearer_actor_samples"], 1);
        for actor in [a, b] {
            assert!(json!(actor).get("measured_actor_sightlines").is_none());
        }
    }

    #[test]
    fn only_map_clear_samples_can_hide_a_peer_even_one_float_step_behind() {
        let mut a = projection(&[5.; 3], |[x, y, _]| {
            let mut hit = Hits::default();
            if x == 134. {
                hit.wall = Some(1.);
            } else if y == 74. {
                hit.surface_mask = 8;
            }
            hit
        });
        let mut b = projection(&[f64::from(5_f32.next_up()); 3], |_| Hits::default());
        let map = json!(a)["map_sightlines"].clone();
        assert_eq!(
            map,
            json!({
                "step_px": 4, "covered_samples": 3, "blocked_samples": 1,
                "uncertain_samples": 1, "clear_samples": 1, "surface_mask": 8,
                "clear_centers_xyxy_in_source": [130, 78, 130, 78]
            })
        );
        compare_actors(&mut [&mut a, &mut b], 0);
        assert_eq!(json!(a)["map_sightlines"], map);
        assert_eq!(json!(a)["actor_sightlines"]["front_samples"], 1);
        assert_eq!(
            json!(b)["actor_sightlines"],
            json!({
                "peer_count": 1, "held_peers": 0,
                "nearer_actor_samples": 1, "tied_samples": 0, "front_samples": 2,
                "front_centers_xyxy_in_source": [130, 74, 134, 74]
            })
        );
    }

    #[test]
    fn missing_poses_preserve_ties_and_count_empty_projections_among_measured_peers() {
        let mut a = projection(&[1., 3., 2.], |_| Hits::default());
        let mut b = projection(&[1., 2., 4.], |_| Hits::default());
        let mut empty = projection(&[], |_| unreachable!());
        compare_actors(&mut [&mut a, &mut empty, &mut b], 2);
        for actor in [&a, &b, &empty] {
            assert_eq!(
                json!(actor)["actor_sightlines"],
                json!({
                    "peer_count": 4, "held_peers": 2,
                    "nearer_actor_samples": null, "tied_samples": null,
                    "front_samples": null, "front_centers_xyxy_in_source": null
                })
            );
        }
        for (actor, x, y) in [(&a, 130, 78), (&b, 134, 74)] {
            assert_eq!(
                json!(actor)["measured_actor_sightlines"],
                json!({
                    "peer_count": 2, "held_peers": 0,
                    "nearer_actor_samples": 1, "tied_samples": 1, "front_samples": 1,
                    "front_centers_xyxy_in_source": [x, y, x, y]
                })
            );
        }
        assert_eq!(
            json!(empty)["measured_actor_sightlines"],
            json!({
                "peer_count": 2, "held_peers": 0,
                "nearer_actor_samples": 0, "tied_samples": 0, "front_samples": 0,
                "front_centers_xyxy_in_source": null
            })
        );
    }

    #[test]
    fn off_inset_peers_are_empty_but_failed_or_missing_peers_hold_the_comparison() {
        let mut a = projection(&[2.], |_| Hits::default());
        let mut empty = projection(&[], |_| unreachable!());
        compare_actors(&mut [&mut a, &mut empty], 0);
        assert_eq!(json!(a)["actor_sightlines"]["front_samples"], 1);
        assert_eq!(
            json!(empty)["actor_sightlines"],
            json!({
                "peer_count": 1, "held_peers": 0,
                "nearer_actor_samples": 0, "tied_samples": 0, "front_samples": 0,
                "front_centers_xyxy_in_source": null
            })
        );

        let mut alone = projection(&[2.], |_| Hits::default());
        compare_actors(&mut [&mut alone], 1);
        assert!(json!(alone).get("measured_actor_sightlines").is_none());
        assert_eq!(
            json!(alone)["actor_sightlines"],
            json!({
                "peer_count": 1, "held_peers": 1,
                "nearer_actor_samples": null, "tied_samples": null,
                "front_samples": null, "front_centers_xyxy_in_source": null
            })
        );

        let mut failed = projection(&[], |_| unreachable!());
        failed.map_sightlines = None;
        failed.hold = Some("near_plane_or_invalid_point");
        for missing in 0..=1 {
            let mut a = projection(&[2.], |_| Hits::default());
            let mut b = projection(&[1.], |_| Hits::default());
            compare_actors(&mut [&mut a, &mut b, &mut failed], missing);
            let held = json!({
                "peer_count": 2 + missing, "held_peers": 1 + missing,
                "nearer_actor_samples": null, "tied_samples": null,
                "front_samples": null, "front_centers_xyxy_in_source": null
            });
            assert_eq!(json!(a)["actor_sightlines"], held);
            assert_eq!(json!(b)["actor_sightlines"], held);
            assert!(json!(failed).get("actor_sightlines").is_none());
            assert!(json!(failed).get("measured_actor_sightlines").is_none());
            assert_eq!(
                json!(a)["measured_actor_sightlines"],
                json!({
                    "peer_count": 1, "held_peers": 0,
                    "nearer_actor_samples": 1, "tied_samples": 0, "front_samples": 0,
                    "front_centers_xyxy_in_source": null
                })
            );
            assert_eq!(json!(b)["measured_actor_sightlines"]["front_samples"], 1);
        }
    }

    #[test]
    fn a_single_subject_or_no_map_keeps_the_existing_projection() {
        let mut a = projection(&[2.], |_| Hits::default());
        let before = json!(a);
        compare_actors(&mut [&mut a], 0);
        assert_eq!(json!(a), before);
        assert!(before.get("actor_sightlines").is_none());
        assert!(before.get("measured_actor_sightlines").is_none());

        let mut b = projection(&[1.], |_| Hits::default());
        a.map_sightlines = None;
        b.map_sightlines = None;
        compare_actors(&mut [&mut a, &mut b], 0);
        assert!(json!(a).get("actor_sightlines").is_none());
        assert!(json!(b).get("actor_sightlines").is_none());
        assert!(json!(a).get("measured_actor_sightlines").is_none());
        assert!(json!(b).get("measured_actor_sightlines").is_none());
    }

    #[test]
    fn scale_precedes_rotation_and_translation() {
        let ready = |s, parent, offset| {
            Transform::new(Some([7., 4., 8.]), Some([0., 90., 0.]), s, parent, offset)
        };
        let no_parent = Some(0x00ff_ffff);
        let zero = Some([0.; 3]);
        let m = ready(Some(0.28), no_parent, zero).ok().unwrap();
        let p = m.place(DVec3::new(0.0254, 0.0508, 0.0762));
        assert!(p.distance(DVec3::new(6.72, 4.84, 8.56)) < 1e-6);
        for s in [None, Some(0.), Some(-1.), Some(f32::NAN)] {
            assert!(ready(s, no_parent, zero).is_err());
        }
        assert!(ready(Some(1.), Some(3), zero).is_err());
        assert!(ready(Some(1.), no_parent, Some([0., 1., 0.])).is_err());
    }
    #[test]
    fn clipping_keeps_edges_and_rejects_empty_corners() {
        let clip = |p: [[f64; 2]; 3]| {
            let mut b = Bounds::default();
            b.clipped_triangle(p.map(DVec2::from), [0., 0., 10., 10.]);
            b.0
        };
        assert_eq!(clip([[-5., 3.], [3., -5.], [-5., -5.]]), None);
        assert_eq!(
            clip([[-3., 0.], [3., 6.], [3., 0.]]),
            Some([0., 0., 3., 6.])
        );
        assert_eq!(
            clip([[-1., -1.], [32., -1.], [-1., 32.]]),
            Some([0., 0., 10., 10.])
        );
        assert_eq!(clip([[-1., 0.], [0., 0.], [0., 10.]]), None);
        let r = 1_f64.next_up();
        assert_eq!(clip([[1., 5.], [r, 5.], [1., 15.]]), Some([1., 5., r, 10.]));
        assert_eq!(
            clip([[-1., -1.], [2., 2.], [5., 0.]]),
            Some([0., 0., 5., 2.])
        );
        assert_eq!(
            clip([[5., 0.], [2., 2.], [-1., -1.]]),
            Some([0., 0., 5., 2.])
        );
    }
}
