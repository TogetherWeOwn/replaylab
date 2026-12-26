//! Measure what survives the same quantization and resizing used by the exporter.
use super::{Rendered, checked_surface, display::Display};
use crate::dataset::training_view;
use anyhow::{Context, Result, ensure};
use image::{DynamicImage, RgbImage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Signal {
    changed: u32,
    peak: u8,
    total: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Visibility {
    omitted: String,
    at_320: Signal,
    at_640: Signal,
}

// Count a boundary pixel when its footprint intersects the half-open box.
// The 2560 by 1440 surface has 560 rows of padding on each side before scaling.
fn footprint([l, t, r, b]: [u32; 4], size: u32) -> [u32; 4] {
    let step = 2560 / size;
    [
        l / step,
        (t + 560) / step,
        r.div_ceil(step),
        (b + 560).div_ceil(step),
    ]
}

impl Signal {
    fn compare(full: &RgbImage, missing: &RgbImage, bbox: [u32; 4]) -> Self {
        let [l, t, r, b] = footprint(bbox, full.width());
        let mut result = Self::default();
        for y in t..b {
            for x in l..r {
                let one = full.get_pixel(x, y);
                let two = missing.get_pixel(x, y);
                let d = (0..3)
                    .map(|k| one[k].abs_diff(two[k]))
                    .max()
                    .unwrap_or_default();
                result.changed += u32::from(d > 0);
                result.peak = result.peak.max(d);
                result.total += u64::from(d);
            }
        }
        result
    }

    fn valid(&self, bbox: [u32; 4], size: u32) -> bool {
        let [l, t, r, b] = footprint(bbox, size);
        let n = u64::from(self.changed);
        let peak = u64::from(self.peak);
        peak > 0
            && n > 0
            && self.changed <= (r - l) * (b - t)
            && (peak + n - 1..=peak * n).contains(&self.total)
    }
}

impl Visibility {
    pub(crate) fn verify(&self, bbox: [u32; 4], pass: &Rendered, i: usize) -> Result<()> {
        ensure!(
            pass.omission_colors.get(i) == Some(&self.omitted)
                && self.omitted != pass.color
                && self.at_320.valid(bbox, 320)
                && self.at_640.valid(bbox, 640),
            "No verified training-size response for instance {}",
            i + 1
        );
        Ok(())
    }
}

pub(super) fn measure(
    base: &Path,
    frame: &mut Value,
    pass: &Rendered,
    display: &Display,
) -> Result<()> {
    let holds = frame["holds"].as_array().context("Missing holds")?;
    if !holds.is_empty() {
        return Ok(());
    }
    let views = |path: &Path, digest: &str| -> Result<_> {
        let bytes = checked_surface(path, digest)?;
        let (rgb, bad) = display.raster(&bytes, 2560, 1440)?;
        ensure!(bad == 0, "Invalid individual omission");
        let raw = DynamicImage::ImageRgb8(rgb);
        Ok([320, 640].map(|size| training_view(&raw, size)))
    };
    let full = views(&base.with_extension("hdr"), &pass.color)?;
    let actors = frame["actors"].as_array_mut().context("Missing actors")?;
    ensure!(
        actors.len() == pass.omission_colors.len(),
        "Missing individual passes"
    );
    let mut disappeared = false;
    for (i, (actor, digest)) in actors.iter_mut().zip(&pass.omission_colors).enumerate() {
        let Some(bbox) = serde_json::from_value::<Option<[u32; 4]>>(actor["xyxy"].clone())? else {
            continue;
        };
        let path = base.with_extension(format!("without-{}.hdr", i + 1));
        let [at_320, at_640] = if *digest == pass.color {
            [Signal::default(), Signal::default()]
        } else {
            let removed = views(&path, digest)?;
            std::array::from_fn(|j| Signal::compare(&full[j], &removed[j], bbox))
        };
        let proof = Visibility {
            omitted: digest.clone(),
            at_320,
            at_640,
        };
        disappeared |= proof.at_320.changed == 0 || proof.at_640.changed == 0;
        actor["visibility"] = json!(proof);
    }
    if disappeared {
        frame["holds"] = json!(["absent_at_training_size"]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn count_only_the_intersecting_pixels_after_letterboxing() {
        for size in [320u32, 640] {
            let step = 2560 / size;
            let top = 560 / step;
            let rect = [2560 - step - 1, 0, 2560, step + 1];
            let background = RgbImage::new(size, size);
            let mut shown = background.clone();
            for (x, y) in [(size - 1, top - 1), (size - 3, top), (size - 1, top + 2)] {
                shown.put_pixel(x, y, Rgb([255; 3]));
            }
            assert_eq!(Signal::compare(&shown, &background, rect).changed, 0);
            shown.put_pixel(size - 2, top, Rgb([1, 0, 0]));
            shown.put_pixel(size - 1, top + 1, Rgb([9, 172, 3]));
            let response = Signal::compare(&shown, &background, rect);
            assert_eq!(
                (response.changed, response.peak, response.total),
                (2, 172, 173)
            );
            assert!(response.valid(rect, size));
        }
    }

    #[test]
    fn downsampling_can_erase_a_real_native_difference() {
        let original = RgbImage::from_pixel(2560, 1440, Rgb([55; 3]));
        let mut shown = original.clone();
        let rect = [1200, 1100, 1208, 1108];
        shown.put_pixel(1200, 1100, Rgb([56, 55, 55]));
        shown.put_pixel(1207, 1107, Rgb([55, 54, 55]));
        let full = DynamicImage::ImageRgb8(shown);
        let hidden = DynamicImage::ImageRgb8(original);
        for size in [320u32, 640] {
            let evidence = Signal::compare(
                &training_view(&full, size),
                &training_view(&hidden, size),
                rect,
            );
            assert_eq!(evidence.changed, 0);
            assert!(!evidence.valid(rect, size));
        }
    }
}
