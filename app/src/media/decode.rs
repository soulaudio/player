use soul_player_host::ImageFormat;

pub(crate) const MAX_PIXELS: u64 = 100_000_000;
pub(crate) const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) enum Produced {
    Encoded {
        bytes: Vec<u8>,
        mime: String,
        px: f32,
        scale: f32,
    },
    Rgba {
        w: u32,
        h: u32,
        rgba: Vec<u8>,
    },
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decode {
    ImageCrate,
    Jxl,
    Broken,
}

pub(crate) fn decode_kind(format: Option<ImageFormat>) -> Decode {
    match format {
        Some(ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Webp)
        | Some(ImageFormat::Gif | ImageFormat::Bmp | ImageFormat::Tiff) => Decode::ImageCrate,
        Some(ImageFormat::Jxl) => Decode::Jxl,
        Some(ImageFormat::Avif | ImageFormat::Heic) | None => Decode::Broken,
    }
}

pub(crate) fn exceeds_pixel_budget(w: u64, h: u64) -> bool {
    w.saturating_mul(h) > MAX_PIXELS
}

/// Decode arbitrary cover/custom bytes to RGBA at `max_px`, auto-detecting the format from
/// content (png/jpeg/webp/gif/tiff/bmp via the `image` crate; jxl via jxl-oxide). This is the
/// unification win: today's rune `load_mime` cover path silently fails webp/jxl. Returns the
/// downscaled RGBA, never upscaling.
pub(crate) fn decode_any_rgba(bytes: &[u8], mime: &str, max_px: u32) -> Produced {
    if bytes.len() as u64 > MAX_DECODE_BYTES {
        return Produced::Failed;
    }
    let is_jxl = mime.eq_ignore_ascii_case("image/jxl")
        || bytes.starts_with(&[0xFF, 0x0A])
        || bytes.starts_with(&[0x00, 0x00, 0x00, 0x0C, 0x4A, 0x58, 0x4C, 0x20]);
    if is_jxl {
        return match decode_jxl_rgba(bytes) {
            Ok((w, h, rgba)) => {
                let (w, h, rgba) = downscale_rgba(w, h, rgba, max_px);
                Produced::Rgba { w, h, rgba }
            }
            Err(_) => Produced::Failed,
        };
    }
    match image::load_from_memory(bytes) {
        Ok(img) => {
            let rgba = img.to_rgba8();
            let (w, h) = (rgba.width(), rgba.height());
            if exceeds_pixel_budget(u64::from(w), u64::from(h)) {
                return Produced::Failed;
            }
            let (w, h, rgba) = downscale_rgba(w, h, rgba.into_raw(), max_px);
            Produced::Rgba { w, h, rgba }
        }
        Err(_) => Produced::Failed,
    }
}

/// Decode one JPEG XL keyframe to 8-bit straight-alpha sRGB RGBA. Gated on the declared
/// dimensions before allocation (an alloc abort is uncatchable). jxl-oxide 0.11 accessors.
pub(crate) fn decode_jxl_rgba(bytes: &[u8]) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    use jxl_oxide::JxlImage;
    if bytes.len() as u64 > MAX_DECODE_BYTES {
        anyhow::bail!("jxl input of {} bytes exceeds the decode cap", bytes.len());
    }
    let image = JxlImage::builder()
        .read(std::io::Cursor::new(bytes))
        .map_err(|e| anyhow::anyhow!("jxl read: {e}"))?;
    let (dw, dh) = (u64::from(image.width()), u64::from(image.height()));
    if dw == 0 || dh == 0 || exceeds_pixel_budget(dw, dh) {
        anyhow::bail!("jxl dimensions {dw}x{dh} exceed the decode budget");
    }
    let render = image
        .render_frame(0)
        .map_err(|e| anyhow::anyhow!("jxl render: {e}"))?;
    let fb = render.image_all_channels();
    let (w, h, ch) = (fb.width() as u32, fb.height() as u32, fb.channels());
    if ch == 0 {
        anyhow::bail!("jxl frame has no channels");
    }
    let cap = usize::try_from(u64::from(w) * u64::from(h) * 4).unwrap_or(0);
    let src = fb.buf();
    let mut out = Vec::with_capacity(cap);
    let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    for px in src.chunks_exact(ch) {
        match ch {
            1 => {
                let g = to8(px[0]);
                out.extend_from_slice(&[g, g, g, 255]);
            }
            2 => {
                let g = to8(px[0]);
                out.extend_from_slice(&[g, g, g, to8(px[1])]);
            }
            3 => out.extend_from_slice(&[to8(px[0]), to8(px[1]), to8(px[2]), 255]),
            _ => out.extend_from_slice(&[to8(px[0]), to8(px[1]), to8(px[2]), to8(px[3])]),
        }
    }
    Ok((w, h, out))
}

/// Downscale RGBA so the longest side <= `max_px` (in-tree `image`). Never upscales.
pub(crate) fn downscale_rgba(w: u32, h: u32, rgba: Vec<u8>, max_px: u32) -> (u32, u32, Vec<u8>) {
    let longest = w.max(h);
    if longest <= max_px || longest == 0 {
        return (w, h, rgba);
    }
    let Some(img) = image::RgbaImage::from_raw(w, h, rgba) else {
        return (w, h, Vec::new());
    };
    let scale = max_px as f32 / longest as f32;
    let (nw, nh) = (
        (w as f32 * scale).round().max(1.0) as u32,
        (h as f32 * scale).round().max(1.0) as u32,
    );
    let small = image::imageops::thumbnail(&img, nw, nh);
    (nw, nh, small.into_raw())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_kind_matches_scan_art() {
        assert_eq!(decode_kind(Some(ImageFormat::Webp)), Decode::ImageCrate);
        assert_eq!(decode_kind(Some(ImageFormat::Jxl)), Decode::Jxl);
        assert_eq!(decode_kind(Some(ImageFormat::Avif)), Decode::Broken);
        assert_eq!(decode_kind(None), Decode::Broken);
    }

    #[test]
    fn decode_any_downscales_a_jpeg_cover_to_tier() {
        // A 512px jpeg decoded for a 64px tier comes back <= 64 on the long edge.
        let mut img = image::RgbImage::new(512, 256);
        for (x, _y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([(x % 256) as u8, 10, 10]);
        }
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut buf, image::ImageFormat::Jpeg)
            .unwrap();
        match decode_any_rgba(&buf.into_inner(), "image/jpeg", 64) {
            Produced::Rgba { w, h, rgba } => {
                assert!(w.max(h) <= 64, "downscaled to tier");
                assert_eq!(rgba.len(), (w * h * 4) as usize);
            }
            _ => panic!("expected rgba"),
        }
    }

    #[test]
    fn decode_jxl_rgba_decodes_the_tiny_fixture() {
        let (w, h, rgba) = decode_jxl_rgba(include_bytes!("../testdata/tiny.jxl")).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(rgba.len(), 16);
    }
}
