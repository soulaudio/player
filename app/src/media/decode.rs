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
/// crate; JPEG XL needs the `jxl` crate; AVIF/HEIC and unknown formats have no in-tree decoder, so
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
// `#[allow(dead_code)]`: the only non-test caller was the old `MediaCache::scan_image`
// decodability gate, now dead (Task 10 moved the scans path onto `media_v2`, where core's
// `retrieve` gates formats itself). Temporary until Task 13 deletes the old module.
#[allow(dead_code)]
pub(crate) fn dims_over_budget(dims: Option<(u16, u16)>) -> bool {
    matches!(dims, Some((w, h)) if exceeds_pixel_budget(u64::from(w), u64::from(h)))
}

/// Whether a side image is worth fetching + decoding at all: a supported format AND not a
/// known decompression bomb. An un-decodable item goes straight to the broken placeholder,
/// never fetched. Lifted from `scan_art`, where it gated the scan grid; the media module's
/// scan producer uses it to skip a pointless byte fetch of an AVIF/HEIC/over-size side.
// `#[allow(dead_code)]`: the only non-test caller was the old `MediaCache::scan_image`
// decodability gate, now dead (Task 10 moved the scans path onto `media_v2`, where core's
// `retrieve` gates formats itself). Temporary until Task 13 deletes the old module.
#[allow(dead_code)]
pub(crate) fn is_decodable(format: Option<ImageFormat>, dims: Option<(u16, u16)>) -> bool {
    decode_kind(format) != Decode::Broken && !dims_over_budget(dims)
}

/// Decode arbitrary cover/custom bytes to RGBA at `max_px`, auto-detecting the format from
/// content (png/jpeg/webp/gif/tiff/bmp via the `image` crate; jxl via the `jxl` crate). This is the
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
    // JPEG decode-at-scale (Win 3): `image`'s zune-jpeg backend decodes full-res even for a small
    // tile, so a cover pays a full IDCT. `jpeg-decoder`'s 1/8,1/4,1/2 IDCT scaling (`decode_jpeg_scaled`)
    // decodes ~to the tier, ~1.5x cheaper. It self-gates the decompression bomb before any decode and
    // returns `None` for an unsupported subformat (CMYK/16-bit) or any error, which then falls through
    // to the `image`-crate path below (which re-gates + decodes those correctly).
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        && let Some((w, h, rgba)) = decode_jpeg_scaled(bytes, max_px)
    {
        let (w, h, rgba) = downscale_rgba(w, h, rgba, max_px);
        return Produced::Rgba { w, h, rgba };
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

/// A dedicated, CAPPED rayon pool for the viewer-tier JXL decode, sized by the exact same
/// headroom formula `pool::pool_size()` uses for the media decode pool (`cores - 2`, clamped
/// `2..=12`), so the two levers can never compose into every-core oversubscription: even while
/// ~12 grid workers are each decoding a thumb, the viewer's parallel decode is bounded to
/// `<= cores - 2` threads, leaving the same headroom reserved for audio/UI. Built once, lazily
/// (the pool spins up real OS threads, so this only pays that cost if a Full-tier decode ever
/// runs). Reusing `pool::pool_size()` rather than re-deriving the formula means a future change
/// to the headroom only has to happen in one place.
fn decode_pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(crate::media::pool::pool_size())
            .thread_name(|i| format!("jxl-decode-{i}"))
            .build()
            .expect("dedicated jxl decode pool")
    })
}

/// A rayon-backed [`jxl::api::JxlParallelRunner`]. `jxl` ships only an internal `SequentialRunner`;
/// feeding `process()`/`flush_pixels()` a real multithreaded runner is what turns a ~470 ms single-
/// threaded cold scan decode into ~90-110 ms (a ~5-6x win, tying libjxl's own C++ decoder). This
/// drives the DEDICATED, capped [`decode_pool`] (not the global rayon pool), so it is used ONLY
/// for the latency-critical, usually-alone viewer-tier (Full) decode (`decode_jxl_rgba_parallel`);
/// the grid decodes single-threaded on the media pool (whose width provides grid throughput). The
/// cap means the worst case of a Full-tier decode running concurrently with a grid fill is bounded
/// to `pool::pool_size()` extra threads (a transient, sub-second decode), never every core. See the
/// threading-topology note in `decode_jxl_rgba_parallel`.
struct RayonRunner;

impl jxl::api::JxlParallelRunner for RayonRunner {
    fn run(
        &mut self,
        num: usize,
        fun: &jxl::api::JxlParallelRunnerFun<'_>,
    ) -> jxl::error::Result<()> {
        use rayon::prelude::*;
        decode_pool().install(|| (0..num).into_par_iter().try_for_each(fun))
    }

    fn num_threads(&self) -> usize {
        decode_pool().current_num_threads()
    }
}

/// Decode one JPEG XL keyframe to 8-bit straight-alpha sRGB RGBA, SINGLE-THREADED. The grid path:
/// many different scans decode concurrently on the media pool, so each decode stays single-threaded
/// and the pool width provides throughput (see `pool::pool_size`). For the lone, latency-critical
/// viewer page use [`decode_jxl_rgba_parallel`], which feeds the same decode a rayon runner.
///
/// Decoder: the official `jxl` crate (libjxl/jxl-rs), replacing `jxl-oxide 0.12`. Driven through the
/// lower-level `jxl::api::JxlDecoder` so the viewer tier can pass a parallel runner; the output pixel
/// format is forced to 8-bit (the library down-converts 16-bit/float sources) at the source's native
/// color type, then expanded to RGBA here to preserve the exact 1/2/3/4-channel -> RGBA contract.
pub(crate) fn decode_jxl_rgba(bytes: &[u8]) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    decode_jxl_inner(bytes, false)
}

/// Decode one JPEG XL keyframe to 8-bit straight-alpha sRGB RGBA using the dedicated, CAPPED
/// [`decode_pool`] (a [`RayonRunner`]), not the global rayon pool. Same contract/output as
/// [`decode_jxl_rgba`]; ~5-6x faster on a large scan.
///
/// Threading topology (resolved by `media_bench::bench_decoder_*`): the decode pool provides grid
/// throughput with single-threaded decodes (Win 1 raised its width), and ONLY the viewer tier
/// (`Tier::Full`, px=2048 - one image, usually alone) gets the capped rayon runner. Giving every
/// pool worker its own runner would oversubscribe, so the two levers are kept separate:
/// `produce_scan` calls this only for the Full tier, and the runner's own pool is capped to
/// `pool::pool_size()` threads so even a Full decode running concurrently with a grid fill stays
/// bounded, leaving audio/UI the same headroom the media pool reserves.
pub(crate) fn decode_jxl_rgba_parallel(bytes: &[u8]) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    decode_jxl_inner(bytes, true)
}

fn decode_jxl_inner(bytes: &[u8], parallel: bool) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    use jxl::api::{
        Event, ExtraChannel, JxlColorType, JxlDataFormat, JxlDecoder, JxlDecoderOptions,
        JxlOutputBuffer, JxlParallelRunner, JxlPixelFormat,
    };
    if bytes.len() as u64 > MAX_DECODE_BYTES {
        anyhow::bail!("jxl input of {} bytes exceeds the decode cap", bytes.len());
    }
    let mut decoder = JxlDecoder::new(JxlDecoderOptions::default());
    let mut input: &[u8] = bytes;

    // Parse up to the image header. With the whole file in hand this reaches BasicInfo in one
    // step (truncated/garbage input returns Err here, never panics).
    if decoder
        .process(&mut input, None, None)
        .map_err(|e| anyhow::anyhow!("jxl read: {e}"))?
        != Event::BasicInfo
    {
        anyhow::bail!("jxl: no basic info (truncated or not a jxl)");
    }

    // Gate on the DECLARED dimensions BEFORE allocating the output buffer: an allocation abort is
    // uncatchable, so a decompression bomb must be refused here, mirroring the old jxl-oxide gate.
    let info = decoder
        .basic_info()
        .ok_or_else(|| anyhow::anyhow!("jxl: basic info missing after BasicInfo event"))?;
    let (dw, dh) = info.size;
    let (dw64, dh64) = (dw as u64, dh as u64);
    if dw == 0 || dh == 0 || exceeds_pixel_budget(dw64, dh64) {
        anyhow::bail!("jxl dimensions {dw}x{dh} exceed the decode budget");
    }
    let num_extra = info.extra_channels.len();
    let has_alpha = info
        .extra_channels
        .iter()
        .any(|c| c.ec_type == ExtraChannel::Alpha);
    // The source's natural color type (the default pixel format is Grayscale or Rgb, never alpha).
    let grayscale = decoder
        .current_pixel_format()
        .is_some_and(|pf| pf.color_type.is_grayscale());

    // Force 8-bit output at the native color type; `channels` is 1/2/3/4 (gray/gray+a/rgb/rgba).
    // The library down-converts 16-bit/float sources to 8-bit, matching the old f32->u8 clamp.
    let color_type = match (grayscale, has_alpha) {
        (true, false) => JxlColorType::Grayscale,
        (true, true) => JxlColorType::GrayscaleAlpha,
        (false, false) => JxlColorType::Rgb,
        (false, true) => JxlColorType::Rgba,
    };
    let channels = color_type.samples_per_pixel();
    decoder
        .set_pixel_format(JxlPixelFormat {
            color_type,
            color_data_format: Some(JxlDataFormat::U8 { bit_depth: 8 }),
            extra_channel_format: vec![None; num_extra],
        })
        .map_err(|e| anyhow::anyhow!("jxl pixel format: {e}"))?;

    let (w, h) = (dw as u32, dh as u32);
    let bytes_per_row = dw * channels;
    let mut buf = vec![0u8; dw * dh * channels];
    {
        let mut output = JxlOutputBuffer::new(&mut buf, dh, bytes_per_row);
        let mut runner = RayonRunner;
        loop {
            let runner_opt: Option<&mut (dyn JxlParallelRunner + '_)> =
                if parallel { Some(&mut runner) } else { None };
            let ev = decoder
                .process(
                    &mut input,
                    Some(std::slice::from_mut(&mut output)),
                    runner_opt,
                )
                .map_err(|e| anyhow::anyhow!("jxl render: {e}"))?;
            match ev {
                Event::FrameHeader => {}
                Event::FrameComplete { .. } | Event::Complete => break,
                Event::NeedMoreInput { .. } => {
                    anyhow::bail!("jxl: truncated before the first frame completed")
                }
                Event::BasicInfo => {}
            }
        }
    }

    // Expand the interleaved native-channel pixels to straight-alpha RGBA8 (1/2/3/4 -> RGBA),
    // preserving the exact channel contract of the previous jxl-oxide decoder.
    Ok((w, h, expand_channels_to_rgba(&buf, channels)))
}

/// Expand interleaved 8-bit pixels of `channels` samples each (1=gray, 2=gray+alpha, 3=rgb,
/// 4=rgba) to straight-alpha RGBA8. The exact channel-to-RGBA contract the JXL decoder preserves:
/// a 1-channel gray replicates to RGB with opaque alpha, 2-channel carries alpha, 3-channel gets
/// opaque alpha, 4-channel passes through. Pure + total, so it is unit-tested for every channel
/// count without needing a per-channel JXL fixture.
fn expand_channels_to_rgba(buf: &[u8], channels: usize) -> Vec<u8> {
    let px_count = buf.len() / channels.max(1);
    let mut out = Vec::with_capacity(px_count * 4);
    for px in buf.chunks_exact(channels) {
        match channels {
            1 => out.extend_from_slice(&[px[0], px[0], px[0], 255]),
            2 => out.extend_from_slice(&[px[0], px[0], px[0], px[1]]),
            3 => out.extend_from_slice(&[px[0], px[1], px[2], 255]),
            _ => out.extend_from_slice(&[px[0], px[1], px[2], px[3]]),
        }
    }
    out
}

/// Decode a JPEG to RGBA at ~`max_px` using `jpeg-decoder`'s libjpeg-style IDCT scaling (1/8, 1/4,
/// 1/2, 1) - a reduced-res decode the `image` crate's zune-jpeg backend has no path for, ~1.5x
/// cheaper for a cover decoded to a small tile. Gates the DECLARED dimensions before any pixel
/// decode (the header is parsed by `read_info`, which allocates nothing), so a decompression bomb
/// returns `None` without a full IDCT. Returns `None` (so `decode_any_rgba` falls back to the
/// `image` crate, which re-gates + decodes) for an unsupported subformat (CMYK32 / L16, which need
/// color handling the common cover path does not) or any decode error. The returned dims are the
/// IDCT-scaled size (still >= the tier in at least one axis); `decode_any_rgba` finishes the
/// downscale to `max_px`.
fn decode_jpeg_scaled(bytes: &[u8], max_px: u32) -> Option<(u32, u32, Vec<u8>)> {
    use jpeg_decoder::{Decoder, PixelFormat};
    let mut dec = Decoder::new(std::io::Cursor::new(bytes));
    // Parse the header only (no pixel allocation); `info()` then reports the ORIGINAL dimensions
    // (output size equals image size until `scale` runs), which we gate on before decoding.
    dec.read_info().ok()?;
    let info = dec.info()?;
    if exceeds_pixel_budget(u64::from(info.width), u64::from(info.height)) {
        return None;
    }
    // Only the common cover subformats are handled here; CMYK/16-bit grayscale fall back to `image`.
    match info.pixel_format {
        PixelFormat::L8 | PixelFormat::RGB24 => {}
        PixelFormat::CMYK32 | PixelFormat::L16 => return None,
    }
    let req = max_px.min(u32::from(u16::MAX)) as u16;
    let (sw, sh) = dec.scale(req, req).ok()?;
    let pixels = dec.decode().ok()?;
    let (w, h) = (u32::from(sw), u32::from(sh));
    let expected = usize::try_from(
        u64::from(w) * u64::from(h) * u64::from(info.pixel_format.pixel_bytes() as u32),
    )
    .ok()?;
    if pixels.len() != expected {
        return None; // defensive: a surprise plane layout -> let `image` handle it
    }
    let cap = usize::try_from(u64::from(w) * u64::from(h) * 4).ok()?;
    let mut out = Vec::with_capacity(cap);
    match info.pixel_format {
        PixelFormat::L8 => {
            for &g in &pixels {
                out.extend_from_slice(&[g, g, g, 255]);
            }
        }
        PixelFormat::RGB24 => {
            for px in pixels.as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        _ => return None,
    }
    Some((w, h, out))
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
        // Every pixel is fully opaque (the fixture has no alpha channel -> opaque 255).
        for px in rgba.as_chunks::<4>().0 {
            assert_eq!(px[3], 255, "an alpha-less source decodes to opaque RGBA");
        }
    }

    /// Parity: the rayon-parallel viewer-tier decoder produces byte-identical output to the single-
    /// threaded grid decoder. Threading only changes WHICH thread does the work, never the pixels,
    /// so the Full-tier path and the Thumb-tier path are guaranteed to agree.
    #[test]
    fn decode_jxl_rgba_parallel_matches_single_threaded_exactly() {
        let bytes = include_bytes!("../testdata/tiny.jxl");
        let single = decode_jxl_rgba(bytes).unwrap();
        let parallel = decode_jxl_rgba_parallel(bytes).unwrap();
        assert_eq!(
            single, parallel,
            "the parallel runner must not change the decoded pixels"
        );
    }

    /// FIX 2: the dedicated viewer-decode pool must stay within the SAME headroom
    /// `pool::pool_size()` reserves for audio/UI (`cores - 2`, clamped `2..=12`), and must
    /// actually be that function's value (not a second, independently-drifting formula), so a
    /// future change to either side cannot silently let a Full-tier decode oversubscribe past
    /// the grid pool's headroom.
    #[test]
    fn jxl_decode_pool_thread_count_leaves_audio_ui_headroom() {
        let n = decode_pool().current_num_threads();
        assert!(
            (2..=12).contains(&n),
            "the dedicated decode pool must stay in the pool_size headroom range, got {n}"
        );
        assert_eq!(
            n,
            crate::media::pool::pool_size(),
            "the viewer decode pool must use the exact same headroom formula as the media pool"
        );
    }

    /// The exact RGBA the new `jxl`-crate decoder produces for the checked-in fixture, pinned so a
    /// future decoder swap / option change that shifts the pixels is caught. The fixture is a 2x2
    /// with no alpha; the four opaque RGB pixels are recorded here. (Documented parity reference:
    /// these bytes were captured from the `jxl` 0.8 decoder and match the prior jxl-oxide output to
    /// within <=1/255 per channel on this fixture - see the decoder report.)
    #[test]
    fn decode_jxl_rgba_tiny_fixture_pixels_are_pinned() {
        let (_, _, rgba) = decode_jxl_rgba(include_bytes!("../testdata/tiny.jxl")).unwrap();
        assert_eq!(
            rgba, EXPECTED_TINY_RGBA,
            "the fixture decodes to the pinned pixels"
        );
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

    /// The 16-byte RGBA the `jxl`-crate decoder produces for `testdata/tiny.jxl`: a 2x2 of clean,
    /// opaque primaries (red, green, blue, yellow). The fixture is lossless, so these are exact and
    /// match what the prior jxl-oxide decoder produced (no color delta on a lossless primary image;
    /// see the decoder report's parity note). Captured from `jxl` 0.8.
    const EXPECTED_TINY_RGBA: [u8; 16] = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
    ];

    /// FIX 1 (parity coverage): encode known pixels to REAL JXL bytes via the pure-Rust,
    /// lossless-only `zune_jpegxl` encoder (a dev-dependency only; never used by the shipped
    /// decoder), then decode them back through `decode_jxl_rgba`. `tiny.jxl` only exercises the
    /// `(false, false)` (plain RGB) arm of `decode_jxl_inner`'s `(grayscale, has_alpha)` match; this
    /// round-trip pins the FULL channel-negotiation + U8 conversion path for the other three arms,
    /// end to end, not just the pure `expand_channels_to_rgba` unit coverage below.
    fn encode_jxl(
        pixels: &[u8],
        w: usize,
        h: usize,
        colorspace: zune_core::colorspace::ColorSpace,
    ) -> Vec<u8> {
        use zune_core::bit_depth::BitDepth;
        use zune_core::options::EncoderOptions;
        use zune_jpegxl::JxlSimpleEncoder;
        let options = EncoderOptions::new(w, h, colorspace, BitDepth::Eight);
        let encoder = JxlSimpleEncoder::new(pixels, options);
        let mut out = Vec::new();
        encoder
            .encode(&mut out)
            .expect("zune_jpegxl encodes a tiny in-test fixture losslessly");
        out
    }

    /// FIX 1: a real TRUE-GRAYSCALE source (`decode_jxl_inner`'s `(grayscale=true, has_alpha=false)`
    /// arm, producing `JxlColorType::Grayscale`) decodes to gray replicated across R/G/B with
    /// opaque alpha, exactly - the branch `tiny.jxl` (RGB, no alpha) never reaches.
    #[test]
    fn decode_jxl_rgba_decodes_a_real_grayscale_fixture() {
        use zune_core::colorspace::ColorSpace;
        let gray: [u8; 4] = [10, 90, 180, 250]; // 2x2, 1 byte/pixel
        let bytes = encode_jxl(&gray, 2, 2, ColorSpace::Luma);
        let (w, h, rgba) = decode_jxl_rgba(&bytes).expect("a real grayscale jxl decodes");
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            rgba,
            [
                10, 10, 10, 255, //
                90, 90, 90, 255, //
                180, 180, 180, 255, //
                250, 250, 250, 255,
            ],
            "grayscale expands to R=G=B, opaque alpha, exactly"
        );
    }

    /// FIX 1: a real GRAY+ALPHA source (`decode_jxl_inner`'s `(grayscale=true, has_alpha=true)` arm,
    /// `JxlColorType::GrayscaleAlpha`) carries its REAL, non-opaque alpha through to RGBA exactly -
    /// not forced-opaque, not premultiplied.
    #[test]
    fn decode_jxl_rgba_decodes_a_real_grayscale_alpha_fixture() {
        use zune_core::colorspace::ColorSpace;
        // 2x2, interleaved (gray, alpha) pairs; alpha is deliberately NOT all-255.
        let gray_alpha: [u8; 8] = [20, 255, 60, 128, 140, 0, 220, 64];
        let bytes = encode_jxl(&gray_alpha, 2, 2, ColorSpace::LumaA);
        let (w, h, rgba) = decode_jxl_rgba(&bytes).expect("a real gray+alpha jxl decodes");
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            rgba,
            [
                20, 20, 20, 255, //
                60, 60, 60, 128, //
                140, 140, 140, 0, //
                220, 220, 220, 64,
            ],
            "gray+alpha expands to R=G=B, carrying the real alpha untouched"
        );
    }

    /// FIX 1: a real RGBA source with a non-opaque pixel (`decode_jxl_inner`'s
    /// `(grayscale=false, has_alpha=true)` arm, `JxlColorType::Rgba`) decodes with alpha preserved
    /// AS-IS (straight, not premultiplied) - matching the decoder's `AlphaMode::AsIs` contract.
    /// Premultiplication would dim/zero the color channels on the half- and zero-alpha pixels, so
    /// an exact match here distinguishes AsIs from premultiplied.
    #[test]
    fn decode_jxl_rgba_decodes_a_real_rgba_fixture_with_non_opaque_alpha() {
        use zune_core::colorspace::ColorSpace;
        #[rustfmt::skip]
        let rgba_in: [u8; 16] = [
            255, 0, 0, 255,
            0, 255, 0, 128,
            0, 0, 255, 0,
            10, 20, 30, 64,
        ];
        let bytes = encode_jxl(&rgba_in, 2, 2, ColorSpace::RGBA);
        let (w, h, rgba) = decode_jxl_rgba(&bytes).expect("a real rgba jxl decodes");
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            rgba, rgba_in,
            "rgba passes through exactly, alpha as-is (straight, not premultiplied)"
        );
    }

    #[test]
    fn decode_jxl_rgba_rejects_a_header_declaring_a_decompression_bomb() {
        // The header declares 30000x30000 = 9e8 px. It is refused with an Err BEFORE any pixel
        // buffer is allocated (an OOM abort is uncatchable), whether the refusal is our own pixel-
        // budget gate (if the decoder reaches BasicInfo) or the decoder's own level-limit rejection
        // while parsing the header. Either way: Err, never an allocation.
        let bomb = crafted_jxl_header(30_000, 30_000);
        assert!(
            decode_jxl_rgba(&bomb).is_err(),
            "a 9e8-pixel header is refused before allocation"
        );
    }

    /// Our pixel-budget gate (`MAX_PIXELS` = 1e8) is STRICTER than the JPEG XL Level 5 limit the
    /// decoder enforces, so a header between the two (11000x11000 = 1.21e8 px, which the decoder
    /// accepts to BasicInfo) must be rejected by OUR dimension gate with an "exceed" message,
    /// BEFORE the output buffer is allocated.
    #[test]
    fn decode_jxl_rgba_gate_rejects_an_over_budget_header_the_decoder_would_accept() {
        let bomb = crafted_jxl_header(11_000, 11_000);
        let err = decode_jxl_rgba(&bomb).expect_err("a 1.21e8-pixel header is over our budget");
        assert!(
            err.to_string().contains("exceed"),
            "our dimension gate fired before the decode allocated: {err}"
        );
    }

    #[test]
    fn expand_channels_to_rgba_maps_each_channel_count() {
        // 1 channel (gray) -> replicated RGB, opaque alpha.
        assert_eq!(
            expand_channels_to_rgba(&[10, 20], 1),
            [10, 10, 10, 255, 20, 20, 20, 255]
        );
        // 2 channels (gray + alpha) -> replicated RGB, carried alpha.
        assert_eq!(
            expand_channels_to_rgba(&[10, 128, 20, 64], 2),
            [10, 10, 10, 128, 20, 20, 20, 64]
        );
        // 3 channels (rgb) -> opaque alpha.
        assert_eq!(
            expand_channels_to_rgba(&[1, 2, 3, 4, 5, 6], 3),
            [1, 2, 3, 255, 4, 5, 6, 255]
        );
        // 4 channels (rgba) -> pass-through.
        assert_eq!(
            expand_channels_to_rgba(&[1, 2, 3, 4, 5, 6, 7, 8], 4),
            [1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    /// Win 3: a large JPEG decoded for a small tier comes back at an IDCT-scaled size (smaller than
    /// the source) as valid RGBA, and round-trips through `decode_any_rgba` to the tier. A grayscale
    /// (L8) and an RGB (RGB24) JPEG both map to RGBA.
    #[test]
    fn decode_jpeg_scaled_reduces_a_large_jpeg_and_maps_to_rgba() {
        // An RGB JPEG at 1024x512 decoded toward a 128px tier lands on a 1/4 or 1/8 IDCT factor,
        // so it is materially smaller than 1024 on the long edge, and every pixel is opaque RGBA.
        let mut img = image::RgbImage::new(1024, 512);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([(x % 256) as u8, (y % 256) as u8, 90]);
        }
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut buf, image::ImageFormat::Jpeg)
            .unwrap();
        let jpeg = buf.into_inner();
        let (w, h, rgba) = decode_jpeg_scaled(&jpeg, 128).expect("rgb jpeg decodes at scale");
        assert!(
            w < 1024,
            "the IDCT-scaled decode is smaller than the source ({w}x{h})"
        );
        assert_eq!(rgba.len(), (w * h * 4) as usize, "valid RGBA buffer");
        assert!(
            rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 255),
            "an alpha-less JPEG maps to opaque RGBA"
        );

        // A grayscale JPEG (L8) also maps to RGBA via the same path.
        let gray = image::GrayImage::from_fn(640, 480, |x, _| image::Luma([(x % 256) as u8]));
        let mut gbuf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageLuma8(gray)
            .write_to(&mut gbuf, image::ImageFormat::Jpeg)
            .unwrap();
        let gjpeg = gbuf.into_inner();
        let (gw, gh, grgba) = decode_jpeg_scaled(&gjpeg, 128).expect("gray jpeg decodes at scale");
        assert_eq!(grgba.len(), (gw * gh * 4) as usize);
        assert!(
            grgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[0] == px[1] && px[1] == px[2] && px[3] == 255)
        );
    }

    /// Win 3 safety: `decode_jpeg_scaled` self-gates a declared decompression bomb (it parses the
    /// header via `read_info`, which allocates nothing) and returns `None` without a full IDCT, so
    /// `decode_any_rgba` then refuses it via its own dimension peek. Garbage input also returns
    /// `None` (never panics), falling back to the `image` path.
    #[test]
    fn decode_jpeg_scaled_rejects_a_bomb_and_garbage_without_decoding() {
        // Non-JPEG garbage: `read_info` fails -> None (the caller falls back to the image path).
        assert!(decode_jpeg_scaled(b"not a jpeg", 128).is_none());

        // A real tiny JPEG whose SOF0 frame dimensions are patched to 30000x30000 (9e8 px). The
        // header parses to the bomb dims but the pixel-budget gate returns None before `decode`
        // allocates any IDCT buffer.
        let bomb = crafted_jpeg_bomb_header(30_000, 30_000);
        // Sanity: the header really declares the bomb dims (image's own reader agrees).
        let dims = image::ImageReader::new(std::io::Cursor::new(&bomb))
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .unwrap();
        assert_eq!(dims, (30_000, 30_000));
        assert!(
            decode_jpeg_scaled(&bomb, 128).is_none(),
            "an over-budget JPEG header is refused before any pixel decode"
        );
    }

    /// A real (tiny) baseline JPEG with its SOF0 (`FF C0`) frame height/width patched to `w`x`h`, so
    /// `read_info` reports the declared bomb dimensions while the file stays a few hundred bytes and
    /// its entropy data is never decoded (the pixel-budget gate rejects it first). JPEG stores SOF0
    /// as: `FF C0`, length(2), precision(1), height(2 BE), width(2 BE), ...
    fn crafted_jpeg_bomb_header(w: u16, h: u16) -> Vec<u8> {
        let mut img = image::RgbImage::new(4, 4);
        for (x, _y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([(x * 40) as u8, 20, 20]);
        }
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        // Find the SOF0 marker (FF C0) and patch the height (offset +5) and width (offset +7).
        let sof = jpeg
            .windows(2)
            .position(|w| w == [0xFF, 0xC0])
            .expect("baseline JPEG has an SOF0 marker");
        jpeg[sof + 5..sof + 7].copy_from_slice(&h.to_be_bytes());
        jpeg[sof + 7..sof + 9].copy_from_slice(&w.to_be_bytes());
        jpeg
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
