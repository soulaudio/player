//! Decode benchmarks, migrated out of the crate's old release-bench module so every
//! scale/profiling bench lives under the shared `perf` harness (that old module is deleted by
//! this migration). Mirrors the repo's `#[ignore]` + `alloc_probe` bench convention (there is no
//! criterion). Build in release: an unoptimized debug decode is 10-100x off.
//!
//! Two tiers run here:
//! * PR-tier gates (`bench_pr_decode_*`): fast, synthetic/tiny-fixture benches that always run --
//!   `bench_pr_decode_jxl`, `bench_pr_decode_cover`, `bench_pr_decode_cover_media`,
//!   `bench_pr_decode_parallel` -- plus `bench_pr_decode_parity`, the always-run HALF of the old
//!   combined `bench_decoder_perf` (the tiny 2x2 `tiny.jxl` fixture's single-vs-parallel
//!   byte-identical parity invariant, the pool-width-stays-2..=12 invariant, and the synthetic
//!   per-format cold-decode cost table), split out from the real-library half below. Task 5b adds
//!   the NEW multi-format coverage on top: `bench_pr_decode_formats_parity` (JPEG/PNG/WebP/JXL
//!   each decoded to a known dims + RGBA length + corner pixel, plus a routing/truncation smoke),
//!   `bench_pr_decode_downsample` (the tiered decode-to-tier path never upscales, always lands in
//!   tier), and `bench_pr_decode_alloc` (`alloc_probe` on one cold synthetic decode).
//! * The real-library layer (`bench_real_decode_*`): self-skips (prints a SKIP line) when
//!   `SOUL_MEDIA_BENCH_LIB` (default `E:\audio-library`) is absent. `bench_real_decode` and
//!   `bench_real_decode_throughput` are the old `bench_real_decode`/`bench_real_throughput`
//!   renamed verbatim; `bench_real_decode_scan_disk_hit` is the old `bench_scan_disk_hit`
//!   renamed (it reads the real library to find its largest JXL booklet, so it was never a
//!   PR-tier synthetic bench); `bench_real_decode_fullres` is the real-library HALF of the old
//!   combined `bench_decoder_perf` (the full-res JXL single-vs-rayon headline, the JPEG cover
//!   full-res-vs-decoded-at-scale headline, and the pool-size sensitivity sweep), split out from
//!   the synthetic parity half above.
//!
//! Decode is measured in isolation from any GPU upload: JPEG/PNG covers decode through the
//! `image` crate (the same decoder Rune's `ImageCache` drives internally) and JPEG XL scans
//! through `crate::media::decode::decode_jxl_rgba`, both pure-CPU, no window, no texture upload.
//! The real-library benches only ever READ files; they create/modify nothing under the lib.
//!
//! ASSERT-GUARD (migration task, faithful port): every migrated bench's assertion/gating logic
//! is preserved VERBATIM from the old module (including `bench_decoder_perf`'s split above). The
//! only behavioral change in this migration is printed NUMERIC measurement output moving from
//! `println!` to the [`crate::perf!`] macro (in the `PERF <area>/<name> <metric>=<value>
//! [n=<n>]` line format every bench in this crate reports through, `area` = `"decode"`) plus the
//! tier renames above; purely descriptive/diagnostic `println!` lines (SKIP notices, which file
//! was picked, "no X found") are left exactly as they were. Convention-alignment to the rest of
//! `perf/*` (e.g. the UNCONDITIONAL-vs-release-gated assert doctrine the other modules follow)
//! is explicitly deferred to a later task.
#![cfg(test)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

// ---- Synthetic fixtures + timing (interface reused by later format-parity/alloc benches) -----

/// A `px`x`px` RGB JPEG, encoded in-memory (deterministic gradient), for a cover-decode
/// baseline that needs no on-disk fixture.
pub(crate) fn fixture_jpeg(px: u32) -> Vec<u8> {
    let mut img = image::RgbImage::new(px, px);
    for (x, y, p) in img.enumerate_pixels_mut() {
        *p = image::Rgb([(x % 256) as u8, (y % 256) as u8, 128]);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .expect("encode jpeg");
    out.into_inner()
}

/// The checked-in tiny JXL fixture (2x2) used by `media::decode`'s JXL tests.
pub(crate) fn fixture_jxl() -> Vec<u8> {
    include_bytes!("testdata/tiny.jxl").to_vec()
}

/// A `px`x`px` RGBA PNG, encoded in-memory (the [`quadrant_rgba`] pattern), for format-parity
/// coverage (task 5b): generated at RUNTIME via the `image` crate's PNG encoder, exactly like
/// [`fixture_jpeg`] above, so no binary blob is committed. PNG is lossless, so
/// `bench_pr_decode_formats_parity` asserts its corner pixel EXACT.
pub(crate) fn fixture_png(px: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(quadrant_rgba(px))
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("encode png");
    out.into_inner()
}

/// A `px`x`px` RGBA WebP, encoded in-memory (the [`quadrant_rgba`] pattern), for format-parity
/// coverage (task 5b): generated at RUNTIME via the `image` crate's WebP encoder, same as
/// [`fixture_png`], no binary blob committed.
///
/// NOTE this build genuinely CAN encode WebP: `image` 0.25's `webp` Cargo feature (already on in
/// `Cargo.toml`, enabled for DECODE) pulls in `image-webp`, which also ships a lossless VP8L
/// encoder (`write_to(.., ImageFormat::WebP)` dispatches to `WebPEncoder::new_lossless`;
/// confirmed by reading the vendored `image-0.25.9/src/codecs/webp/encoder.rs`). So the format-
/// parity bench exercises a REAL WebP round-trip here, not just the `decode_kind` routing --
/// unlike a build where `image`'s webp support really is decode-only, which would have to fall
/// back to a routing-only check (see the bench's doc comment).
pub(crate) fn fixture_webp(px: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(quadrant_rgba(px))
        .write_to(&mut out, image::ImageFormat::WebP)
        .expect("encode webp (lossless VP8L; the `webp` feature is already on for decode)");
    out.into_inner()
}

/// The shared four-quadrant pattern [`fixture_png`]/[`fixture_webp`] encode: opaque RED top-left,
/// GREEN top-right, BLUE bottom-left, YELLOW bottom-right -- the SAME four colors the committed
/// `tiny.jxl` fixture decodes to (`media::decode::tests::EXPECTED_TINY_RGBA`), so one known
/// corner-pixel expectation (opaque red at `(0, 0)`) reads identically across every lossless
/// format `bench_pr_decode_formats_parity` checks. `px` should be even; an odd size just puts the
/// extra center row/column on the bottom/right quadrant, which does not affect the corner pixel.
fn quadrant_rgba(px: u32) -> image::RgbaImage {
    let half = px / 2;
    image::RgbaImage::from_fn(px, px, |x, y| match (x < half, y < half) {
        (true, true) => image::Rgba([255, 0, 0, 255]),
        (false, true) => image::Rgba([0, 255, 0, 255]),
        (true, false) => image::Rgba([0, 0, 255, 255]),
        (false, false) => image::Rgba([255, 255, 0, 255]),
    })
}

/// Time `iters` runs of `f`, emit the per-iter mean + total ms as `PERF decode/<name>` lines
/// (via [`crate::perf!`]), and return the total ms. `name` must already be perf-line-safe (no
/// whitespace): callers pass a short slug, not a free-form description.
pub(crate) fn time_ms(name: &str, iters: u32, mut f: impl FnMut()) -> f64 {
    let t = Instant::now();
    for _ in 0..iters {
        f();
    }
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    crate::perf!(
        "decode",
        name,
        ms_per_iter = ms / f64::from(iters),
        n = u64::from(iters)
    );
    crate::perf!("decode", name, total_ms = ms, n = u64::from(iters));
    ms
}

#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_decode_jxl() {
    let bytes = fixture_jxl();
    time_ms("jxl_decode_cold", 50, || {
        let _ = std::hint::black_box(
            crate::media::decode::decode_jxl_rgba(std::hint::black_box(&bytes)).unwrap(),
        );
    });
}

#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_decode_cover() {
    // BASELINE of today's cover path: rune ImageCache::load_mime (PNG/JPEG only), full-res,
    // no downscale. Later format-parity/alloc work re-runs this after the module and compares.
    let waker: rune::Waker = std::sync::Arc::new(|| {});
    let cache = rune::ImageCache::new(waker);
    let jpeg = fixture_jpeg(1024);
    time_ms("cover_decode_cold_fullres", 50, || {
        let img = cache.load_mime(jpeg.clone(), "image/jpeg", 160.0, 2.0);
        let _ = std::hint::black_box(img.wait());
    });
}

#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_decode_cover_media() {
    // AFTER: today's cover path routed through the media module. A `CustomCover` reads the
    // file and decodes it DOWN to the 320px tile (Thumb) on the priority pool, instead of the
    // full-res rune `load_mime` the `bench_pr_decode_cover` baseline above measures. Disk caching
    // is off under `cfg(test)`, so "cold" is a pure decode; "warm" is a pure memory hit.
    // CAVEAT: the "cold" ms also includes a `forget_path` + `settle` (pump + thread yield) per
    // iter, a small fixed overhead on top of the decode, so treat it as an upper bound; the
    // decode itself is the dominant term and the comparison to the baseline stays directional.
    use crate::media::{DisplaySize, MediaCache, MediaKey};
    let dir = std::env::temp_dir().join(format!("soul-media-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cover.jpg");
    std::fs::write(&path, fixture_jpeg(1024)).unwrap();
    let host = soul_player_host::PlayerHandle::offline();
    let want = DisplaySize {
        px: 160.0,
        scale: 2.0,
    };

    let mut media = MediaCache::new();
    media.wire(std::sync::Arc::new(|| {}));
    // Cold: `forget_path` drops the prior decode so each iter re-reads + re-decodes the 1024px
    // JPEG down to the 320px tile on the pool (one pool, reused, so no per-iter thread spawn).
    time_ms("cover_decode_cold_tile", 50, || {
        media.forget_path(&path);
        let _ = media.image(MediaKey::CustomCover(path.clone()), &host, None, want);
        media.settle();
    });

    // Warm: decode once, then time pure memory hits (no file read, no decode).
    let _ = media.image(MediaKey::CustomCover(path.clone()), &host, None, want);
    media.settle();
    time_ms("cover_decode_warm_memory_hit", 10_000, || {
        let f = media.image(MediaKey::CustomCover(path.clone()), &host, None, want);
        let _ = std::hint::black_box(f.full);
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_decode_parallel() {
    // Throughput of N cold JXL decodes serialized vs the scan pool is measured by the real-
    // library throughput bench below; here record the single-thread cold-decode cost as the
    // parallel-throughput denominator.
    let bytes = fixture_jxl();
    time_ms("jxl_decode_single_thread_x200", 200, || {
        let _ = std::hint::black_box(crate::media::decode::decode_jxl_rgba(&bytes).unwrap());
    });
}

/// PR gate: the always-run, synthetic HALF of the old combined `bench_decoder_perf` (decoder-
/// perf Resp-F: "benchmark it all"). Gates UNCONDITIONALLY, in both debug and release, the stable
/// invariants -- the rayon-parallel viewer decoder is byte-identical to the single-threaded grid
/// decoder on the tiny 2x2 `tiny.jxl` fixture (pixels never depend on threading; Win 2), and the
/// pool-width formula stays in 2..=12 (Win 1) -- plus a per-format cold-decode cost table on a
/// large synthetic image (PNG, JPEG full-res via the image crate's zune-jpeg vs JPEG decoded-at-
/// scale via jpeg-decoder; Win 3), reported as machine-variable baselines. The real-library
/// headline (full-res JXL single-threaded vs rayon runner, the ~5-6x the decoder swap buys) is
/// `bench_real_decode_fullres` below (self-skips when `SOUL_MEDIA_BENCH_LIB` is absent).
///
/// The per-scan JXL baseline BEFORE this decoder swap (jxl-oxide 0.12.6, single global-rayon
/// decode) was ~480-600 ms on a 4072x2716 scan; AFTER, the single-threaded grid decode is ~a wash
/// with that and the rayon viewer decode is ~90-110 ms (research
/// `.superpowers/sdd/decoder-perf-research.md`). jxl-oxide is removed, so the "before" is that
/// documented baseline, not a live reference; the numbers this bench and
/// `bench_real_decode_fullres` report are the AFTER measurements on this machine.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_decode_parity() {
    use crate::media::decode::{decode_jxl_rgba, decode_jxl_rgba_parallel};

    // ---- Synthetic invariants (always run) --------------------------------------------------
    let tiny = fixture_jxl();
    let single = decode_jxl_rgba(&tiny).expect("tiny fixture decodes single-threaded");
    let parallel = decode_jxl_rgba_parallel(&tiny).expect("tiny fixture decodes parallel");
    let cores = std::thread::available_parallelism().map_or(4, |p| p.get());
    let pool = crate::media::pool::pool_size();
    crate::perf!(
        "decode",
        "parity_single_bytes",
        bytes = single.2.len() as f64
    );
    crate::perf!(
        "decode",
        "parity_parallel_bytes",
        bytes = parallel.2.len() as f64
    );
    crate::perf!(
        "decode",
        "parity_equal",
        equal = f64::from(single == parallel)
    );
    crate::perf!("decode", "pool_width", workers = pool as f64);
    crate::perf!("decode", "pool_width", cores = cores as f64);
    // STRUCTURAL: both the pixel-parity between the single-threaded and rayon decoders and the
    // pool-width formula are runner-independent invariants (never timing-dependent), so they are
    // asserted UNCONDITIONALLY, in both debug and release.
    assert_eq!(
        single, parallel,
        "the rayon runner must not change the decoded pixels"
    );
    assert!(
        (2..=12).contains(&pool),
        "the pool width stays in 2..=12 (Win 1 formula)"
    );

    // ---- Synthetic per-format cold decode cost (always available) ---------------------------
    const SYN: u32 = 2048;
    let jpeg = fixture_jpeg(SYN);
    time_ms("jpeg_2048_full_res_decode", 10, || {
        let _ = std::hint::black_box(image::load_from_memory(&jpeg).map(|i| i.to_rgba8()));
    });
    time_ms("jpeg_2048_to_256_decoded_at_scale", 10, || {
        let _ = std::hint::black_box(crate::media::decode::decode_any_rgba(
            &jpeg,
            "image/jpeg",
            256,
        ));
    });
    let mut png_img = image::RgbImage::new(SYN, SYN);
    for (x, y, p) in png_img.enumerate_pixels_mut() {
        *p = image::Rgb([(x % 256) as u8, (y % 256) as u8, 70]);
    }
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(png_img)
        .write_to(&mut png, image::ImageFormat::Png)
        .expect("encode synthetic png");
    let png = png.into_inner();
    time_ms("png_2048_full_res_decode", 10, || {
        let _ = std::hint::black_box(image::load_from_memory(&png).map(|i| i.to_rgba8()));
    });
}

/// PR gate (task 5b, NEW coverage): format-parity across every raster the `image` path supports
/// (JPEG, PNG, WebP) plus JXL, decoded through the SAME entry points the other benches in this
/// file use (`decode_image_rgba` for the `image`-crate formats, `crate::media::decode::
/// decode_jxl_rgba` for JXL) -- not a second decode path. For each format this asserts, UNCONDI-
/// TIONALLY (structural correctness invariants, never release-gated): the decoded dims match
/// what was encoded, the RGBA buffer length is exactly `w*h*4`, and a KNOWN corner pixel -- EXACT
/// for the three lossless formats (PNG/WebP/JXL, whose fixtures share one red/green/blue/yellow
/// quadrant scheme, see [`quadrant_rgba`]), within a generous per-channel tolerance for JPEG
/// (DCT quantization at the default encoder quality -- the `image` crate's JPEG encoder uses
/// 4:4:4, no chroma subsampling -- shifts individual pixel values even on `fixture_jpeg`'s
/// smooth gradient; the tolerance only guards a catastrophic decode -- wrong channel order, a
/// flat wrong color, a short buffer -- never a byte-exact regression a lossy codec cannot
/// promise).
///
/// Then a LIGHT routing/truncation smoke, not a duplicate of `media::decode::tests`' own
/// `decode_kind_routes_each_format_to_its_decoder` / `decode_jxl_rgba_errs_on_truncated_bytes_
/// without_panicking` (which already assert those unconditionally at the unit level): AVIF/HEIC/
/// unknown route to `Decode::Broken` and are never fetched (`is_decodable` is false), and a
/// truncated `tiny.jxl` (`&bytes[..8]`) returns `Err`, never panics or hangs.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_decode_formats_parity() {
    use crate::media::decode::{Decode, decode_jxl_rgba, decode_kind, is_decodable};
    use soul_player_host::ImageFormat;

    const PX: u32 = 64;
    // JPEG is lossy (DCT quantization at the default encoder quality; the `image` crate's
    // JPEG encoder uses 4:4:4, no chroma subsampling): even `fixture_jpeg`'s smooth per-pixel
    // gradient does not round-trip byte-exact. Generous enough to absorb that, tight enough to
    // still catch a wrong-channel/garbage/flat-color decode.
    const JPEG_TOL: u8 = 24;

    // ---- JPEG: lossy, approximate corner pixel -------------------------------------------------
    {
        let bytes = fixture_jpeg(PX);
        let (w, h, rgba) = decode_image_rgba(&bytes).expect("jpeg fixture decodes");
        assert_eq!((w, h), (PX, PX), "jpeg decode preserves the encoded dims");
        assert_eq!(rgba.len(), (w * h * 4) as usize, "rgba length == w*h*4");
        let corner: [u8; 4] = rgba[..4].try_into().expect("at least 4 bytes");
        let want = [0u8, 0, 128, 255]; // fixture_jpeg's pixel(0, 0) == Rgb([0, 0, 128])
        for (i, (&got, &want)) in corner.iter().zip(want.iter()).enumerate() {
            assert!(
                got.abs_diff(want) <= JPEG_TOL,
                "jpeg corner pixel channel {i}: got {got}, want ~{want} (+/-{JPEG_TOL}, lossy)"
            );
        }
        crate::perf!("decode", "jpeg_parity", ok = 1.0);
    }

    // ---- PNG: lossless, exact corner pixel -----------------------------------------------------
    {
        let bytes = fixture_png(PX);
        let (w, h, rgba) = decode_image_rgba(&bytes).expect("png fixture decodes");
        assert_eq!((w, h), (PX, PX), "png decode preserves the encoded dims");
        assert_eq!(rgba.len(), (w * h * 4) as usize, "rgba length == w*h*4");
        let corner: [u8; 4] = rgba[..4].try_into().expect("at least 4 bytes");
        assert_eq!(
            corner,
            [255, 0, 0, 255],
            "png corner pixel is exact (lossless)"
        );
        crate::perf!("decode", "png_parity", ok = 1.0);
    }

    // ---- WebP: lossless (VP8L), exact corner pixel --------------------------------------------
    {
        let bytes = fixture_webp(PX);
        let (w, h, rgba) = decode_image_rgba(&bytes).expect("webp fixture decodes");
        assert_eq!((w, h), (PX, PX), "webp decode preserves the encoded dims");
        assert_eq!(rgba.len(), (w * h * 4) as usize, "rgba length == w*h*4");
        let corner: [u8; 4] = rgba[..4].try_into().expect("at least 4 bytes");
        assert_eq!(
            corner,
            [255, 0, 0, 255],
            "webp corner pixel is exact (lossless VP8L)"
        );
        crate::perf!("decode", "webp_parity", ok = 1.0);
    }

    // ---- JXL: the committed tiny fixture, lossless, pinned corner pixel ------------------------
    {
        let bytes = fixture_jxl();
        let (w, h, rgba) = decode_jxl_rgba(&bytes).expect("jxl fixture decodes");
        assert_eq!((w, h), (2, 2), "the tiny jxl fixture is 2x2");
        assert_eq!(rgba.len(), (w * h * 4) as usize, "rgba length == w*h*4");
        let corner: [u8; 4] = rgba[..4].try_into().expect("at least 4 bytes");
        assert_eq!(
            corner,
            [255, 0, 0, 255],
            "jxl corner pixel is exact (lossless; pinned in media::decode::tests)"
        );
        crate::perf!("decode", "jxl_parity", ok = 1.0);
    }

    // ---- Routing/truncation smoke (light; the unconditional unit coverage lives in media::decode) --
    for fmt in [ImageFormat::Avif, ImageFormat::Heic] {
        assert_eq!(
            decode_kind(Some(fmt)),
            Decode::Broken,
            "{fmt:?} has no in-tree decoder; routes to the broken placeholder"
        );
        assert!(
            !is_decodable(Some(fmt), None),
            "{fmt:?} is never fetched/decoded"
        );
    }
    assert_eq!(
        decode_kind(None),
        Decode::Broken,
        "an unknown format routes to the broken placeholder"
    );
    let truncated = &fixture_jxl()[..8];
    assert!(
        decode_jxl_rgba(truncated).is_err(),
        "a truncated jxl Errs, never panics or hangs"
    );
    crate::perf!("decode", "routing_truncation_smoke", ok = 1.0);
}

/// PR gate (task 5b, NEW coverage): the tiered decode-to-tier path (`crate::media::decode::
/// decode_any_rgba`, the same unified entry `decode_any_downscales_a_jpeg_cover_to_tier` unit-
/// tests and `bench_pr_decode_parity`'s `jpeg_2048_to_256_decoded_at_scale` times) NEVER upscales
/// and ALWAYS lands within the requested tier: a LARGE synthetic JPEG decoded at a SMALL `max_px`
/// tier comes back with its long edge `<= max_px` and never larger than the source in either
/// dimension. Asserted UNCONDITIONALLY (a structural invariant, not a timing ratio).
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_decode_downsample() {
    use crate::media::decode::{Produced, decode_any_rgba};

    const SRC: u32 = 2048;
    const TIER: u32 = 256;
    let jpeg = fixture_jpeg(SRC);
    match decode_any_rgba(&jpeg, "image/jpeg", TIER) {
        Produced::Rgba { w, h, rgba } => {
            assert!(
                w.max(h) <= TIER,
                "downscaled to the {TIER}px tier, got {w}x{h}"
            );
            assert!(
                w <= SRC && h <= SRC,
                "a downscale never upscales past the source ({w}x{h} vs {SRC}x{SRC})"
            );
            assert_eq!(rgba.len(), (w * h * 4) as usize, "rgba length == w*h*4");
            crate::perf!("decode", "downsample_out_px", px = f64::from(w.max(h)));
        }
        Produced::Encoded { .. } => panic!(
            "expected Rgba, got Encoded (decode_any_rgba's re-encode path, never taken for a tier request)"
        ),
        Produced::Failed => panic!("expected the large synthetic jpeg to decode-at-scale"),
    }
}

/// PR gate (task 5b, NEW coverage): `alloc_probe` on ONE cold decode (the same probe
/// `bench_real_decode`'s `cover_decode_alloc`/`scan_jxl_decode_alloc` use against the real
/// library), reported here against the synthetic `fixture_jpeg` so it runs with no library
/// present. Print-only by default (allocation counts are not a sound cross-machine/version
/// regression gate), plus one sanity assert that the probe is actually wired (a real decode must
/// allocate at least once; a stuck-at-zero probe would silently stop measuring anything).
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_decode_alloc() {
    const PX: u32 = 512;
    let bytes = fixture_jpeg(PX);
    let (decoded, probe) = alloc_probe::measure(|| std::hint::black_box(decode_image_rgba(&bytes)));
    assert!(
        decoded.is_some(),
        "the cold decode under measurement must succeed"
    );
    assert!(
        probe.allocs > 0,
        "a real cold decode allocates at least one buffer (sanity on the probe wiring)"
    );
    crate::perf!("decode", "cold_alloc", allocs = probe.allocs as f64);
    crate::perf!("decode", "cold_alloc", mb = probe.bytes as f64 / 1e6);
}

// ---- Real-library helpers -----------------------------------------------------------------

/// The on-disk library root the real benches read, or `None` (printing a skip line) when it
/// is absent. `SOUL_MEDIA_BENCH_LIB` overrides the default `E:\audio-library`.
fn bench_lib_root() -> Option<PathBuf> {
    let root = std::env::var_os("SOUL_MEDIA_BENCH_LIB")
        .map_or_else(|| PathBuf::from("E:/audio-library"), PathBuf::from);
    if root.is_dir() {
        Some(root)
    } else {
        println!(
            "[bench] SKIP: {} is absent (set SOUL_MEDIA_BENCH_LIB to a library root to run it)",
            root.display()
        );
        None
    }
}

fn ext_lower(p: &Path) -> String {
    p.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn is_jxl(p: &Path) -> bool {
    ext_lower(p) == "jxl"
}

/// A front-cover-ish raster: a `cover`/`front`/`folder` JPEG/PNG/WebP. Deliberately inclusive
/// (`contains`) so disc-prefixed names (`Disc 1 - front.jpg`) count; the benches pick the
/// LARGEST match, which is the full-res album front cover (the tile pain point).
fn is_cover(p: &Path) -> bool {
    let stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext_lower(p).as_str(), "jpg" | "jpeg" | "png" | "webp")
        && (stem.contains("cover") || stem.contains("front") || stem == "folder")
}

/// Recursively collect every image path under `root` (read-only walk; opens nothing for write).
fn walk_images(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() {
                stack.push(p);
            } else if matches!(
                ext_lower(&p).as_str(),
                "jxl" | "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "tiff"
            ) {
                out.push(p);
            }
        }
    }
    out
}

fn file_len(p: &Path) -> u64 {
    std::fs::metadata(p).map_or(0, |m| m.len())
}

/// Decode a built-in raster (JPEG/PNG/WebP/...) to RGBA8 via the `image` crate: the same
/// decode Rune's `ImageCache` performs internally, measured here with no GPU upload.
fn decode_image_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory(bytes).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    Some((w, h, rgba.into_raw()))
}

/// Downscale RGBA so the longest side <= `max_px` (mirrors `media::decode::downscale_rgba`; the
/// scan thumb/full tiers run this after a full JXL decode). Never upscales.
fn downscale_to(w: u32, h: u32, rgba: Vec<u8>, max_px: u32) -> (u32, u32, Vec<u8>) {
    let longest = w.max(h);
    if longest <= max_px || longest == 0 {
        return (w, h, rgba);
    }
    let Some(img) = image::RgbaImage::from_raw(w, h, rgba) else {
        return (w, h, Vec::new());
    };
    let scale = max_px as f32 / longest as f32;
    let nw = (w as f32 * scale).round().max(1.0) as u32;
    let nh = (h as f32 * scale).round().max(1.0) as u32;
    let small = image::imageops::thumbnail(&img, nw, nh);
    (nw, nh, small.into_raw())
}

/// (min, median) ms of a sample (ascending), the house report for a "few runs".
fn min_median(times: &[f64]) -> (f64, f64) {
    let mut v = times.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let min = v.first().copied().unwrap_or(0.0);
    let med = v.get(v.len() / 2).copied().unwrap_or(0.0);
    (min, med)
}

/// Run `f` (one cold decode, returning the decoded `(w, h, rgba_len)`) `runs` times and emit
/// `PERF decode/<name>` min/median-ms + decoded-size lines (via [`crate::perf!`]), plus a
/// `println!` of the decoded `(w, h)` for human context. `name` must already be perf-line-safe
/// (no whitespace).
fn bench_cold(name: &str, runs: u32, mut f: impl FnMut() -> Option<(u32, u32, usize)>) {
    let mut times = Vec::with_capacity(runs as usize);
    let mut last = None;
    for _ in 0..runs {
        let t = Instant::now();
        let r = std::hint::black_box(f());
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        last = r;
    }
    match last {
        Some((w, h, len)) => {
            let (min, med) = min_median(&times);
            println!("[bench] {name}: {w}x{h} decoded");
            crate::perf!("decode", name, mb = len as f64 / 1e6, n = u64::from(runs));
            crate::perf!("decode", name, cold_min_ms = min, n = u64::from(runs));
            crate::perf!("decode", name, cold_median_ms = med, n = u64::from(runs));
        }
        None => println!("[bench] {name}: decode FAILED / no fixture"),
    }
}

/// The warm in-memory hit: once a tier is decoded, a redraw serves the cached handle. Model
/// it as an `Arc<[u8]>` clone out of a map (what the real byte-budgeted LRU does with a
/// cheap `rune::Image` handle clone) to contrast cold-decode ms against warm-hit sub-us, emitted
/// as a `PERF decode/<name>` line (via [`crate::perf!`]). `name` must already be perf-line-safe.
fn bench_warm_hit(name: &str, rgba: &Arc<[u8]>) {
    use std::collections::HashMap;
    let mut mem: HashMap<&str, Arc<[u8]>> = HashMap::new();
    mem.insert(name, rgba.clone());
    let iters = 1_000_000u32;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = std::hint::black_box(mem.get(name).cloned());
    }
    let us = t.elapsed().as_secs_f64() * 1e6 / f64::from(iters);
    crate::perf!("decode", name, warm_us_per_hit = us, n = u64::from(iters));
}

// ---- Real-library benches -----------------------------------------------------------------

/// Per-source x tier COLD decode baseline against the REAL library, decode-only (no GPU):
///   * cover  -- full-res JPEG/PNG decode, no downscale (today's `ArtCache` path for a tile);
///   * artist -- the generated-avatar render + decode (art-less artists; with art they ride
///     the same cover path above);
///   * scan-thumb -- a full JXL decode of the largest booklet, downscaled to ~256px;
///   * scan-full  -- the same full JXL decode, downscaled to a ~2048px viewer page.
///
/// Each reports min/median over a few runs plus the decoded dimensions, the two headline pain
/// points are called out explicitly, and `alloc_probe` records what one cold decode allocates.
/// Self-skips (prints a SKIP line) when `SOUL_MEDIA_BENCH_LIB` is absent.
#[test]
#[ignore = "release benchmark; needs E:\\audio-library; run with --release -- --ignored --nocapture"]
fn bench_real_decode() {
    let Some(root) = bench_lib_root() else {
        return;
    };
    const RUNS: u32 = 5;
    let images = walk_images(&root);
    println!(
        "[bench] library {} -- {} image files",
        root.display(),
        images.len()
    );

    // ---- Cover: the largest front cover, decoded full-res for a small tile -----------------
    if let Some(cover) = images
        .iter()
        .filter(|p| is_cover(p))
        .max_by_key(|p| file_len(p))
    {
        let bytes = std::fs::read(cover).unwrap_or_default();
        println!(
            "[bench] PAIN cover (full-res for a tile): {} ({:.1} MB on disk)",
            cover.file_name().and_then(|s| s.to_str()).unwrap_or("?"),
            bytes.len() as f64 / 1e6
        );
        bench_cold("cover_decode_full_res", RUNS, || {
            decode_image_rgba(&bytes).map(|(w, h, r)| (w, h, r.len()))
        });
        let (_, probe) = alloc_probe::measure(|| std::hint::black_box(decode_image_rgba(&bytes)));
        crate::perf!("decode", "cover_decode_alloc", allocs = probe.allocs as f64);
        crate::perf!(
            "decode",
            "cover_decode_alloc",
            mb = probe.bytes as f64 / 1e6
        );
        if let Some((_, _, rgba)) = decode_image_rgba(&bytes) {
            bench_warm_hit("cover_warm_hit", &Arc::from(rgba.into_boxed_slice()));
        }
    } else {
        println!("[bench] no cover-named raster found; skipping cover tier");
    }

    // ---- Artist: the generated avatar (art-less artist) render + decode --------------------
    {
        let seed = 0x5EED_A17A_u64;
        let png = soul_player_host::generated_cover::render_png(seed, 256);
        println!(
            "[bench] artist (generated avatar seed {seed:#x}): {:.1} KB png",
            png.len() as f64 / 1e3
        );
        bench_cold("artist_generated_render_decode_256", RUNS, || {
            let png = soul_player_host::generated_cover::render_png(seed, 256);
            decode_image_rgba(&png).map(|(w, h, r)| (w, h, r.len()))
        });
    }

    // ---- Scans: the largest JXL booklet, full-decoded then downscaled per tier -------------
    if let Some(jxl) = images
        .iter()
        .filter(|p| is_jxl(p))
        .max_by_key(|p| file_len(p))
    {
        let bytes = std::fs::read(jxl).unwrap_or_default();
        match crate::media::decode::decode_jxl_rgba(&bytes) {
            Ok((sw, sh, _)) => {
                println!(
                    "[bench] PAIN scan booklet (JXL, no reduced-res decode): {} -- {sw}x{sh} source, {:.1} MB on disk",
                    jxl.file_name().and_then(|s| s.to_str()).unwrap_or("?"),
                    bytes.len() as f64 / 1e6
                );
                // The headline: jxl-oxide decodes the whole 4500x2700 image even for a 256px
                // thumb (PR #505's reduced-res decode is unmerged), so this is the scan cost.
                bench_cold("scan_jxl_decode_full_source_res", RUNS, || {
                    crate::media::decode::decode_jxl_rgba(&bytes)
                        .ok()
                        .map(|(w, h, r)| (w, h, r.len()))
                });
                bench_cold("scan_thumb_full_decode_downscale_256", RUNS, || {
                    let (w, h, rgba) = crate::media::decode::decode_jxl_rgba(&bytes).ok()?;
                    let (tw, th, t) = downscale_to(w, h, rgba, 256);
                    Some((tw, th, t.len()))
                });
                bench_cold("scan_full_decode_downscale_2048", RUNS, || {
                    let (w, h, rgba) = crate::media::decode::decode_jxl_rgba(&bytes).ok()?;
                    let (fw, fh, f) = downscale_to(w, h, rgba, 2048);
                    Some((fw, fh, f.len()))
                });
                let (_, probe) = alloc_probe::measure(|| {
                    std::hint::black_box(crate::media::decode::decode_jxl_rgba(&bytes).ok())
                });
                crate::perf!(
                    "decode",
                    "scan_jxl_decode_alloc",
                    allocs = probe.allocs as f64
                );
                crate::perf!(
                    "decode",
                    "scan_jxl_decode_alloc",
                    mb = probe.bytes as f64 / 1e6
                );
                if let Ok((w, h, rgba)) = crate::media::decode::decode_jxl_rgba(&bytes) {
                    let (_, _, t) = downscale_to(w, h, rgba, 256);
                    bench_warm_hit("scan_thumb_warm_hit", &Arc::from(t.into_boxed_slice()));
                }
            }
            Err(e) => println!(
                "[bench] largest JXL {} failed to decode: {e}",
                jxl.display()
            ),
        }
    } else {
        println!("[bench] no JXL scan found; skipping scan tiers");
    }
}

/// Decode throughput at a few worker-pool sizes: a batch of real JXL booklets decoded on
/// 1/2/4/6 pure-CPU workers (no GPU), reporting wall time, images/sec and the speedup over
/// single-thread. This is the parallel denominator `bench_pr_decode_parallel` is the single-
/// thread half of. Self-skips (prints a SKIP line) when `SOUL_MEDIA_BENCH_LIB` is absent.
#[test]
#[ignore = "release benchmark; needs E:\\audio-library; run with --release -- --ignored --nocapture"]
fn bench_real_decode_throughput() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let Some(root) = bench_lib_root() else {
        return;
    };
    let mut jxls: Vec<PathBuf> = walk_images(&root)
        .into_iter()
        .filter(|p| is_jxl(p))
        .collect();
    jxls.sort_by_key(|b| std::cmp::Reverse(file_len(b)));
    jxls.truncate(12);
    if jxls.is_empty() {
        println!("[bench] no JXL scans found; skipping throughput");
        return;
    }
    let batch: Vec<Arc<[u8]>> = jxls
        .iter()
        .filter_map(|p| {
            std::fs::read(p)
                .ok()
                .map(|b| Arc::from(b.into_boxed_slice()))
        })
        .collect();
    let total_mb: f64 = batch.iter().map(|b| b.len() as f64).sum::<f64>() / 1e6;
    println!(
        "[bench] throughput batch: {} JXL booklets, {total_mb:.1} MB total encoded",
        batch.len()
    );

    let mut single_ms = 0.0_f64;
    for &workers in &[1usize, 2, 4, 6] {
        let next = AtomicUsize::new(0);
        let t = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..workers {
                let next = &next;
                let batch = &batch;
                s.spawn(move || {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= batch.len() {
                            break;
                        }
                        let _ =
                            std::hint::black_box(crate::media::decode::decode_jxl_rgba(&batch[i]));
                    }
                });
            }
        });
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        if workers == 1 {
            single_ms = ms;
        }
        let name = format!("throughput_pool{workers}");
        crate::perf!("decode", &name, total_ms = ms, n = batch.len() as u64);
        crate::perf!(
            "decode",
            &name,
            ms_per_img = ms / batch.len() as f64,
            n = batch.len() as u64
        );
        crate::perf!(
            "decode",
            &name,
            img_per_s = batch.len() as f64 / (ms / 1000.0),
            n = batch.len() as u64
        );
        crate::perf!(
            "decode",
            &name,
            speedup_vs_single = if ms > 0.0 { single_ms / ms } else { 0.0 },
            n = batch.len() as u64
        );
    }
}

/// The scan-thumb disk-cache headline, measured on the largest REAL JXL booklet: the scan-thumb
/// path goes from a full-JXL decode on EVERY view to a one-time decode that writes the disk thumb
/// cache, after which every later view and every restart is a sub-millisecond disk read + an
/// instant ThumbHash placeholder. Decode once (writes disk), read forever. Reports three numbers
/// through the REAL module primitives (`media::decode::decode_jxl_rgba`,
/// `media::disk::DiskThumbCache`, `media::disk::thumbhash_of`/`placeholder_rgba`): the COLD
/// full-JXL decode+downscale, the WARM disk read (the win), and the placeholder decode latency.
/// Reads E: only; writes a tempdir thumb cache it deletes. The end-to-end "a fresh MediaCache
/// serves disk without re-decoding" guarantee is asserted by the `media` unit test
/// `disk_cache_survives_a_fresh_media_cache_and_skips_the_second_decode`. Self-skips (prints a
/// SKIP line) when `SOUL_MEDIA_BENCH_LIB` is absent.
#[test]
#[ignore = "release benchmark; needs E:\\audio-library; run with --release -- --ignored --nocapture"]
fn bench_real_decode_scan_disk_hit() {
    let Some(root) = bench_lib_root() else {
        return;
    };
    let Some(jxl) = walk_images(&root)
        .into_iter()
        .filter(|p| is_jxl(p))
        .max_by_key(|p| file_len(p))
    else {
        println!("[bench] no JXL scan found; skipping scan disk-hit bench");
        return;
    };
    let bytes = std::fs::read(&jxl).unwrap_or_default();
    const RUNS: u32 = 5;
    const THUMB_PX: u32 = 256;

    // (1) COLD: the full JXL decode + downscale to a 256px grid thumb, the per-view cost today.
    println!(
        "[bench] scan disk-hit source: {} ({:.1} MB on disk)",
        jxl.file_name().and_then(|s| s.to_str()).unwrap_or("?"),
        bytes.len() as f64 / 1e6
    );
    bench_cold("scan_thumb_cold_full_decode_downscale_256", RUNS, || {
        let (w, h, rgba) = crate::media::decode::decode_jxl_rgba(&bytes).ok()?;
        let (tw, th, t) = crate::media::decode::downscale_rgba(w, h, rgba, THUMB_PX);
        Some((tw, th, t.len()))
    });

    // Decode once to obtain the thumb + its ThumbHash sidecar, then write a REAL disk entry (what
    // the worker does on the first view in production).
    let Ok((w, h, rgba)) = crate::media::decode::decode_jxl_rgba(&bytes) else {
        println!("[bench] largest JXL failed to decode; skipping disk-hit measurement");
        return;
    };
    let (tw, th, thumb) = crate::media::decode::downscale_rgba(w, h, rgba, THUMB_PX);
    // ThumbHash wants a <=100px source, matching `persist_thumb`.
    let (hw, hh, hrgba) = crate::media::decode::downscale_rgba(tw, th, thumb.clone(), 100);
    let hash = crate::media::disk::thumbhash_of(&hrgba, hw, hh);
    let disk_root = std::env::temp_dir().join(format!("soul-scan-diskhit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&disk_root);
    let disk = crate::media::disk::DiskThumbCache::open(disk_root.clone());
    let stamp: u64 = 0x5CA4_D15C; // a fixed content stamp for the measurement entry
    disk.put(stamp, tw, th, &thumb, &hash);

    // (2) WARM: read the stored thumb back, exactly what `try_disk` does on a later view / restart
    // (a `std::fs::read` of the small thumb; no JXL decode). This is the lever.
    bench_cold("scan_thumb_warm_disk_read", 50, || {
        let (gw, gh, grgba, _hash) = disk.get(stamp)?;
        Some((gw, gh, grgba.len()))
    });

    // (3) Placeholder latency: the ThumbHash -> ~32px blurred RGBA shown instantly under a still
    // loading scan. Decoded from the disk sidecar, so it is available on the very first disk hit.
    bench_cold("scan_placeholder_thumbhash_to_rgba", 50, || {
        let (pw, ph, prgba) = crate::media::disk::placeholder_rgba(&hash)?;
        Some((pw, ph, prgba.len()))
    });

    println!(
        "[bench] scan disk-hit HEADLINE: first view decodes the full JXL once (writes the disk \
         thumb above), every later view + restart is the WARM disk read (no JXL decode), with the \
         ThumbHash placeholder available instantly"
    );
    let _ = std::fs::remove_dir_all(&disk_root);
}

/// The real-library HALF of the old combined `bench_decoder_perf` (decoder-perf Resp-F), split
/// from the always-run synthetic parity half (`bench_pr_decode_parity` above): measures the
/// headline on the ACTUAL pain -- a full-res JXL scan decoded single-threaded (the grid path) vs
/// with the rayon runner (the viewer path), the ~5-6x the decoder swap buys; the largest JPEG
/// cover full-res vs decoded-at-scale; and the cold scan-grid fill at pool=6 vs pool=12 (Win 1
/// pool-size sensitivity). Self-skips (prints a SKIP line) when `SOUL_MEDIA_BENCH_LIB` is absent.
#[test]
#[ignore = "release benchmark; needs E:\\audio-library; run with --release -- --ignored --nocapture"]
fn bench_real_decode_fullres() {
    use crate::media::decode::{
        Produced, decode_any_rgba, decode_jxl_rgba, decode_jxl_rgba_parallel,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    // The median-ms of `runs` cold decodes of `f` (house min/median style), for an explicit speedup.
    let median_ms = |runs: u32, f: &mut dyn FnMut()| -> f64 {
        let mut times = Vec::with_capacity(runs as usize);
        for _ in 0..runs {
            let t = Instant::now();
            f();
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        min_median(&times).1
    };

    let Some(root) = bench_lib_root() else {
        return;
    };
    let images = walk_images(&root);
    println!(
        "[bench] library {} -- {} image files",
        root.display(),
        images.len()
    );

    // The headline: a full-res JXL scan decoded single-threaded (grid) vs with the rayon runner
    // (viewer). This is the ~5-6x the jxl-oxide -> jxl swap + runner buys on one image.
    if let Some(jxl) = images
        .iter()
        .filter(|p| is_jxl(p))
        .max_by_key(|p| file_len(p))
    {
        let bytes = std::fs::read(jxl).unwrap_or_default();
        match decode_jxl_rgba(&bytes) {
            Ok((w, h, _)) => {
                println!(
                    "[bench] PAIN JXL scan: {} -- {w}x{h} source, {:.1} MB on disk",
                    jxl.file_name().and_then(|s| s.to_str()).unwrap_or("?"),
                    bytes.len() as f64 / 1e6
                );
                bench_cold("jxl_scan_single_threaded_grid", 5, || {
                    decode_jxl_rgba(&bytes)
                        .ok()
                        .map(|(w, h, r)| (w, h, r.len()))
                });
                bench_cold("jxl_scan_rayon_runner_viewer", 5, || {
                    decode_jxl_rgba_parallel(&bytes)
                        .ok()
                        .map(|(w, h, r)| (w, h, r.len()))
                });
                let st = median_ms(5, &mut || {
                    let _ = std::hint::black_box(decode_jxl_rgba(&bytes));
                });
                let par = median_ms(5, &mut || {
                    let _ = std::hint::black_box(decode_jxl_rgba_parallel(&bytes));
                });
                crate::perf!("decode", "jxl_headline_single_ms", ms = st);
                crate::perf!("decode", "jxl_headline_rayon_ms", ms = par);
                crate::perf!(
                    "decode",
                    "jxl_headline_speedup",
                    ratio = st / par.max(f64::MIN_POSITIVE)
                );
            }
            Err(e) => println!("[bench] largest JXL failed to decode: {e}"),
        }
    } else {
        println!("[bench] no JXL scan found; skipping the JXL headline");
    }

    // JPEG cover: full-res (image/zune-jpeg) vs decoded-at-scale to a 256px tile (Win 3).
    if let Some(cover) = images
        .iter()
        .filter(|p| is_cover(p) && ext_lower(p).starts_with("jp"))
        .max_by_key(|p| file_len(p))
    {
        let bytes = std::fs::read(cover).unwrap_or_default();
        println!(
            "[bench] JPEG cover: {} ({:.1} MB on disk)",
            cover.file_name().and_then(|s| s.to_str()).unwrap_or("?"),
            bytes.len() as f64 / 1e6
        );
        bench_cold("jpeg_cover_full_res", 5, || {
            decode_image_rgba(&bytes).map(|(w, h, r)| (w, h, r.len()))
        });
        bench_cold(
            "jpeg_cover_decoded_at_scale_256",
            5,
            || match decode_any_rgba(&bytes, "image/jpeg", 256) {
                Produced::Rgba { w, h, rgba } => Some((w, h, rgba.len())),
                _ => None,
            },
        );
        let full = median_ms(5, &mut || {
            let _ = std::hint::black_box(decode_image_rgba(&bytes));
        });
        let scaled = median_ms(5, &mut || {
            let _ = std::hint::black_box(decode_any_rgba(&bytes, "image/jpeg", 256));
        });
        crate::perf!("decode", "jpeg_cover_win3_full_ms", ms = full);
        crate::perf!("decode", "jpeg_cover_win3_scaled_ms", ms = scaled);
        crate::perf!(
            "decode",
            "jpeg_cover_win3_speedup",
            ratio = full / scaled.max(f64::MIN_POSITIVE)
        );
    } else {
        println!("[bench] no JPEG cover found; skipping the JPEG decode-at-scale comparison");
    }

    // Pool-size sensitivity (Win 1): the richest JXL batch cold-filled single-threaded per worker,
    // at the OLD flat ceiling (pool=6) vs the NEW one (pool=12). Each decode is single-threaded, so
    // this isolates the throughput the extra pool workers buy on a grid of different scans.
    let mut jxls: Vec<PathBuf> = images.iter().filter(|p| is_jxl(p)).cloned().collect();
    jxls.sort_by_key(|b| std::cmp::Reverse(file_len(b)));
    jxls.truncate(24);
    if jxls.is_empty() {
        println!("[bench] no JXL batch for the pool-size sensitivity sweep");
        return;
    }
    let batch: Vec<Arc<[u8]>> = jxls
        .iter()
        .filter_map(|p| {
            std::fs::read(p)
                .ok()
                .map(|b| Arc::from(b.into_boxed_slice()))
        })
        .collect();
    let fill = |workers: usize| -> std::time::Duration {
        let next = AtomicUsize::new(0);
        let t = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..workers {
                let next = &next;
                let batch = &batch;
                s.spawn(move || {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= batch.len() {
                            break;
                        }
                        let _ = std::hint::black_box(decode_jxl_rgba(&batch[i]));
                    }
                });
            }
        });
        t.elapsed()
    };
    let at6 = fill(6);
    let at12 = fill(12);
    crate::perf!(
        "decode",
        "pool_sensitivity_pool6_ms",
        ms = at6.as_secs_f64() * 1000.0,
        n = batch.len() as u64
    );
    crate::perf!(
        "decode",
        "pool_sensitivity_pool12_ms",
        ms = at12.as_secs_f64() * 1000.0,
        n = batch.len() as u64
    );
    crate::perf!(
        "decode",
        "pool_sensitivity_speedup",
        ratio = at6.as_secs_f64() / at12.as_secs_f64().max(f64::MIN_POSITIVE),
        n = batch.len() as u64
    );
}
