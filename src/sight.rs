use crate::{geo::Hits, viewport::HudView};
use glam::DVec3;
use serde::Serialize;

const STEP: u32 = 4;

pub(super) struct Footprint {
    first: [u32; 2],
    size: [u32; 2],
    depth: Vec<f32>,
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
}

impl Footprint {
    pub(super) fn new() -> Self {
        let inset = HudView::InsetClear
            .viewport(super::SOURCE)
            .expect("fixed replay inset");
        let size = inset.size.map(|n| n / STEP);
        Self {
            first: inset.offset.map(|n| n + STEP / 2),
            size,
            depth: vec![0.; (size[0] * size[1]) as usize],
        }
    }

    pub(super) fn observe(&mut self, vertices: [[f32; 3]; 3]) {
        let [a, b, c] = vertices.map(|[x, y, _]| DVec3::new(x.into(), y.into(), 1.));
        let edges = [b.cross(c), c.cross(a), a.cross(b)];
        let area = edges[0].dot(a);
        if area == 0. {
            return;
        }
        let edges = edges.map(|e| e * area.signum());
        let inv_depth = DVec3::from_array(vertices.map(|v| f64::from(v[2]).recip()));
        let lo = a.min(b).min(c);
        let hi = a.max(b).max(c);
        let span = |axis: usize| {
            let index = |v: f64| (v - f64::from(self.first[axis])) / f64::from(STEP);
            let start = index(lo[axis]).ceil() as u32;
            let end = (index(hi[axis]).floor() + 1.) as u32;
            start..end.min(self.size[axis])
        };
        let columns = span(0);
        if columns.is_empty() {
            return;
        }
        for j in span(1) {
            let y = self.first[1] + j * STEP;
            for i in columns.clone() {
                let x = self.first[0] + i * STEP;
                let p = DVec3::new(x.into(), y.into(), 1.);
                let w = DVec3::from_array(edges.map(|e| e.dot(p)));
                if w.min_element() < 0. || w == DVec3::ZERO {
                    continue;
                }
                let depth = (w.element_sum() / w.dot(inv_depth)) as f32;
                let nearest = &mut self.depth[(j * self.size[0] + i) as usize];
                if *nearest == 0. || depth < *nearest {
                    *nearest = depth;
                }
            }
        }
    }

    pub(super) fn measure(&self, mut trace: impl FnMut([f32; 3]) -> Hits) -> Sight {
        let mut sight = Sight {
            step_px: STEP,
            ..Sight::default()
        };
        for (index, &depth) in self.depth.iter().enumerate() {
            if depth == 0. {
                continue;
            }
            let x = self.first[0] + (index as u32 % self.size[0]) * STEP;
            let y = self.first[1] + (index as u32 / self.size[0]) * STEP;
            let hit = trace([x as f32, y as f32, depth]);
            sight.covered_samples += 1;
            sight.surface_mask |= hit.surface_mask;
            if hit.wall.is_some() {
                sight.blocked_samples += 1;
            } else if hit.surface_mask != 0 {
                sight.uncertain_samples += 1;
            } else {
                sight.clear_samples += 1;
                let [l, t, r, b] = sight
                    .clear_centers_xyxy_in_source
                    .get_or_insert([x, y, x, y]);
                *l = (*l).min(x);
                *t = (*t).min(y);
                *r = (*r).max(x);
                *b = (*b).max(y);
            }
        }
        sight
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_only_the_nearest_surface_at_each_center_in_either_order() {
        let sloped = [[128., 72., 1.], [128., 80., 4.], [136., 72., 2.]];
        let flat = [[128., 72., 2.], [136., 72., 2.], [128., 80., 2.]];
        for triangles in [[sloped, flat], [flat, sloped]] {
            let mut grid = Footprint::new();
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
        let mut grid = Footprint::new();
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
        let mut grid = Footprint::new();
        grid.observe([[130., 74., 1.], [134., 78., 2.], [138., 82., 3.]]);
        grid.observe([[0., 0., 1.], [127., 0., 1.], [127., 400., 1.]]);
        grid.observe([[131., 75., 1.], [133., 75., 1.], [131., 77., 1.]]);
        let sight = grid.measure(|_| panic!("no covered center"));
        assert_eq!(sight.covered_samples, 0);
        assert_eq!(sight.clear_centers_xyxy_in_source, None);
    }

    #[test]
    fn huge_triangle_is_clipped_to_the_source_inset() {
        let mut grid = Footprint::new();
        let m = f32::MAX;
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
