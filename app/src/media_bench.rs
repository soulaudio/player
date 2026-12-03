//! RELEASE decode benchmarks for the app's cover-art path.
//!
//! Run with `--release -- --ignored --nocapture`. These never assert timings; they print
//! per-source/tier numbers so a before/after comparison stays reproducible. Mirrors the
//! repo's `#[ignore]` + `alloc_probe` bench convention (there is no criterion). Build in
//! release: an unoptimized debug decode is 10-100x off.
//!
//! The old-pipeline baselines (JXL scan decode, the disk thumb cache, the real-library
//! sweeps) were retired alongside `media::decode`/`media::disk` once production moved onto
//! core's `soul-audio-media::MediaStore`. What remains compares today's cover path: the
//! rune-native `ImageCache::load_mime` baseline (`bench_cover_decode`) against the
//! `media_v2` wrapper's `image_from_path` (`bench_cover_decode_media`), cold and warm.
#![cfg(test)]

use std::time::Instant;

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

/// Time `iters` runs of `f`, print the per-iter mean, return total ms.
pub(crate) fn time_ms(label: &str, iters: u32, mut f: impl FnMut()) -> f64 {
    let t = Instant::now();
    for _ in 0..iters {
        f();
    }
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    println!(
        "[bench] {label}: {iters} iters, {:.3} ms/iter, {ms:.1} ms total",
        ms / iters as f64
    );
    ms
}

#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_cover_decode() {
    // BASELINE of today's cover path: rune ImageCache::load_mime (PNG/JPEG only), full-res,
    // no downscale; see `bench_cover_decode_media` below for the media_v2 wrapper comparison.
    let waker: rune::Waker = std::sync::Arc::new(|| {});
    let cache = rune::ImageCache::new(waker);
    let jpeg = fixture_jpeg(1024);
    time_ms("cover_decode cold (rune load_mime, full-res)", 50, || {
        let img = cache.load_mime(jpeg.clone(), "image/jpeg", 160.0, 2.0);
        let _ = std::hint::black_box(img.wait());
    });
}

#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_cover_decode_media() {
    // AFTER: today's cover path routed through the media wrapper. A path-keyed cover (a
    // playlist custom cover / file-path hero) decodes SYNCHRONOUSLY via `image_from_path`
    // (core offers no async arbitrary-path request) down to the 320px tile (Thumb) size,
    // instead of the full-res rune `load_mime` the `bench_cover_decode` baseline above
    // measures. Disk caching is off under `cfg(test)`, so "cold" is a pure decode; "warm" is
    // a pure memory hit. `image_from_path` has no pool round-trip, so there is no `settle` to
    // pump here; the "cold" ms is the decode plus a `forget_path` eviction per iter.
    use crate::media::{CoreDisplaySize, MediaCacheV2};
    let dir = std::env::temp_dir().join(format!("soul-media-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cover.jpg");
    std::fs::write(&path, fixture_jpeg(1024)).unwrap();
    let want = CoreDisplaySize {
        px: 160.0,
        scale: 2.0,
    };

    let mut media = MediaCacheV2::new();
    media.wire(std::sync::Arc::new(|| {}));
    // Cold: `forget_path` drops the prior decode so each iter re-reads + re-decodes the 1024px
    // JPEG down to the 320px tile.
    time_ms("cover_decode cold (media module, tile-size)", 50, || {
        media.forget_path(&path);
        let _ = media.image_from_path(&path, want);
    });

    // Warm: decode once, then time pure memory hits (no file read, no decode).
    let _ = media.image_from_path(&path, want);
    time_ms("cover_decode warm (media memory hit)", 10_000, || {
        let f = media.image_from_path(&path, want);
        let _ = std::hint::black_box(f.full);
    });
    let _ = std::fs::remove_dir_all(&dir);
}
