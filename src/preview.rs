use crate::*;
use font8x8::{BASIC_FONTS, UnicodeFonts};
use image::{Rgb, RgbImage};
type Rect = [u32; 4];

#[derive(Debug)]
pub struct Label {
    pub cls: usize,
    pub box_yolo: [f64; 4],
}
impl Label {
    pub fn parse(line: &str, classes: usize) -> Result<Self> {
        let mut parts = line.split_whitespace();
        let cls = parts.next().context("missing class")?.parse::<usize>()?;
        ensure!(cls < classes, "YOLO class outside class map");
        let mut v = [0.0_f64; 4];
        for p in &mut v {
            *p = parts.next().context("missing YOLO coordinate")?.parse()?;
            ensure!(
                p.is_finite() && (0.0..=1.0).contains(p),
                "invalid normalized coordinate"
            );
        }
        ensure!(parts.next().is_none(), "extra YOLO fields");
        for i in 0..2 {
            let h = v[i + 2] * 0.5;
            ensure!(
                h > 0.0 && v[i] >= h - 1e-8 && v[i] + h <= 1.0 + 1e-8,
                "out-of-frame YOLO box"
            );
        }
        Ok(Self { cls, box_yolo: v })
    }
    pub(crate) fn rect(&self, w: u32, h: u32) -> Rect {
        let [x, y, b, d] = self.box_yolo;
        let axis = |c: f64, l: f64, m: u32| {
            let a = ((c - l / 2.) * m as f64).round().max(0.) as u32;
            let b = ((c + l / 2.) * m as f64).round() as u32;
            [a.min(m - 1), b.max(a + 1).min(m)]
        };
        let [x1, x2] = axis(x, b, w);
        let [y1, y2] = axis(y, d, h);
        [x1, y1, x2, y2]
    }
}
// Stable even when the class order changes between experiments.
pub fn color(name: &str) -> [u8; 3] {
    // Reserve a palette for classes that pool both teams, independent of hero IDs.
    match name {
        "walker" => return [181, 255, 90],
        "base_sentry" => return [233, 203, 255],
        "summon_bishop" => return [158, 139, 220],
        "summon_familiar" => return [203, 255, 159],
        "summon_leech" => return [213, 91, 157],
        "summon_queen" => return [242, 182, 251],
        "rat" => return [199, 193, 111],
        "summon_skeleton" => return [241, 232, 174],
        "summon_turret" => return [142, 239, 235],
        _ => (),
    }
    // Encode the team in the hue family and the role in the shade. Keep the
    // individual class title as well; color alone is never the identifier.
    if let Some((role, side)) = name.rsplit_once('_')
        && matches!(side, "amber" | "sapphire")
    {
        let i = match role {
            "trooper_ranged" => 0,
            "trooper_medic" => 1,
            "trooper_melee" => 2,
            "guardian" => 3,
            "base_guardian" => 4,
            "walker" => 5,
            "patron" => 6,
            "shrine" => 7,
            "base_sentry" => 8,
            "summon_turret" => 9,
            "summon_skeleton" => 10,
            "summon_leech" => 11,
            "summon_familiar" => 12,
            "summon_bishop" => 13,
            "summon_queen" => 14,
            "summon_rat" => 15,
            _ => 16,
        };
        return if side == "amber" {
            [
                [255, 180, 28],
                [255, 227, 103],
                [248, 103, 42],
                [255, 142, 40],
                [202, 98, 19],
                [235, 67, 47],
                [254, 193, 118],
                [255, 156, 101],
                [212, 165, 33],
                [187, 65, 21],
                [239, 115, 98],
                [232, 188, 82],
                [255, 202, 36],
                [255, 128, 90],
                [206, 91, 67],
                [233, 154, 47],
                [219, 120, 23],
            ][i]
        } else {
            [
                [41, 148, 255],
                [86, 220, 255],
                [109, 96, 255],
                [50, 99, 231],
                [92, 187, 255],
                [124, 162, 255],
                [167, 147, 255],
                [66, 198, 229],
                [39, 134, 208],
                [135, 208, 251],
                [74, 87, 215],
                [37, 122, 247],
                [92, 177, 215],
                [134, 132, 244],
                [151, 183, 255],
                [98, 132, 226],
                [83, 166, 224],
            ][i]
        };
    }
    if name.starts_with("neutral_") {
        let seed = name
            .bytes()
            .fold(0u32, |a, b| a.wrapping_mul(37).wrapping_add(b.into()));
        return [
            42 + (seed % 118) as u8,
            181 + ((seed >> 10) % 75) as u8,
            78 + ((seed >> 18) % 123) as u8,
        ];
    }
    let seed = name
        .strip_prefix("hero_")
        .and_then(|n| n.parse::<u32>().ok())
        .unwrap_or_else(|| {
            name.bytes()
                .fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b.into()))
        });
    let h = ((seed as f64 * 137.507764 + 171.) % 360.) / 60.;
    let v = 246;
    let low = 53;
    let m = (53. + 193. * (1. - (h % 2. - 1.).abs())).round() as u8;
    match h as u32 {
        0 => [v, m, low],
        1 => [m, v, low],
        2 => [low, v, m],
        3 => [low, m, v],
        4 => [m, low, v],
        _ => [v, low, m],
    }
}
fn fill(img: &mut RgbImage, [l, t, r, b]: Rect, c: Rgb<u8>) {
    for y in t..b.min(img.height()) {
        for x in l..r.min(img.width()) {
            img.put_pixel(x, y, c)
        }
    }
}
fn area(a: &Rect, b: &Rect) -> u32 {
    a[2].min(b[2]).saturating_sub(a[0].max(b[0])) * a[3].min(b[3]).saturating_sub(a[1].max(b[1]))
}
fn border(img: &mut RgbImage, [l, t, r, b]: Rect, n: u32, c: Rgb<u8>) {
    for rect in [
        [l, t, r, (t + n).min(b)],
        [l, b.saturating_sub(n).max(t), r, b],
        [l, t, (l + n).min(r), b],
        [r.saturating_sub(n).max(l), t, r, b],
    ] {
        fill(img, rect, c)
    }
}
pub fn draw(mut img: RgbImage, labels: &[Label], names: &[String], titles: &[String]) -> RgbImage {
    let (w, h) = img.dimensions();
    let s = if w >= 600 { 2 } else { 1 };
    let rects: Vec<_> = labels.iter().map(|l| l.rect(w, h)).collect();
    let mut tags = Vec::new();
    for (lbl, &rect) in labels.iter().zip(&rects) {
        let [l, t, r, b] = rect;
        let c = Rgb(color(&names[lbl.cls]));
        border(
            &mut img,
            [l.saturating_sub(1), t.saturating_sub(1), r + 1, b + 1],
            1,
            Rgb([12, 16, 24]),
        );
        border(&mut img, rect, s, c);
    }
    // Lay out the smallest actors first. Prefer a tag touching the box,
    // then open space nearby, then a short leader to the nearest free space.
    let mut order: Vec<_> = labels.iter().zip(&rects).collect();
    order.sort_by_key(|(_, rect)| area(rect, rect));
    let mut layout = Vec::new();
    for (lbl, &[l, t, r, b]) in order {
        let caption = &titles[lbl.cls];
        let scale = if w >= 600 && caption.len() <= 21 {
            2
        } else {
            1
        };
        let cw = 8 * scale;
        let a = (caption.len() as u32 * cw + 6).min(w);
        let d = (cw + 6).min(h);
        let mut best = None;
        let mid = (l + r) / 2;
        for step in 0..=(h / d) {
            for y in [t.saturating_sub((step + 1) * d), b + step * d] {
                for x in [
                    l,
                    mid.saturating_sub(a / 2),
                    r.saturating_sub(a),
                    r + 2,
                    l.saturating_sub(a + 2),
                    0,
                    w - a,
                ] {
                    let (x, y) = (x.min(w - a), y.min(h - d));
                    let cand = [x, y, x + a, y + d];
                    let overlap = tags
                        .iter()
                        .map(|p| u64::from(area(p, &cand)) * 100_000_000)
                        .sum::<u64>()
                        + rects
                            .iter()
                            .map(|p| u64::from(area(p, &cand)) * 1_000_000)
                            .sum::<u64>();
                    let dx = x.saturating_sub(r) + l.saturating_sub(x + a);
                    let dy = y.saturating_sub(b) + t.saturating_sub(y + d);
                    let dist = u64::from(dx * dx + dy * dy);
                    let score = overlap + dist * 16 + u64::from((x + a / 2).abs_diff(mid));
                    if best.is_none_or(|(v, _)| score < v) {
                        best = Some((score, cand));
                    }
                }
            }
            if best.is_some_and(|(score, _)| score < u64::from(16 * ((step + 1) * d).pow(2))) {
                break;
            }
        }
        let (_, rect) = best.unwrap();
        tags.push(rect);
        let [x, y, _, _] = rect;
        let bg = color(&names[lbl.cls]);
        let x1 = mid.clamp(x, x + a - 1);
        let x2 = x1.clamp(l, r - 1);
        let (y1, y2) = if y + d <= t { (y + d, t) } else { (y, b - 1) };
        let n = x1.abs_diff(x2).max(y1.abs_diff(y2));
        if n > 1 {
            for i in 0..n {
                let px = (x1 * (n - i) + x2 * i) / n;
                let py = (y1 * (n - i) + y2 * i) / n;
                if !rects
                    .iter()
                    .any(|q| q[0] <= px && px < q[2] && q[1] <= py && py < q[3])
                {
                    fill(&mut img, [px, py, px + 1, py + 1], Rgb(bg));
                }
            }
        }
        layout.push((caption, rect, bg, scale));
    }
    for (caption, rect, bg, s) in layout {
        let cw = 8 * s;
        let [x, y, _, _] = rect;
        let [red, green, blue] = bg.map(u32::from);
        let fg = if 299 * red + 587 * green + 114 * blue > 145000 {
            Rgb([9, 13, 22])
        } else {
            Rgb([255; 3])
        };
        fill(&mut img, rect, Rgb(bg));
        for (k, c) in caption.chars().enumerate() {
            if let Some(bits) = BASIC_FONTS.get(c) {
                for (j, m) in bits.into_iter().enumerate() {
                    for i in 0..8 {
                        if m & (1 << i) != 0 {
                            let px = x + 3 + cw * k as u32 + s * i;
                            let py = y + 3 + s * j as u32;
                            fill(&mut img, [px, py, px + s, py + s], fg);
                        }
                    }
                }
            }
        }
    }
    img
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn safe_rectangles() {
        for line in [
            "",
            "1 0 0 1 1",
            "0 NaN 0 1 1",
            "0 0 0 0 0",
            "0 1 1 0.1 0.1",
            "0 .5 .5 1 1 extra",
        ] {
            assert!(Label::parse(line, 1).is_err());
        }
        let l = Label::parse("0 0.5 0.5 1 1", 1).unwrap();
        assert_eq!(l.rect(640, 640), [0, 0, 640, 640]);
        let img = draw(
            RgbImage::new(320, 320),
            &[l],
            &["hero_80".into()],
            &["Silver".into()],
        );
        assert_eq!(img.get_pixel(319, 319).0, color("hero_80"));
        assert_ne!(color("hero_80"), color("hero_81"));
        assert_ne!(color("hero_8"), color("summon_turret"));
    }
}
