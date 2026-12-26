use super::ownership::{depth, digest};
use anyhow::{Result, ensure};
use serde::Serialize;

const BLACK: [u8; 8] = 0x3c00_0000_0000_0000_u64.to_le_bytes();

pub(super) struct Backdrop(Vec<(usize, f32)>);
impl Backdrop {
    pub fn new(ranges: &[u8], color: &[u8], width: usize, height: usize) -> Result<Self> {
        let n = width * height;
        ensure!(
            n > 0 && ranges.len() == n * 4 && color.len() == n * 8,
            "Backdrop size"
        );
        let focal = width as f64 * 0.375;
        let mut pixels = vec![];
        for (i, (range, shade)) in ranges
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .zip(color.as_chunks::<8>().0.iter().copied())
            .enumerate()
        {
            if range == [0; 4] {
                ensure!(shade == [0; 8], "Backdrop coverage changed");
                continue;
            }
            let r = f32::from_le_bytes(range);
            ensure!(
                r.is_finite() && r > 0. && shade == BLACK,
                "Invalid core surface"
            );
            let (x, y) = (i % width, i / width);
            let u = (x as f64 + 0.5 - width as f64 / 2.) / focal;
            let v = (y as f64 + 0.5 - height as f64 / 2.) / focal;
            let z = 4. * (u * u + v * v + 1.).sqrt() / f64::from(r);
            ensure!(z > 0. && z <= 1.00001, "Invalid backdrop depth");
            pixels.push((i * 8, z.min(1.) as f32));
        }
        Ok(Self(pixels))
    }
    pub fn resolve(&self, color: &mut [u8], depth: &mut [u8]) -> Result<()> {
        ensure!(
            color.len() == depth.len() && depth.len().is_multiple_of(8),
            "Backdrop and color sizes differ"
        );
        for &(start, foreground) in &self.0 {
            ensure!(start + 8 <= depth.len(), "Backdrop outside frame");
            let surface = &mut depth[start..start + 4];
            let z = f32::from_le_bytes(surface[..].try_into().unwrap());
            ensure!((0.0..=1.0).contains(&z), "Invalid scene depth");
            if foreground > z {
                surface.copy_from_slice(&foreground.to_le_bytes());
                color[start..start + 8].copy_from_slice(&BLACK);
            }
        }
        Ok(())
    }
}

#[derive(Default, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum Snow {
    #[default]
    Inactive,
    Active {
        depth_sha256: String,
        surface_sha256: String,
        stable: bool,
    },
}
impl Snow {
    pub fn observe(&mut self, roof: &[u8], ground: &[u8], top: usize, pixels: usize) -> Result<()> {
        let high = depth(roof, top)?;
        let low = depth(ground, pixels)?;
        let a = digest(bytemuck::cast_slice(&high));
        let b = digest(bytemuck::cast_slice(&low));
        match self {
            Self::Inactive => {
                ensure!(high.iter().any(|&v| v > 0), "Empty snow depth");
                *self = Self::Active {
                    depth_sha256: a,
                    surface_sha256: b,
                    stable: true,
                };
            }
            Self::Active {
                depth_sha256,
                surface_sha256,
                stable,
            } => {
                *stable &= a == *depth_sha256 && b == *surface_sha256;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portals_cannot_cover_closer_geometry_and_ignore_padding() -> Result<()> {
        let plane = Backdrop::new(
            bytemuck::cast_slice(&[0f32, 125., 0.]),
            &[[0; 8], BLACK, [0; 8]].concat(),
            3,
            1,
        )?;
        let mut raw = [[7u8; 8]; 3].concat();
        let data = |z: f32| [z.to_le_bytes(), 8u32.to_le_bytes()].concat().repeat(3);
        let mut near = data(4. / 100.);
        plane.resolve(&mut raw, &mut near)?;
        assert_eq!(near, data(4. / 100.));
        assert_eq!(raw, [7; 24]);
        let mut far = data(4. / 6000.);
        plane.resolve(&mut raw, &mut far)?;
        assert_eq!(&far[8..16], &data(4. / 125.)[..8]);
        assert_eq!(raw, [[7; 8], BLACK, [7; 8]].concat());
        let edge = Backdrop::new(
            bytemuck::cast_slice(&[120.415_95_f32, 0., 0.]),
            &[BLACK, [0; 8], [0; 8]].concat(),
            3,
            1,
        )?;
        let mut empty = vec![0; 24];
        edge.resolve(&mut raw, &mut empty)?;
        assert!((f32::from_le_bytes(empty[..4].try_into()?) - 4. / 90.).abs() < 1e-6);
        for bad in [0., -1., 0.5, f32::INFINITY, f32::NAN] {
            assert!(Backdrop::new(&bad.to_le_bytes(), &BLACK, 1, 1).is_err());
        }
        Ok(())
    }
    #[test]
    fn snow_rejects_empty_or_changed_roof_even_after_restoration() -> Result<()> {
        let mut snow = Snow::Inactive;
        let mut roof = 1u64.to_le_bytes();
        let ground = [0; 8];
        assert!(snow.observe(&ground, &ground, 1, 1).is_err());
        snow.observe(&roof, &ground, 1, 1)?;
        roof[4] = 255;
        snow.observe(&roof, &ground, 1, 1)?;
        assert!(matches!(snow, Snow::Active { stable: true, .. }));
        snow.observe(&roof, &roof, 1, 1)?;
        snow.observe(&roof, &ground, 1, 1)?;
        assert!(matches!(snow, Snow::Active { stable: false, .. }));
        Ok(())
    }
}
