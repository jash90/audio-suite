//! Procedural textures for hardware-looking surfaces: brushed metal
//! streaks and a fine anodised grain. They are generated here (a seeded
//! noise, encoded to PNG once and cached), not shipped as image files, so
//! there is no third-party asset and nothing to license. Each is a
//! translucent overlay (light and dark specks on transparent pixels) drawn
//! over a plate's own gradient, so one texture serves both themes.
//!
//! GPUI's `img` has no tiling fit, so a texture is drawn stretched over
//! the plate; noise survives stretching, which is why there is no pattern.

use std::sync::{Arc, OnceLock};

use gpui::{Image, ImageFormat};

/// A small deterministic noise source (xorshift32).
struct Noise(u32);

impl Noise {
    fn next(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

/// RGBA pixels: `shade` in -1 ..= 1 becomes white (positive) or black
/// (negative) with an alpha up to `max_alpha`.
fn overlay_pixel(shade: f32, max_alpha: f32) -> [u8; 4] {
    let alpha = (shade.abs().min(1.0) * max_alpha).round() as u8;
    if shade >= 0.0 {
        [255, 255, 255, alpha]
    } else {
        [0, 0, 0, alpha]
    }
}

/// Brushed metal: horizontal streaks (each row its own brightness, smeared
/// along x), plus a little per-pixel noise. `width` × `height` RGBA bytes.
pub fn brushed_pixels(width: usize, height: usize, seed: u32) -> Vec<u8> {
    let mut noise = Noise(seed.max(1));
    let mut out = Vec::with_capacity(width * height * 4);
    for _ in 0..height {
        let row = noise.next() * 0.6;
        // A slow wander along the row so streaks fade in and out.
        let mut wander = 0.0f32;
        for _ in 0..width {
            wander = wander * 0.96 + noise.next() * 0.04;
            let shade = row + wander * 4.0 + noise.next() * 0.15;
            out.extend_from_slice(&overlay_pixel(shade, 22.0));
        }
    }
    out
}

/// Anodised grain: fine isotropic speckle.
pub fn grain_pixels(width: usize, height: usize, seed: u32) -> Vec<u8> {
    let mut noise = Noise(seed.max(1));
    (0..width * height).flat_map(|_| overlay_pixel(noise.next(), 14.0)).collect()
}

/// Encodes RGBA pixels as PNG.
pub fn encode_png(width: usize, height: usize, rgba: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("PNG header into memory");
        writer.write_image_data(rgba).expect("PNG data into memory");
    }
    bytes
}

const SIZE: (usize, usize) = (640, 240);

/// The brushed-metal overlay (cached).
pub fn brushed() -> Arc<Image> {
    static IMAGE: OnceLock<Arc<Image>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            let (w, h) = SIZE;
            Arc::new(Image::from_bytes(ImageFormat::Png, encode_png(w, h, &brushed_pixels(w, h, 0x5eed_0001))))
        })
        .clone()
}

/// The anodised-grain overlay (cached).
pub fn grain() -> Arc<Image> {
    static IMAGE: OnceLock<Arc<Image>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            let (w, h) = SIZE;
            Arc::new(Image::from_bytes(ImageFormat::Png, encode_png(w, h, &grain_pixels(w, h, 0x5eed_0002))))
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn textures_are_deterministic_faint_overlays() {
        let a = brushed_pixels(64, 8, 7);
        assert_eq!(a, brushed_pixels(64, 8, 7), "the same seed, the same texture");
        assert_ne!(a, brushed_pixels(64, 8, 8));
        assert_eq!(a.len(), 64 * 8 * 4);
        // Only white or black specks, never more than faintly opaque.
        for px in a.chunks(4).chain(grain_pixels(32, 32, 3).chunks(4)) {
            assert!(px[..3] == [255, 255, 255] || px[..3] == [0, 0, 0]);
            assert!(px[3] <= 22);
        }
    }

    #[test]
    fn streaks_run_along_rows() {
        // Neighbours in a row are closer than neighbours in a column.
        let (w, h) = (128, 64);
        let p = brushed_pixels(w, h, 11);
        let shade = |x: usize, y: usize| {
            let i = (y * w + x) * 4;
            let s = f32::from(p[i + 3]);
            if p[i] == 255 { s } else { -s }
        };
        let (mut along, mut across) = (0.0, 0.0);
        for y in 0..h - 1 {
            for x in 0..w - 1 {
                along += (shade(x + 1, y) - shade(x, y)).abs();
                across += (shade(x, y + 1) - shade(x, y)).abs();
            }
        }
        assert!(along < across, "along {along} across {across}");
    }

    #[test]
    fn the_png_round_trips() {
        let pixels = grain_pixels(16, 4, 9);
        let bytes = encode_png(16, 4, &pixels);
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().unwrap();
        let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buffer).unwrap();
        assert_eq!((info.width, info.height), (16, 4));
        assert_eq!(&buffer[..info.buffer_size()], &pixels[..]);
        assert_eq!(brushed().id, brushed().id, "cached");
    }
}
