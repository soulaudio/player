//! A shared test fixture: a tiny decodable PNG for the device-import tests.
//!
//! Lives in `media` because encoding it names the `image` crate, which only `media` may
//! use (ADR 0003's single-decoder rule, enforced by `app/src/arch_tests`). The import
//! pipeline no longer renders per-file cover art: the device's 1-bpp panel art is baked
//! into `art.blob` from the copied cover images by `soul_player_host::device_catalog`,
//! so nothing here runs outside tests.

/// A tiny decodable PNG for the import tests (a 2x2 grey image).
#[cfg(test)]
pub(crate) fn tiny_cover_png() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([120, 120, 120, 255]));
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .expect("encode the test png");
    buf.into_inner()
}
