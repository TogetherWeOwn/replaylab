//! Source-pixel diagnostics for an existing offline orb study. No labels.
//! Count nearby patches too. A bright effect can spill beyond the subject.
use anyhow::{Result, ensure};
use image::{ImageFormat, ImageReader, RgbImage};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::Cursor;
use std::path::Path;

const SIDES: [[i32; 2]; 4] = [[120, 0], [-120, 0], [0, 120], [0, -120]];
const RADIUS: i32 = 40;
const INNER: i32 = 24;
const STRIDE: usize = 2;

#[derive(Default, Serialize, Debug, PartialEq, Eq)]
struct Patch {
    at: [i32; 2],
    count: u32,
    rgb_sum: [u32; 3],
    teal: u32,
    dim: u32,
}

fn sample(image: &RgbImage, [x, y]: [i32; 2], radius: i32) -> Option<Patch> {
    let (width, height) = image.dimensions();
    if x < radius || y < radius || x + radius >= width as i32 || y + radius >= height as i32 {
        return None;
    }
    let mut result = Patch {
        at: [x, y],
        ..Patch::default()
    };
    for dy in (-radius..=radius).step_by(STRIDE) {
        for dx in (-radius..=radius).step_by(STRIDE) {
            if dx * dx + dy * dy > radius * radius {
                continue;
            }
            let rgb = image.get_pixel((x + dx) as u32, (y + dy) as u32).0;
            let [r, g, b] = rgb;
            for (s, v) in result.rgb_sum.iter_mut().zip(rgb) {
                *s += u32::from(v);
            }
            result.count += 1;
            result.teal += u32::from(g >= 160 && b >= 128 && g.saturating_sub(r) >= 55);
            result.dim += u32::from(r.max(g).max(b) < 48);
        }
    }
    Some(result)
}

#[derive(Serialize, Debug)]
pub(super) struct Reading {
    at: [i32; 2],
    core: Option<Patch>,
    disk: Option<Patch>,
    nearby: [Option<Patch>; 4],
}

fn point(image: &RgbImage, xy: Option<[f32; 2]>) -> Option<Reading> {
    let [u, v] = xy?;
    let (width, height) = image.dimensions();
    if !(0.0..width as f32).contains(&u) || !(0.0..height as f32).contains(&v) {
        return None;
    }
    let at = [u.round() as i32, v.round() as i32];
    let [x, y] = at;
    if x >= width as i32 || y >= height as i32 {
        return None;
    }
    Some(Reading {
        at,
        core: sample(image, at, INNER),
        disk: sample(image, at, RADIUS),
        nearby: SIDES.map(|[dx, dy]| sample(image, [x + dx, y + dy], RADIUS)),
    })
}

pub(super) fn measure(
    path: &Path,
    expected: &str,
    track: &[Option<[f32; 2]>],
) -> Result<Vec<Option<Reading>>> {
    let bytes = std::fs::read(path)?;
    ensure!(
        format!("{:x}", Sha256::digest(&bytes)) == expected,
        "Orb capture changed"
    );
    let dims = ImageReader::with_format(Cursor::new(&bytes), ImageFormat::Png).into_dimensions()?;
    ensure!(dims == (2560, 1440), "Expected original 2560 by 1440 PNG");
    let image = image::load_from_memory_with_format(&bytes, ImageFormat::Png)?.into_rgb8();
    Ok(track.iter().map(|&xy| point(&image, xy)).collect())
}

pub(super) fn method() -> serde_json::Value {
    serde_json::json!({
        "method":"orb-rgb-v1",
        "core_radius":INNER,
        "disk_radius":RADIUS,
        "nearby_radius":RADIUS,
        "nearby_offsets":SIDES,
        "stride":STRIDE,
        "teal":"G >= 160, B >= 128, G - R >= 55",
        "dim":"max(R, G, B) < 48",
        "note":"One reading per tick offset. Center rounded to nearest source pixel. Unavailable projections and incomplete patches are null. Nearby patches may include effects or other objects. No test of visibility, attackability or team."
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;
    #[test]
    fn exact_colour_boundaries_are_inclusive_except_for_dim() {
        for (c, teal, dim) in [
            ([105, 160, 128], 1, 0),
            ([106, 160, 128], 0, 0),
            ([0, 159, 255], 0, 0),
            ([0, 255, 127], 0, 0),
            ([255, 160, 255], 0, 0),
            ([47, 47, 47], 0, 1),
            ([0, 0, 48], 0, 0),
        ] {
            let frame = RgbImage::from_pixel(81, 81, Rgb(c));
            let hit = sample(&frame, [40, 40], 40).unwrap();
            assert_eq!(hit.count, 1257);
            assert_eq!(hit.teal, teal * hit.count);
            assert_eq!(hit.dim, dim * hit.count);
            assert_eq!(hit.rgb_sum, c.map(|v| u32::from(v) * hit.count));
        }
    }

    #[test]
    fn separate_center_from_bleed_and_skip_partial_patches() {
        let mut frame = RgbImage::new(360, 360);
        frame.put_pixel(300, 180, Rgb([10, 200, 190]));
        let m = point(&frame, Some([179.5, 180.49])).unwrap();
        assert_eq!(m.at, [180, 180]);
        assert_eq!(m.disk.unwrap().dim, 1257);
        assert_eq!(m.core.unwrap().count, 441);
        assert_eq!(m.nearby.map(|p| p.unwrap().teal), [1, 0, 0, 0]);
        let x = point(&frame, Some([25., 200.])).unwrap();
        assert!(x.core.is_some() && x.disk.is_none() && x.nearby[1].is_none());
        assert!(point(&frame, None).is_none());
        for pos in [[f32::NAN, 0.], [359.8, 100.], [-0.1, 50.], [180., 360.]] {
            assert!(point(&frame, Some(pos)).is_none());
        }
    }

    #[test]
    fn exact_pixels_come_from_the_confirmed_original() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = dir.path().join("frame.png");
        RgbImage::new(80, 80).save(&p)?;
        let sha = || -> Result<String> { Ok(format!("{:x}", Sha256::digest(std::fs::read(&p)?))) };
        let old = sha()?;
        let centers = [None, Some([90., 90.])];
        assert!(
            measure(&p, &old, &centers)
                .unwrap_err()
                .to_string()
                .contains("2560")
        );
        RgbImage::new(2560, 1440).save(&p)?;
        assert!(
            measure(&p, &old, &centers)
                .unwrap_err()
                .to_string()
                .contains("changed")
        );
        let values = measure(&p, &sha()?, &centers)?;
        assert!(values[0].is_none());
        assert_eq!(values[1].as_ref().unwrap().disk.as_ref().unwrap().dim, 1257);
        Ok(())
    }
}
