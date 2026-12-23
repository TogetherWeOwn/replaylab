use crate::{geo::Map, plan, replay::motion::Snapshot, viewport::HudView};
use anyhow::{Result, ensure};
use glam::{DQuat, DVec3, Vec2};
use serde::{Deserialize, Serialize};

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
            self.pose.iter().all(|n| (*n as f32).is_finite())
                && self.pose[5] == 0.
                && self.pose[3].abs() <= 90.
                && self.pose[4].abs() <= 360.,
            "Expected finite fly camera with zero roll"
        );
        Ok(())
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
        self.origin + self.rotation * (DVec3::new(v.z, v.x, v.y) * (self.scale / 0.0254))
    }
}

#[derive(Default)]
struct Bounds(Option<[f32; 4]>);

impl Bounds {
    fn add(&mut self, p: Vec2) {
        let [l, t, r, b] = self.0.get_or_insert([p.x, p.y, p.x, p.y]);
        *l = l.min(p.x);
        *t = t.min(p.y);
        *r = r.max(p.x);
        *b = b.max(p.y);
    }

    fn clipped_triangle(&mut self, vertices: [Vec2; 3], rect: [f32; 4]) {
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
        let mut polygon = [Vec2::ZERO; 7];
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
                    let mut edge = last.lerp(p, a / (a - v));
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
    inset_rect: [f32; 4],
    unbounded_xyxy: Option<[f32; 4]>,
    inset_xyxy_in_source: Option<[f32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    map_sightlines: Option<sight::Sight>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actor_sightlines: Option<sight::ActorSight>,
    hold: Option<&'static str>,
}

pub(super) fn compare_actors(projections: &mut [&mut Projection], missing: usize) {
    let peer_count = projections.len().saturating_sub(1) + missing;
    let held_peers = missing
        + projections
            .iter()
            .filter(|p| p.map_sightlines.is_none())
            .count();
    let mut depths = sight::ActorDepths::default();
    if peer_count > 0 && held_peers == 0 {
        for map in projections.iter().filter_map(|p| p.map_sightlines.as_ref()) {
            depths.observe(map);
        }
    }
    for projection in projections {
        if let Some(map) = &mut projection.map_sightlines {
            projection.actor_sightlines = depths.measure(map, peer_count, held_peers);
        }
    }
}

struct CameraState<'a> {
    camera: Camera,
    view: plan::View,
    raw: Bounds,
    inside: Bounds,
    footprint: Option<(&'a Map, sight::Footprint)>,
    failed: bool,
}

pub(crate) struct Views<'a> {
    actor: Transform,
    inset: [f32; 4],
    cameras: Vec<CameraState<'a>>,
}

impl<'a> Views<'a> {
    pub fn new(
        s: &Snapshot,
        cameras: &[Camera],
        map: Option<&'a Map>,
    ) -> Result<Self, &'static str> {
        let actor = Transform::new(
            s.origin,
            s.root_angles,
            s.scale,
            s.parent_handle,
            s.root_bone_offset,
        )?;
        let area = HudView::InsetClear
            .viewport(SOURCE)
            .map_err(|_| "unknown_inset")?;
        let [x, y] = area.offset;
        let [w, h] = area.size;
        let cameras = cameras
            .iter()
            .map(|&camera| CameraState {
                camera,
                view: plan::recorded_view(camera.pose),
                raw: Bounds::default(),
                inside: Bounds::default(),
                footprint: map.map(|m| (m, sight::Footprint::new())),
                failed: false,
            })
            .collect();
        Ok(Self {
            actor,
            inset: [x, y, x + w, y + h].map(|n| n as f32),
            cameras,
        })
    }

    pub fn observe(&mut self, points: &[DVec3], indices: &[u32]) -> Result<()> {
        let world: Vec<_> = points
            .iter()
            .map(|&v| self.actor.place(v).as_vec3())
            .collect();
        for state in &mut self.cameras {
            if state.failed {
                continue;
            }
            let projected: Vec<_> = world
                .iter()
                .map(|&v| {
                    state
                        .view
                        .project(v, SOURCE[0], SOURCE[1])
                        .filter(|p| p.iter().all(|n| n.is_finite()))
                })
                .collect();
            for tri in indices.chunks_exact(3) {
                let [Some(a), Some(b), Some(c)] =
                    [tri[0], tri[1], tri[2]].map(|i| projected[i as usize])
                else {
                    state.failed = true;
                    state.footprint = None;
                    break;
                };
                let vertices = [a, b, c];
                let [a, b, c] = vertices.map(|[x, y, _]| Vec2::new(x, y));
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

    pub fn finish(self) -> Vec<Projection> {
        self.cameras
            .into_iter()
            .map(|state| Projection {
                camera: state.camera,
                source_size: SOURCE,
                inset_rect: self.inset,
                unbounded_xyxy: if state.failed { None } else { state.raw.0 },
                inset_xyxy_in_source: if state.failed { None } else { state.inside.0 },
                map_sightlines: state.footprint.map(|(map, grid)| {
                    grid.measure(|sample| {
                        let (eye, point) = state.view.sightline(sample, SOURCE[0], SOURCE[1]);
                        map.trace(eye, point)
                    })
                }),
                actor_sightlines: None,
                hold: if state.failed {
                    Some("near_plane_or_invalid_point")
                } else if state.inside.0.is_none() {
                    Some("no_area_in_inset")
                } else {
                    None
                },
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::Hits;
    use serde_json::json;

    fn projection(depths: &[f32], trace: impl FnMut([f32; 3]) -> Hits) -> Projection {
        let mut grid = sight::Footprint::new();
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
            hold: depths.is_empty().then_some("no_area_in_inset"),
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
        let mut b = projection(&[5_f32.next_up(); 3], |_| Hits::default());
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
        }
    }

    #[test]
    fn a_single_subject_or_no_map_keeps_the_existing_projection() {
        let mut a = projection(&[2.], |_| Hits::default());
        let before = json!(a);
        compare_actors(&mut [&mut a], 0);
        assert_eq!(json!(a), before);
        assert!(before.get("actor_sightlines").is_none());

        let mut b = projection(&[1.], |_| Hits::default());
        a.map_sightlines = None;
        b.map_sightlines = None;
        compare_actors(&mut [&mut a, &mut b], 0);
        assert!(json!(a).get("actor_sightlines").is_none());
        assert!(json!(b).get("actor_sightlines").is_none());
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
        let clip = |p: [[f32; 2]; 3]| {
            let mut b = Bounds::default();
            b.clipped_triangle(p.map(Vec2::from), [0., 0., 10., 10.]);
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
        assert_eq!(
            clip([[-1., -1.], [2., 2.], [5., 0.]]),
            Some([0., 0., 5., 2.])
        );
    }
}
