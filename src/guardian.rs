//! Color evidence on the photographed armor of lane Guardians. No labels.
//! Geometry identifies where to inspect, never which pixels belong to the actor.
use super::{Frame, M, Projected, Vec3, recorded_view};
use crate::{dataset, *};
use image::RgbImage;

const HEIGHTS_M: [f64; 3] = [1.8, 2.7, 3.6];
const DIFFERENCE: i16 = 16;

#[derive(Debug, Serialize)]
struct Patch {
    // Half-open coordinates in the padded square. Never a training box.
    rect: [u32; 4],
    median_red_minus_blue: i16,
}
#[derive(Clone, Copy, PartialEq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum Cue {
    Warm,
    Cool,
    Weak,
    Mixed,
    Unavailable,
}

#[derive(Debug, Serialize)]
pub struct Reading {
    pub id: u32,
    pub size: u32,
    heights_m: [f64; 3],
    patches: [Option<Patch>; 3],
    cue: Cue,
    pub check_color: bool,
}

fn sample(image: &RgbImage, source: [u32; 2], center: [f32; 3]) -> Option<Patch> {
    let [w, h] = source;
    let [x, y, depth] = center;
    let size = image.width();
    if w == 0
        || h == 0
        || image.height() != size
        || !center.iter().all(|v| v.is_finite())
        || depth <= 0.
    {
        return None;
    }
    let (nw, nh, left, top) = dataset::letter(w, h, size);
    let at_x = x * nw as f32 / w as f32;
    let at_y = y * nh as f32 / h as f32;
    // About 50 cm across, including at least one pixel on each side.
    // Require a true three-pixel span and a complete patch in the viewport.
    let radius = (0.25 * nw as f32 * 0.375 / depth).floor();
    if radius < 1.
        || at_x < radius
        || at_x >= nw as f32 - radius
        || at_y < radius
        || at_y >= nh as f32 - radius
    {
        return None;
    }
    let r = radius as u32;
    let (x, y) = (left + at_x as u32, top + at_y as u32);
    let rect = [x - r, y - r, x + r + 1, y + r + 1];
    let mut values = Vec::new();
    for row in rect[1]..rect[3] {
        for col in rect[0]..rect[2] {
            let [red, _, blue] = image.get_pixel(col, row).0;
            values.push(i16::from(red) - i16::from(blue));
        }
    }
    let mid = values.len() / 2;
    let median_red_minus_blue = *values.select_nth_unstable(mid).1;
    Some(Patch {
        rect,
        median_red_minus_blue,
    })
}

fn summarize(patches: &[Option<Patch>; 3]) -> Cue {
    let mut warm = 0;
    let mut cool = 0;
    for patch in patches {
        let Some(p) = patch else {
            return Cue::Unavailable;
        };
        warm += i32::from(p.median_red_minus_blue >= DIFFERENCE);
        cool += i32::from(p.median_red_minus_blue <= -DIFFERENCE);
    }
    match (warm, cool) {
        (2.., 0) => Cue::Warm,
        (0, 2..) => Cue::Cool,
        (1.., 1..) => Cue::Mixed,
        _ => Cue::Weak,
    }
}

fn expected(class: &str) -> Option<Cue> {
    match class {
        "guardian_amber" => Some(Cue::Warm),
        "guardian_sapphire" => Some(Cue::Cool),
        _ => None,
    }
}

// No warning here means only that this check found no conflict. Nearby
// scenery can have the same red-blue balance as the projected armor.
fn warn(expected: Cue, observed: Cue, clear: usize, on_screen: usize) -> bool {
    let full = super::BODY_HEIGHTS.len() * super::BODY_OFFSETS.len();
    observed != expected || clear != full || on_screen != full
}

pub fn inspect(
    path: &Path,
    frame: &Frame,
    pose: [f64; 6],
    points: &[Projected],
) -> Result<Vec<Reading>> {
    let view = recorded_view(pose);
    let mut subjects = vec![];
    for point in points.iter().filter(|p| p.watch) {
        let Some(color) = expected(&point.class) else {
            continue;
        };
        let actor = frame
            .actors
            .iter()
            .find(|a| a.entity == point.id)
            .context("Guardian missing")?;
        subjects.push((point, color, Vec3::from(actor.pos)));
    }
    if subjects.is_empty() {
        return Ok(vec![]);
    }
    let im = image::open(path)?;
    let (w, h) = (im.width(), im.height());
    let mut rows = vec![];
    for size in [320, 640] {
        let image = dataset::training_view(&im, size);
        for &(point, color, pos) in &subjects {
            let patches = HEIGHTS_M.map(|height| {
                let center = view.project(pos + Vec3::Z * (height as f32 * M), w, h)?;
                sample(&image, [w, h], center)
            });
            let cue = summarize(&patches);
            rows.push(Reading {
                id: point.id,
                size,
                heights_m: HEIGHTS_M,
                patches,
                cue,
                check_color: warn(color, cue, point.clear, point.on_screen),
            });
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, Rgb};

    #[test]
    fn color_summary_never_borrows_a_missing_or_mixed_patch() {
        let cue = |values: [i16; 3]| {
            summarize(&values.map(|v| {
                Some(Patch {
                    rect: [0; 4],
                    median_red_minus_blue: v,
                })
            }))
        };
        assert_eq!(cue([16, 16, 0]), Cue::Warm);
        assert_eq!(cue([-16, -16, 15]), Cue::Cool);
        assert_eq!(cue([16, 16, -16]), Cue::Mixed);
        assert_eq!(cue([16, 0, -16]), Cue::Mixed);
        assert_eq!(cue([-100, 0, 15]), Cue::Weak);
        assert_eq!(cue([15, 15, 15]), Cue::Weak);
        let x = || {
            Some(Patch {
                rect: [0; 4],
                median_red_minus_blue: 255,
            })
        };
        assert_eq!(summarize(&[x(), None, x()]), Cue::Unavailable);
    }

    #[test]
    fn median_is_signed_and_tolerates_outliers() {
        let mut im = RgbImage::from_pixel(320, 320, Rgb([21, 30, 51]));
        for (x, y) in [(159, 159), (159, 160), (160, 160), (161, 161)] {
            im.put_pixel(x, y, Rgb([255, 0, 0]));
        }
        let p = sample(&im, [2560, 1440], [1280., 720., 16.]).unwrap();
        assert_eq!(p.rect, [159, 159, 162, 162]);
        assert_eq!(p.median_red_minus_blue, -30);
        im.put_pixel(160, 161, Rgb([255, 0, 0]));
        assert_eq!(
            sample(&im, [2560, 1440], [1280., 720., 16.])
                .unwrap()
                .median_red_minus_blue,
            255
        );
    }

    #[test]
    fn tiny_projections_padding_and_invalid_centers_cannot_support_a_cue() {
        let im = RgbImage::new(320, 320);
        for center in [
            [0., 720., 15.],
            [1280., 0., 15.],
            [1280., 1439., 10.],
            [2559., 720., 10.],
            [1280., 720., 31.],
            [1280., 720., -1.],
            [1280., 720., 0.],
            [f32::NAN, 1., 1.],
            [2., f32::INFINITY, 2.],
            [1., 2., f32::NAN],
        ] {
            assert!(sample(&im, [2560, 1440], center).is_none());
        }
        assert!(sample(&im, [0, 1440], [1., 2., 10.]).is_none());
        let im = RgbImage::new(320, 180);
        assert!(sample(&im, [2560, 1440], [1280., 720., 10.]).is_none());
    }

    #[test]
    fn padded_export_uses_only_photograph_pixels_at_both_sizes() {
        let src = DynamicImage::ImageRgb8(RgbImage::from_pixel(1280, 720, Rgb([136, 30, 33])));
        for (size, rect) in [(320, [158, 158, 163, 163]), (640, [316, 316, 325, 325])] {
            let im = dataset::training_view(&src, size);
            assert_eq!(im.get_pixel(0, 0).0, [114; 3]);
            let p = sample(&im, [1280, 720], [640., 360., 13.]).unwrap();
            assert_eq!(p.rect, rect);
            assert_eq!(p.median_red_minus_blue, 103);
        }
    }

    #[test]
    fn opposite_partial_and_inconclusive_always_warn() {
        for expected in [Cue::Warm, Cue::Cool] {
            for observed in [
                Cue::Warm,
                Cue::Cool,
                Cue::Weak,
                Cue::Mixed,
                Cue::Unavailable,
            ] {
                assert_eq!(warn(expected, observed, 35, 35), expected != observed);
                assert!(warn(expected, observed, 15, 35));
                assert!(warn(expected, observed, 14, 14));
                assert!(warn(expected, observed, 0, 0));
            }
        }
    }

    #[test]
    fn only_lane_guardians_use_the_two_armor_colors() {
        assert_eq!(expected("guardian_amber"), Some(Cue::Warm));
        assert_eq!(expected("guardian_sapphire"), Some(Cue::Cool));
        for other in [
            "base_guardian_amber",
            "guardian",
            "guardian_other",
            "trooper_medic_sapphire",
            "hero_1",
            "shrine_amber",
        ] {
            assert_eq!(expected(other), None);
        }
    }
}
