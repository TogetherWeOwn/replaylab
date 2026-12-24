//! Keep the original frame and coordinates as evidence. Crop before resizing,
//! and remap only boxes entirely inside the reviewed area.
use crate::*;
use image::DynamicImage;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HudView {
    #[default]
    Unconfirmed,
    FullClear,
    InsetClear,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StudyFrame {
    #[default]
    Inset,
    Native,
}

impl StudyFrame {
    pub fn is_inset(&self) -> bool {
        *self == Self::Inset
    }

    pub fn viewport(self) -> Viewport {
        const SOURCE: [u32; 2] = [2560, 1440];
        match self {
            Self::Inset => HudView::InsetClear
                .viewport(SOURCE)
                .expect("fixed replay inset"),
            Self::Native => Viewport::full(SOURCE),
        }
    }
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Viewport {
    pub source: [u32; 2],
    pub offset: [u32; 2],
    pub size: [u32; 2],
}

impl HudView {
    pub fn viewport(self, source: [u32; 2]) -> Result<Viewport> {
        if self == Self::InsetClear {
            ensure!(
                source == [2560, 1440],
                "Unknown capture layout for inset review"
            );
            return Ok(Viewport {
                source,
                offset: [128, 72],
                size: [2304, 1296],
            });
        }
        Ok(Viewport::full(source))
    }
}

impl Viewport {
    pub fn full(source: [u32; 2]) -> Self {
        Self {
            source,
            offset: [0; 2],
            size: source,
        }
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let [left, top] = self.offset;
        (left as f32..(left + self.size[0]) as f32).contains(&x)
            && (top as f32..(top + self.size[1]) as f32).contains(&y)
    }
    pub fn crop(&self, image: DynamicImage) -> DynamicImage {
        let [x, y] = self.offset;
        if x == 0 && y == 0 {
            return image;
        }
        image.crop_imm(x, y, self.size[0], self.size[1])
    }
    pub fn translate(&self, [l, t, r, b]: [u32; 4]) -> Option<[u32; 4]> {
        let [x, y] = self.offset;
        (x <= l && y <= t && l < r && t < b && r <= x + self.size[0] && b <= y + self.size[1])
            .then(|| [l - x, t - y, r - x, b - y])
    }
}

pub(crate) fn previews(dir: &Path, image: image::RgbImage) -> Result<()> {
    let v = HudView::InsetClear.viewport([image.width(), image.height()])?;
    let inset = v.crop(DynamicImage::ImageRgb8(image));
    for size in [320, 640] {
        dataset::training_view(&inset, size).save(dir.join(format!("inset-{size}.png")))?;
    }
    Ok(())
}

#[test]
fn the_inset_preserves_edges_and_holds_clipped_boxes() -> Result<()> {
    assert!(HudView::InsetClear.viewport([1280, 720]).is_err());
    let v = HudView::InsetClear.viewport([2560, 1440])?;
    assert!(v.contains(128., 72.));
    assert!(v.contains(2431.99, 1367.99));
    for (x, y) in [
        (127.99, 720.),
        (2432., 720.),
        (1280., 71.99),
        (1280., 1368.),
        (f32::NAN, 720.),
    ] {
        assert!(!v.contains(x, y));
    }
    assert_eq!(v.translate([128, 72, 2432, 1368]), Some([0, 0, 2304, 1296]));
    for b in [
        [127, 72, 2432, 1368],
        [128, 71, 2432, 1368],
        [128, 72, 2433, 1368],
        [128, 72, 2432, 1369],
        [643, 924, 1019, 1397],
        [0, 0, 60, 30],
    ] {
        assert_eq!(v.translate(b), None);
    }
    let mut image = image::RgbImage::new(2560, 1440);
    for (x, y) in [(0, 0), (127, 72), (2432, 1367), (2305, 1368)] {
        image.put_pixel(x, y, image::Rgb([255; 3]));
    }
    image.put_pixel(128, 72, image::Rgb([19; 3]));
    image.put_pixel(2431, 1367, image::Rgb([17; 3]));
    let inset = v.crop(DynamicImage::ImageRgb8(image)).into_rgb8();
    assert_eq!(inset.dimensions(), (2304, 1296));
    assert_eq!(inset.get_pixel(0, 0).0, [19; 3]);
    assert_eq!(inset.get_pixel(2303, 1295).0, [17; 3]);
    assert!(inset.pixels().all(|p| p[0] < 20));
    Ok(())
}
