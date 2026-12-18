//! e-ink cover export for the device-import pipeline: decode an album cover and
//! render it for the Listener's e-ink panel.
//!
//! Lives inside `media` because it DECODES an image, the single app-wide decoder
//! entry point (ADR 0003, enforced by `app/src/arch_tests`). `app/src/devices/import`
//! copies library files and calls [`eink_blob`] for each album cover; the pure
//! downscale + grayscale-quantize transform itself lives in the host crate
//! (`soul_player_host::eink_cover`), so only the decode belongs here.

use soul_player_host::eink_cover::{self, LISTENER_PANEL};

/// Magic + version prefixing an `.eink` cover blob, so the firmware (and the import
/// test) can validate one before trusting the dimensions that follow.
pub(crate) const EINK_MAGIC: &[u8; 6] = b"SEINK1";

/// Decode a cover image and render it for the e-ink panel, returning a self-describing
/// `.eink` blob: [`EINK_MAGIC`] + width (u16 LE) + height (u16 LE) + levels (u8) + one
/// grayscale byte per pixel, row-major. `None` if the bytes are not a decodable image.
pub(crate) fn eink_blob(image_bytes: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory(image_bytes).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    let cover = eink_cover::to_eink(rgba.as_raw(), w, h, LISTENER_PANEL);

    let mut blob = Vec::with_capacity(EINK_MAGIC.len() + 5 + cover.pixels.len());
    blob.extend_from_slice(EINK_MAGIC);
    blob.extend_from_slice(&cover.width.to_le_bytes());
    blob.extend_from_slice(&cover.height.to_le_bytes());
    blob.push(cover.levels);
    blob.extend_from_slice(&cover.pixels);
    Some(blob)
}

/// A tiny decodable PNG for tests (both this module's and the import's). Lives here
/// because encoding it uses the `image` crate, which only `media` may name.
#[cfg(test)]
pub(crate) fn tiny_cover_png() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([120, 120, 120, 255]));
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .expect("encode the test png");
    buf.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eink_blob_decodes_and_is_self_describing() {
        let blob = eink_blob(&tiny_cover_png()).expect("png decodes");
        assert!(blob.starts_with(EINK_MAGIC), "magic prefix");
        let w = u16::from_le_bytes([blob[6], blob[7]]);
        let h = u16::from_le_bytes([blob[8], blob[9]]);
        let levels = blob[10];
        assert_eq!(levels, LISTENER_PANEL.grayscale_levels);
        // header (6 magic + 2 + 2 + 1 = 11) + one grayscale byte per pixel.
        assert_eq!(blob.len(), 11 + w as usize * h as usize);
        assert!(eink_blob(b"not an image").is_none());
    }
}
