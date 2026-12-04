// Covers and artwork: any image -> small jpgs for the on-disk caches.
use image::{imageops::FilterType, DynamicImage};

fn jpeg(im: &DynamicImage, q: u8) -> Option<Vec<u8>> {
    let rgb = im.to_rgb8();
    let mut out = Vec::with_capacity(64 * 1024);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, q).encode_image(&rgb).ok()?;
    Some(out)
}

/// Centre-crop to a square, shrink to `size` if larger, encode as JPEG.
pub fn to_square(buf: &[u8], size: u32, q: u8) -> Option<Vec<u8>> { to_squares(buf, &[size], q).into_iter().next().flatten() }
/// Same, for several sizes from one decode of the source image.
pub fn to_squares(buf: &[u8], sizes: &[u32], q: u8) -> Vec<Option<Vec<u8>>> {
    let Ok(img) = image::load_from_memory(buf) else { return vec![None; sizes.len()] };
    let (w, h) = (img.width(), img.height());
    let s = w.min(h);
    if s == 0 { return vec![None; sizes.len()]; }
    let sq = if w != h { img.crop_imm(((w - s) as f64 / 2.0).round() as u32, ((h - s) as f64 / 2.0).round() as u32, s, s) } else { img };
    sizes.iter().map(|&size| if s > size { jpeg(&sq.resize_exact(size, size, FilterType::Lanczos3), q) } else { jpeg(&sq, q) }).collect()
}

/// Keep the aspect ratio, longest edge at most `max`.
pub fn fit_edge(buf: &[u8], max: u32, q: u8) -> Option<Vec<u8>> {
    let img = image::load_from_memory(buf).ok()?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 { return None; }
    let k = (max as f64 / w.max(h) as f64).min(1.0);
    let im = if k < 1.0 { img.resize_exact(((w as f64) * k).round() as u32, ((h as f64) * k).round() as u32, FilterType::Lanczos3) } else { img };
    jpeg(&im, q)
}
