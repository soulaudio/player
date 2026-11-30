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

/// Which decoder a known catalog format routes to. Built-in raster formats ride the `image`
/// crate; JPEG XL needs `jxl-oxide`; AVIF/HEIC and unknown formats have no in-tree decoder, so
/// they resolve to the broken-image placeholder (never a crash). The single `decode_kind`: the
/// scans gallery's former `scan_art::decode_kind` was folded in here in Task 5.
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

/// Whether KNOWN index dimensions are over the pixel budget. `None` (unknown dims, e.g. a
/// format the indexer could not measure) cannot be pre-judged, so it is not over budget here;
/// the decoder's own gate backstops it.
pub(crate) fn dims_over_budget(dims: Option<(u16, u16)>) -> bool {
    matches!(dims, Some((w, h)) if exceeds_pixel_budget(u64::from(w), u64::from(h)))
}

/// Whether a side image is worth fetching + decoding at all: a supported format AND not a
/// known decompression bomb. An un-decodable item goes straight to the broken placeholder,
/// never fetched. Lifted from `scan_art`, where it gated the scan grid; the media module's
/// scan producer uses it to skip a pointless byte fetch of an AVIF/HEIC/over-size side.
pub(crate) fn is_decodable(format: Option<ImageFormat>, dims: Option<(u16, u16)>) -> bool {
    decode_kind(format) != Decode::Broken && !dims_over_budget(dims)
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
    // Peek the DECLARED dimensions and reject a decompression bomb BEFORE the full decode
    // allocates `w*h*4` bytes (an allocation abort is uncatchable), mirroring the jxl path's
    // pre-render gate. An unreadable header falls through to `load_from_memory`, which returns
    // `Failed` for it.
    if let Ok(reader) = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()
        && let Ok((w, h)) = reader.into_dimensions()
        && exceeds_pixel_budget(u64::from(w), u64::from(h))
    {
        return Produced::Failed;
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
/// dimensions before allocation (an alloc abort is uncatchable). jxl-oxide 0.12 accessors
/// (`render_frame(0)` + `image_all_channels()`, unchanged from 0.11).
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
    fn decode_kind_routes_each_format_to_its_decoder() {
        assert_eq!(decode_kind(Some(ImageFormat::Jpeg)), Decode::ImageCrate);
        assert_eq!(decode_kind(Some(ImageFormat::Webp)), Decode::ImageCrate);
        assert_eq!(decode_kind(Some(ImageFormat::Tiff)), Decode::ImageCrate);
        assert_eq!(decode_kind(Some(ImageFormat::Jxl)), Decode::Jxl);
        assert_eq!(decode_kind(Some(ImageFormat::Avif)), Decode::Broken);
        assert_eq!(decode_kind(Some(ImageFormat::Heic)), Decode::Broken);
        assert_eq!(decode_kind(None), Decode::Broken);
    }

    #[test]
    fn decode_jxl_rgba_errs_on_truncated_bytes_without_panicking() {
        assert!(decode_jxl_rgba(b"not a jxl").is_err());
    }

    /// The scan grid's decodability gate (lifted from `scan_art`): an unsupported format or a
    /// known decompression bomb is refused BEFORE a byte fetch; unknown dims are still tried
    /// (the decoder's own gate backstops a header bomb).
    #[test]
    fn decodability_skips_unsupported_formats_and_decompression_bombs() {
        assert!(dims_over_budget(Some((30_000, 30_000))));
        assert!(!dims_over_budget(Some((200, 200))));
        assert!(!dims_over_budget(None), "unknown dims cannot be pre-judged");
        assert!(is_decodable(Some(ImageFormat::Jpeg), Some((200, 200))));
        assert!(
            !is_decodable(Some(ImageFormat::Jpeg), Some((30_000, 30_000))),
            "an oversize image is routed to the placeholder, never fetched/decoded"
        );
        assert!(
            !is_decodable(Some(ImageFormat::Avif), None),
            "unsupported -> placeholder"
        );
        assert!(
            is_decodable(Some(ImageFormat::Jxl), None),
            "unknown dims are still tried; decode_jxl_rgba's gate backstops"
        );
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

    #[test]
    fn exceeds_pixel_budget_flags_a_bomb_and_never_overflows() {
        assert!(exceeds_pixel_budget(30_000, 30_000));
        assert!(!exceeds_pixel_budget(4_000, 4_000));
        assert!(!exceeds_pixel_budget(0, 0));
        // Saturating product: even the largest dimensions cannot overflow into a false negative.
        assert!(exceeds_pixel_budget(
            u64::from(u32::MAX),
            u64::from(u32::MAX)
        ));
    }

    #[test]
    fn decode_jxl_rgba_rejects_a_header_declaring_a_decompression_bomb() {
        // The header parses (declared 30000x30000 = 9e8 px), but the pixel-budget gate rejects it
        // BEFORE render_frame allocates any buffer: an Err, never an OOM abort.
        let bomb = crafted_jxl_header(30_000, 30_000);
        let err = decode_jxl_rgba(&bomb).expect_err("a 9e8-pixel header is refused");
        assert!(
            err.to_string().contains("exceed"),
            "the dimension gate fired before decode: {err}"
        );
    }

    #[test]
    fn decode_any_rejects_an_image_crate_bomb_before_decoding() {
        // A PNG declaring 30000x30000 must be refused by the dimension peek, before
        // load_from_memory allocates ~3.6 GB (an allocation abort is uncatchable).
        let bomb = crafted_png_header(30_000, 30_000);
        // Sanity: the crafted header really declares the bomb dimensions.
        let dims = image::ImageReader::new(std::io::Cursor::new(&bomb))
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .unwrap();
        assert_eq!(dims, (30_000, 30_000));
        assert!(matches!(
            decode_any_rgba(&bomb, "image/png", 256),
            Produced::Failed
        ));
    }

    /// `FF 0A` + a `SizeHeader` declaring `w x h` + an `all_default` metadata bit + padding so
    /// `jxl-oxide` parses the header. Lets a test hand `decode_jxl_rgba` a decompression bomb
    /// without owning gigabytes of pixels (carried from `scan_art`).
    fn crafted_jxl_header(w: u32, h: u32) -> Vec<u8> {
        let mut bits: Vec<u8> = Vec::new();
        let mut put = |value: u32, n: u32| {
            for i in 0..n {
                bits.push(((value >> i) & 1) as u8);
            }
        };
        put(0, 1); // small = false
        put(2, 2); // height selector -> 1 + u(18)
        put(h - 1, 18);
        put(0, 3); // ratio = 0 (explicit width)
        put(2, 2); // width selector -> 1 + u(18)
        put(w - 1, 18);
        put(1, 1); // ImageMetadata all_default = true
        let mut out = vec![0xFF, 0x0A];
        let mut packed = vec![0u8; bits.len().div_ceil(8)];
        for (i, b) in bits.iter().enumerate() {
            if *b == 1 {
                packed[i / 8] |= 1 << (i % 8);
            }
        }
        out.extend_from_slice(&packed);
        out.extend(std::iter::repeat_n(0u8, 128)); // enough for the header-bundle read
        out
    }

    /// CRC-32 (IEEE) for a hand-built PNG chunk.
    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    /// A real (tiny) PNG whose IHDR width/height are patched to `w`x`h` with a corrected CRC, so
    /// the header parses to the declared bomb dimensions while the file stays a few bytes and the
    /// IDAT/IEND the reader expects remain intact. The pixel data is never decoded (the dimension
    /// peek rejects it first), so no bomb is ever allocated.
    fn crafted_png_header(w: u32, h: u32) -> Vec<u8> {
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::new(1, 1))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        // PNG layout: 8-byte signature, then the IHDR chunk: length(4) + "IHDR"(4) +
        // width(4) + height(4) + 5 more bytes + CRC(4). Patch width, height, and the IHDR CRC
        // (computed over the chunk type + data, bytes 12..29).
        png[16..20].copy_from_slice(&w.to_be_bytes());
        png[20..24].copy_from_slice(&h.to_be_bytes());
        let crc = crc32(&png[12..29]);
        png[29..33].copy_from_slice(&crc.to_be_bytes());
        png
    }
}
