use image::{
    GenericImageView, Rgb, RgbImage,
    imageops::{FilterType, replace},
};

pub(crate) fn letter(w: u32, h: u32, size: u32) -> (u32, u32, u32, u32) {
    let scale = size as f64 / w.max(h) as f64;
    let nw = ((w as f64 * scale).round() as u32).max(1);
    let nh = ((h as f64 * scale).round() as u32).max(1);
    (nw, nh, (size - nw) / 2, (size - nh) / 2)
}
// Review diagnostics and export must see exactly the same resized pixels.
pub(crate) fn training_view(im: &image::DynamicImage, size: u32) -> RgbImage {
    let (w, h) = im.dimensions();
    let (nw, nh, x, y) = letter(w, h, size);
    let mut rgb = RgbImage::from_pixel(size, size, Rgb([114; 3]));
    replace(
        &mut rgb,
        &im.resize_exact(nw, nh, FilterType::Lanczos3).to_rgb8(),
        x.into(),
        y.into(),
    );
    rgb
}
