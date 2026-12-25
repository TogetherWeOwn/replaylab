use crate::{geo::Hits, viewport::Viewport};
use glam::{DVec2, DVec3};
use serde::Serialize;
use std::collections::HashMap;

const STEP: u32 = 4;

struct Grid {
    first: [u32; 2],
    size: [u32; 2],
}

pub(super) struct Footprint {
    grid: Grid,
    depth: Vec<f64>,
}

#[derive(Default, Serialize)]
pub(crate) struct Sight {
    pub(crate) step_px: u32,
    pub(crate) covered_samples: u32,
    pub(crate) blocked_samples: u32,
    pub(crate) uncertain_samples: u32,
    pub(crate) clear_samples: u32,
    pub(crate) surface_mask: u32,
    pub(crate) clear_centers_xyxy_in_source: Option<[u32; 4]>,
    #[serde(skip)]
    clear_depths: Vec<([u32; 2], f64)>,
}

#[derive(Default, Serialize)]
pub(super) struct ActorSight {
    peer_count: usize,
    held_peers: usize,
    nearer_actor_samples: Option<u32>,
    tied_samples: Option<u32>,
    front_samples: Option<u32>,
    front_centers_xyxy_in_source: Option<[u32; 4]>,
}

impl ActorSight {
    pub(super) fn held(peer_count: usize, held_peers: usize) -> Self {
        Self {
            peer_count,
            held_peers,
            ..Self::default()
        }
    }
}

struct Nearest {
    depth: f64,
    tied: bool,
}

#[derive(Default)]
pub(super) struct ActorDepths {
    nearest: HashMap<[u32; 2], Nearest>,
}

impl Grid {
    fn new(area: Viewport) -> Self {
        Self {
            first: area.offset.map(|n| n + STEP / 2),
            size: area.size.map(|n| n / STEP),
        }
    }

    fn center(&self, index: u32) -> [u32; 2] {
        [
            self.first[0] + (index % self.size[0]) * STEP,
            self.first[1] + (index / self.size[0]) * STEP,
        ]
    }
}

impl Sight {
    pub(super) fn empty() -> Self {
        Self {
            step_px: STEP,
            ..Self::default()
        }
    }
    pub(super) fn clear_centers<'a>(
        &'a self,
        peers: &'a ActorDepths,
    ) -> impl Iterator<Item = ([f64; 3], bool)> + 'a {
        self.clear_depths.iter().map(move |&([x, y], depth)| {
            let front = peers
                .nearest
                .get(&[x, y])
                .is_none_or(|hit| hit.depth == depth && !hit.tied);
            ([x.into(), y.into(), depth], front)
        })
    }
}

pub(super) fn include(bounds: &mut Option<[u32; 4]>, [x, y]: [u32; 2]) {
    let [l, t, r, b] = bounds.get_or_insert([x, y, x, y]);
    *l = (*l).min(x);
    *t = (*t).min(y);
    *r = (*r).max(x);
    *b = (*b).max(y);
}

impl ActorDepths {
    pub(super) fn observe(&mut self, map: &Sight) {
        for &(point, depth) in &map.clear_depths {
            self.nearest
                .entry(point)
                .and_modify(|front| {
                    if depth < front.depth {
                        *front = Nearest { depth, tied: false };
                    } else if depth == front.depth {
                        front.tied = true;
                    }
                })
                .or_insert(Nearest { depth, tied: false });
        }
    }

    pub(super) fn measure(&self, map: &mut Sight, peer_count: usize) -> Option<ActorSight> {
        let depths = std::mem::take(&mut map.clear_depths);
        if peer_count == 0 {
            return None;
        }
        let mut result = ActorSight {
            peer_count,
            ..ActorSight::default()
        };
        let mut nearer = 0;
        let mut tied = 0;
        for (point, depth) in depths {
            let front = &self.nearest[&point];
            if front.depth < depth {
                nearer += 1;
            } else if front.tied {
                tied += 1;
            } else {
                include(&mut result.front_centers_xyxy_in_source, point);
            }
        }
        result.nearer_actor_samples = Some(nearer);
        result.tied_samples = Some(tied);
        result.front_samples = Some(map.clear_samples - nearer - tied);
        Some(result)
    }
}

impl Footprint {
    pub(super) fn new(area: Viewport) -> Self {
        let grid = Grid::new(area);
        Self {
            depth: vec![0.; (grid.size[0] * grid.size[1]) as usize],
            grid,
        }
    }

    pub(super) fn observe(&mut self, vertices: [[f64; 3]; 3]) {
        let [a, b, c] = vertices.map(|[x, y, _]| DVec2::new(x, y));
        let area = (b - a).perp_dot(c - a);
        if area == 0. {
            return;
        }
        let inv_depth = DVec3::from_array(vertices.map(|v| v[2].recip()));
        let lo = a.min(b).min(c);
        let hi = a.max(b).max(c);
        let span = |axis: usize| {
            let index = |v: f64| (v - f64::from(self.grid.first[axis])) / f64::from(STEP);
            let start = index(lo[axis]).ceil() as u32;
            let end = (index(hi[axis]).floor() + 1.) as u32;
            start..end.min(self.grid.size[axis])
        };
        let columns = span(0);
        if columns.is_empty() {
            return;
        }
        for j in span(1) {
            let y = self.grid.first[1] + j * STEP;
            for i in columns.clone() {
                let x = self.grid.first[0] + i * STEP;
                let p = DVec2::new(x.into(), y.into());
                let [a, b, c] = [a - p, b - p, c - p];
                let w = DVec3::new(b.perp_dot(c), c.perp_dot(a), a.perp_dot(b)) * area.signum();
                if w.min_element() < 0. || w == DVec3::ZERO {
                    continue;
                }
                let depth = w.element_sum() / w.dot(inv_depth);
                let nearest = &mut self.depth[(j * self.grid.size[0] + i) as usize];
                if *nearest == 0. || depth < *nearest {
                    *nearest = depth;
                }
            }
        }
    }

    pub(super) fn measure(&self, mut trace: impl FnMut([f64; 3]) -> Hits) -> Sight {
        let mut sight = Sight::empty();
        for (index, &depth) in self.depth.iter().enumerate() {
            if depth == 0. {
                continue;
            }
            let [x, y] = self.grid.center(index as u32);
            let hit = trace([x.into(), y.into(), depth]);
            sight.covered_samples += 1;
            sight.surface_mask |= hit.surface_mask;
            if hit.wall.is_some() {
                sight.blocked_samples += 1;
            } else if hit.surface_mask != 0 {
                sight.uncertain_samples += 1;
            } else {
                sight.clear_samples += 1;
                sight.clear_depths.push(([x, y], depth));
                include(&mut sight.clear_centers_xyxy_in_source, [x, y]);
            }
        }
        sight
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_edges_follow_the_output_surface() {
        use crate::viewport::StudyFrame;
        let measure = |frame: StudyFrame| {
            let mut grid = Footprint::new(frame.viewport());
            grid.observe([[0., 0., 12.], [7., 0., 12.], [0., 7., 12.]]);
            grid.observe([[2560., 1440., 4.], [2553., 1440., 4.], [2560., 1433., 4.]]);
            let mut map = grid.measure(|_| Hits::default());
            let mut peers = ActorDepths::default();
            peers.observe(&map);
            let actual: Vec<_> = map.clear_centers(&peers).collect();
            let support = peers.measure(&mut map, 1).unwrap();
            assert_eq!(
                map.clear_centers_xyxy_in_source,
                support.front_centers_xyxy_in_source
            );
            actual
        };
        assert_eq!(
            measure(StudyFrame::Native),
            [([2., 2., 12.], true), ([2558., 1438., 4.], true)]
        );
        assert!(measure(StudyFrame::Inset).is_empty());
    }
    #[test]
    fn prop_checks_see_the_same_front_and_ties_as_actor_checks() {
        let mut depths = ActorDepths::default();
        let mut map = Sight {
            clear_samples: 3,
            clear_depths: vec![([130, 74], 1.), ([134, 74], 2.), ([138, 74], 3.)],
            ..Sight::default()
        };
        depths.observe(&map);
        depths.observe(&Sight {
            clear_samples: 3,
            clear_depths: vec![([130, 74], 2.), ([134, 74], 2.), ([138, 74], 1.)],
            ..Sight::default()
        });
        let front = map
            .clear_centers(&depths)
            .map(|(_, front)| front)
            .collect::<Vec<_>>();
        assert_eq!(front, [true, false, false]);
        let result = depths.measure(&mut map, 1).unwrap();
        assert_eq!(result.front_samples, Some(1));
        assert_eq!(result.tied_samples, Some(1));
        assert_eq!(result.nearer_actor_samples, Some(1));
    }

    #[test]
    fn comparisons_release_sparse_depths_even_without_measured_peers() {
        let mut grid = Footprint::new(crate::viewport::StudyFrame::Inset.viewport());
        grid.observe([[128., 72., 3.], [132., 72., 3.], [128., 76., 3.]]);
        for peers in [0, 1] {
            let mut map = grid.measure(|_| Hits::default());
            assert_eq!(map.clear_depths, [([130, 74], 3.)]);
            let mut depths = ActorDepths::default();
            depths.observe(&map);
            let _ = depths.measure(&mut map, peers);
            assert_eq!(map.clear_depths.capacity(), 0);
        }
    }

    #[test]
    fn trace_only_the_nearest_surface_at_each_center_in_either_order() {
        let sloped = [[128., 72., 1.], [128., 80., 4.], [136., 72., 2.]];
        let flat = [[128., 72., 2.], [136., 72., 2.], [128., 80., 2.]];
        for triangles in [[sloped, flat], [flat, sloped]] {
            let mut grid = Footprint::new(crate::viewport::StudyFrame::Inset.viewport());
            for tri in triangles {
                grid.observe(tri);
            }
            let mut rays = Vec::new();
            let sight = grid.measure(|p| {
                rays.push(p);
                Hits::default()
            });
            assert_eq!(sight.covered_samples, 3);
            assert_eq!(rays.len(), 3);
            assert!(rays.contains(&[130., 74., 16. / 11.]));
            assert!(rays.contains(&[134., 74., 2.]));
            assert!(rays.contains(&[130., 78., 2.]));
        }
    }

    #[test]
    fn walls_take_precedence_and_only_clear_centers_set_the_extrema() {
        let mut grid = Footprint::new(crate::viewport::StudyFrame::Inset.viewport());
        grid.observe([[128., 72., 5.], [136., 72., 5.], [128., 80., 5.]]);
        let sight = grid.measure(|[x, y, _]| {
            let mut hit = Hits::default();
            if x == 134. {
                hit.wall = Some(1.);
                hit.surface_mask = 2;
            } else if y == 74. {
                hit.surface_mask = 8;
            }
            hit
        });
        assert_eq!(sight.covered_samples, 3);
        assert_eq!(sight.blocked_samples, 1);
        assert_eq!(sight.uncertain_samples, 1);
        assert_eq!(sight.clear_samples, 1);
        assert_eq!(sight.surface_mask, 10);
        assert_eq!(sight.clear_centers_xyxy_in_source, Some([130, 78, 130, 78]));

        let blocked = grid.measure(|_| {
            let mut hit = Hits::default();
            hit.wall = Some(1.);
            hit
        });
        assert_eq!(blocked.blocked_samples, 3);
        assert_eq!(blocked.clear_centers_xyxy_in_source, None);
    }

    #[test]
    fn no_rays_for_degenerate_offscreen_or_subgrid_triangles() {
        let mut grid = Footprint::new(crate::viewport::StudyFrame::Inset.viewport());
        grid.observe([[130., 74., 1.], [134., 78., 2.], [138., 82., 3.]]);
        grid.observe([[0., 0., 1.], [127., 0., 1.], [127., 400., 1.]]);
        grid.observe([[131., 75., 1.], [133., 75., 1.], [131., 77., 1.]]);
        let sight = grid.measure(|_| panic!("no covered center"));
        assert_eq!(sight.covered_samples, 0);
        assert_eq!(sight.clear_centers_xyxy_in_source, None);
    }

    #[test]
    fn a_subpixel_triangle_keeps_the_center_between_its_edges() {
        let (x, y) = (130_f64, 74_f64);
        let mut grid = Footprint::new(crate::viewport::StudyFrame::Inset.viewport());
        grid.observe([
            [x.next_down(), y.next_down(), 2.],
            [x.next_up(), y.next_down(), 2.],
            [x, y.next_up(), 2.],
        ]);
        let sight = grid.measure(|_| Hits::default());
        assert_eq!(sight.covered_samples, 1);
        assert_eq!(sight.clear_centers_xyxy_in_source, Some([130, 74, 130, 74]));
    }

    #[test]
    fn huge_triangle_is_clipped_to_the_source_inset() {
        let mut grid = Footprint::new(crate::viewport::StudyFrame::Inset.viewport());
        let m = f64::from(f32::MAX);
        grid.observe([[-m, -m, 3.], [m, -m, 3.], [0., m, 3.]]);
        let sight = grid.measure(|[_, _, depth]| {
            assert_eq!(depth, 3.);
            Hits::default()
        });
        assert_eq!(sight.step_px, 4);
        assert_eq!(sight.clear_samples, 576 * 324);
        assert_eq!(
            sight.clear_centers_xyxy_in_source,
            Some([130, 74, 2430, 1366])
        );
    }
}
