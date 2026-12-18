//! e-ink cover transform (#105, library import): downscale a decoded album cover
//! to the device's e-ink panel and quantize it to the panel's few grayscale
//! levels, with ordered dithering so the result does not band.
//!
//! Pure pixel math: no image decode or encode, no IO, no device knowledge, so it
//! is fully host-tested. The import pipeline decodes the source cover through the
//! app's single decoder (ADR 0003), calls [`to_eink`], then encodes and writes the
//! result to the device. Keeping the transform pure also keeps it reusable (the
//! firmware could render the same way) and off the critical image-decode path.

/// An e-ink panel the cover is prepared for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EinkSpec {
    /// Panel width in pixels.
    pub width: u16,
    /// Panel height in pixels.
    pub height: u16,
    /// Number of distinct grayscale levels the panel renders (>= 2).
    pub grayscale_levels: u8,
}

/// The Soul Audio Listener's production panel: Good Display GDEM0397T81P, 800x480,
/// 4 grayscale levels (from the firmware's `eink-specs`). A device could report
/// its own panel over the vendor protocol later; this is the default target.
pub const LISTENER_PANEL: EinkSpec = EinkSpec {
    width: 800,
    height: 480,
    grayscale_levels: 4,
};

/// A cover prepared for an e-ink panel: one grayscale byte per pixel (snapped to
/// the panel's levels, `0..=255`), row-major, `width * height` bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EinkCover {
    /// Output width in pixels (<= the panel width, aspect preserved).
    pub width: u16,
    /// Output height in pixels (<= the panel height, aspect preserved).
    pub height: u16,
    /// The grayscale levels the pixels were quantized to.
    pub levels: u8,
    /// Row-major grayscale pixels, each one of the quantized level values.
    pub pixels: Vec<u8>,
}

/// Transform a decoded RGBA image into an [`EinkCover`] for `spec`: fit-downscale
/// (area average) preserving aspect, convert to luminance, and ordered-dither to
/// the panel's grayscale levels. `rgba` is row-major `src_w * src_h * 4` bytes;
/// a short buffer yields black where it is missing.
pub fn to_eink(rgba: &[u8], src_w: u32, src_h: u32, spec: EinkSpec) -> EinkCover {
    let (dw, dh) = fit_within(src_w, src_h, u32::from(spec.width), u32::from(spec.height));
    let levels = spec.grayscale_levels.max(2);

    let mut pixels = vec![0u8; (dw * dh) as usize];
    for dy in 0..dh {
        for dx in 0..dw {
            let lum = box_luma(rgba, src_w, src_h, dw, dh, dx, dy);
            pixels[(dy * dw + dx) as usize] = quantize_dithered(lum, dx, dy, levels);
        }
    }
    EinkCover {
        width: dw as u16,
        height: dh as u16,
        levels,
        pixels,
    }
}

/// Average luminance (Rec.601) of the source box that maps to destination pixel
/// `(dx, dy)` when scaling `(src_w, src_h)` down to `(dw, dh)`.
fn box_luma(rgba: &[u8], src_w: u32, src_h: u32, dw: u32, dh: u32, dx: u32, dy: u32) -> u8 {
    let sx0 = dx * src_w / dw;
    let sx1 = (((dx + 1) * src_w / dw).max(sx0 + 1)).min(src_w);
    let sy0 = dy * src_h / dh;
    let sy1 = (((dy + 1) * src_h / dh).max(sy0 + 1)).min(src_h);
    let (mut acc, mut n) = (0u64, 0u64);
    for sy in sy0..sy1 {
        for sx in sx0..sx1 {
            let i = ((sy * src_w + sx) * 4) as usize;
            if i + 2 < rgba.len() {
                // Integer Rec.601 luma: 0.299 R + 0.587 G + 0.114 B.
                acc += (77 * u64::from(rgba[i])
                    + 150 * u64::from(rgba[i + 1])
                    + 29 * u64::from(rgba[i + 2]))
                    >> 8;
                n += 1;
            }
        }
    }
    if n > 0 { (acc / n) as u8 } else { 0 }
}

/// Fit `(src_w, src_h)` within `(max_w, max_h)` preserving aspect ratio, never
/// upscaling. Always at least 1x1.
fn fit_within(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 {
        return (1, 1);
    }
    if src_w <= max_w && src_h <= max_h {
        return (src_w, src_h);
    }
    let scale = (max_w as f64 / src_w as f64).min(max_h as f64 / src_h as f64);
    let w = ((src_w as f64 * scale).round() as u32).clamp(1, max_w);
    let h = ((src_h as f64 * scale).round() as u32).clamp(1, max_h);
    (w, h)
}

/// 4x4 Bayer ordered-dither threshold matrix (values 0..15).
const BAYER4: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

/// The `i`-th of `levels` evenly-spaced grayscale values (`0..=255`).
fn level_value(i: u32, levels: u32) -> u8 {
    (i * 255 / (levels - 1)) as u8
}

/// Quantize luminance `v` (`0..=255`) to one of `levels` grayscale values, using
/// the 4x4 Bayer threshold at `(x, y)` so flat regions dither rather than band.
fn quantize_dithered(v: u8, x: u32, y: u32, levels: u8) -> u8 {
    let levels = u32::from(levels.max(2));
    // Bias within +/- half a quantization step, in units of the level index.
    let bias = (f32::from(BAYER4[(y % 4) as usize][(x % 4) as usize]) + 0.5) / 16.0 - 0.5;
    let scaled = f32::from(v) / 255.0 * (levels - 1) as f32 + bias;
    let idx = scaled.round().clamp(0.0, (levels - 1) as f32) as u32;
    level_value(idx, levels)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, r: u8, g: u8, b: u8) -> Vec<u8> {
        let mut v = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..w * h {
            v.extend_from_slice(&[r, g, b, 255]);
        }
        v
    }

    #[test]
    fn fit_within_preserves_aspect_and_never_upscales() {
        assert_eq!(fit_within(1000, 1000, 800, 480), (480, 480));
        assert_eq!(fit_within(800, 600, 800, 480), (640, 480));
        assert_eq!(fit_within(400, 300, 800, 480), (400, 300)); // smaller: kept
        assert_eq!(fit_within(0, 10, 800, 480), (1, 1));
    }

    #[test]
    fn quantize_maps_into_the_level_set_and_keeps_extremes() {
        let levels = 4; // {0, 85, 170, 255}
        let set = [0u8, 85, 170, 255];
        for x in 0..4 {
            for y in 0..4 {
                for v in [0u8, 40, 128, 200, 255] {
                    let q = quantize_dithered(v, x, y, levels);
                    assert!(set.contains(&q), "{q} not a 4-level value");
                }
                // pure black and white never dither away from the extremes
                assert_eq!(quantize_dithered(0, x, y, levels), 0);
                assert_eq!(quantize_dithered(255, x, y, levels), 255);
            }
        }
    }

    #[test]
    fn dithering_a_flat_midtone_averages_near_the_input() {
        // A flat gray block, dithered to 4 levels, should average close to itself.
        let (w, h) = (16u32, 16u32);
        let cover = to_eink(&solid(w, h, 128, 128, 128), w, h, LISTENER_PANEL);
        assert_eq!((cover.width, cover.height), (16, 16));
        let sum: u64 = cover.pixels.iter().map(|&p| u64::from(p)).sum();
        let mean = sum as f64 / cover.pixels.len() as f64;
        assert!(
            (mean - 128.0).abs() < 20.0,
            "dither mean {mean} drifted from 128"
        );
        assert!(cover.pixels.iter().all(|&p| [0, 85, 170, 255].contains(&p)));
    }

    #[test]
    fn downscales_within_the_panel_and_greyscales() {
        // A 2000x2000 solid near-black image fits to 480x480 (square).
        let (w, h) = (2000u32, 2000u32);
        let cover = to_eink(&solid(w, h, 10, 10, 10), w, h, LISTENER_PANEL);
        assert_eq!((cover.width, cover.height), (480, 480));
        assert_eq!(cover.levels, 4);
        assert_eq!(cover.pixels.len(), 480 * 480);
        // Every pixel is a 4-level grey, and near-black (luma ~10) stays dark:
        // the dither spreads it as mostly level 0 with an occasional level 1.
        assert!(cover.pixels.iter().all(|&p| [0, 85, 170, 255].contains(&p)));
        let mean = cover.pixels.iter().map(|&p| u64::from(p)).sum::<u64>() as f64
            / cover.pixels.len() as f64;
        assert!(mean < 20.0, "near-black mean {mean} too bright");
    }
}
