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
    hold: Option<&'static str>,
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
