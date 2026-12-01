//! RELEASE decode benchmarks for the unified media-loading slice (Task 1 baseline).
//!
//! Run with `--release -- --ignored --nocapture`. These never assert timings; they print
//! per-source/tier numbers so a before/after comparison (Tasks 4/5/7) is reproducible.
//! Mirrors the repo's `#[ignore]` + `alloc_probe` bench convention (there is no criterion).
//! Build in release: an unoptimized debug decode is 10-100x off.
//!
//! Two layers:
//!   * synthetic, fixture-only benches (`bench_jxl_decode`, `bench_cover_decode`,
//!     `bench_parallel_decode`) that always run and whose helpers (`fixture_jpeg`,
//!     `fixture_jxl`, `time_ms`) Tasks 4/5/7 reuse for their before/after variants; and
//!   * real-library benches (`bench_real_decode`, `bench_real_throughput`) that read the
//!     actual `E:\audio-library` (env `SOUL_MEDIA_BENCH_LIB`, default `E:\audio-library`)
//!     and measure the ACTUAL pain: a full-res JPEG XL booklet (~4500x2700) decoded for a
//!     256px scan thumb, and a cover decoded full-res for a tile.
//!
//! Decode is measured in isolation from any GPU upload: JPEG/PNG covers decode through the
//! `image` crate (the same decoder Rune's `ImageCache` drives internally) and JPEG XL scans
//! through `crate::media::decode::decode_jxl_rgba`, both pure-CPU, no window, no texture upload.
//! The real-library benches only ever READ files; they create/modify nothing under the lib.
#![cfg(test)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

// ---- Synthetic fixtures + timing (interface reused by Tasks 4/5/7) ------------------------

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
fn bench_jxl_decode() {
    let bytes = fixture_jxl();
    time_ms(
        "jxl_decode cold (media::decode::decode_jxl_rgba)",
        50,
        || {
            let _ = std::hint::black_box(
                crate::media::decode::decode_jxl_rgba(std::hint::black_box(&bytes)).unwrap(),
            );
        },
    );
}

#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_cover_decode() {
    // BASELINE of today's cover path: rune ImageCache::load_mime (PNG/JPEG only), full-res,
    // no downscale. Tasks 4/7 re-run this after the module and compare.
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
    // AFTER: today's cover path routed through the media module. A `CustomCover` reads the
    // file and decodes it DOWN to the 320px tile (Thumb) on the priority pool, instead of the
    // full-res rune `load_mime` the `bench_cover_decode` baseline above measures. Disk caching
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
    time_ms("cover_decode cold (media module, tile-size)", 50, || {
        media.forget_path(&path);
        let _ = media.image(MediaKey::CustomCover(path.clone()), &host, None, want);
        media.settle();
    });

    // Warm: decode once, then time pure memory hits (no file read, no decode).
    let _ = media.image(MediaKey::CustomCover(path.clone()), &host, None, want);
    media.settle();
    time_ms("cover_decode warm (media memory hit)", 10_000, || {
        let f = media.image(MediaKey::CustomCover(path.clone()), &host, None, want);
        let _ = std::hint::black_box(f.full);
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_parallel_decode() {
    // Throughput of N cold JXL decodes serialized vs the scan pool is measured in Task 5;
    // here record the single-thread cold-decode cost as the parallel-throughput denominator.
    let bytes = fixture_jxl();
    time_ms("jxl_decode x200 single-thread", 200, || {
        let _ = std::hint::black_box(crate::media::decode::decode_jxl_rgba(&bytes).unwrap());
    });
}

// ---- Real-library helpers -----------------------------------------------------------------

/// The on-disk library root the real benches read, or `None` (printing a skip line) when it
/// is absent. `SOUL_MEDIA_BENCH_LIB` overrides the default `E:\audio-library`.
fn bench_lib_root() -> Option<PathBuf> {
    let root = std::env::var_os("SOUL_MEDIA_BENCH_LIB")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("E:/audio-library"));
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
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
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

/// Run `f` (one cold decode, returning the decoded `(w, h, rgba_len)`) `runs` times and print
/// min/median ms plus the decoded dimensions.
fn bench_cold(label: &str, runs: u32, mut f: impl FnMut() -> Option<(u32, u32, usize)>) {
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
            println!(
                "[bench] {label}: {w}x{h} -> {} MB rgba | cold min {min:.1} ms, median {med:.1} ms ({runs} runs)",
                len as f64 / 1e6
            );
        }
        None => println!("[bench] {label}: decode FAILED / no fixture"),
    }
}

/// The warm in-memory hit: once a tier is decoded, a redraw serves the cached handle. Model
/// it as an `Arc<[u8]>` clone out of a map (what the real byte-budgeted LRU does with a
/// cheap `rune::Image` handle clone) to contrast cold-decode ms against warm-hit sub-us.
fn bench_warm_hit(label: &str, rgba: &Arc<[u8]>) {
    use std::collections::HashMap;
    let mut mem: HashMap<&str, Arc<[u8]>> = HashMap::new();
    mem.insert(label, rgba.clone());
    let iters = 1_000_000u32;
    let t = Instant::now();
    for _ in 0..iters {
        let _ = std::hint::black_box(mem.get(label).cloned());
    }
    let us = t.elapsed().as_secs_f64() * 1e6 / iters as f64;
    println!("[bench] {label} WARM in-memory hit: {us:.4} us/hit (handle clone, no decode)");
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
        bench_cold("cover decode full-res (image crate)", RUNS, || {
            decode_image_rgba(&bytes).map(|(w, h, r)| (w, h, r.len()))
        });
        let (_, probe) = alloc_probe::measure(|| std::hint::black_box(decode_image_rgba(&bytes)));
        println!(
            "[bench] cover decode allocates {} ops, {:.1} MB",
            probe.allocs,
            probe.bytes as f64 / 1e6
        );
        if let Some((_, _, rgba)) = decode_image_rgba(&bytes) {
            bench_warm_hit("cover", &Arc::from(rgba.into_boxed_slice()));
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
        bench_cold("artist generated render+decode (256px)", RUNS, || {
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
                bench_cold("scan JXL decode-only (full source res)", RUNS, || {
                    crate::media::decode::decode_jxl_rgba(&bytes)
                        .ok()
                        .map(|(w, h, r)| (w, h, r.len()))
                });
                bench_cold("scan-thumb (JXL full-decode + downscale 256)", RUNS, || {
                    let (w, h, rgba) = crate::media::decode::decode_jxl_rgba(&bytes).ok()?;
                    let (tw, th, t) = downscale_to(w, h, rgba, 256);
                    Some((tw, th, t.len()))
                });
                bench_cold("scan-full (JXL full-decode + downscale 2048)", RUNS, || {
                    let (w, h, rgba) = crate::media::decode::decode_jxl_rgba(&bytes).ok()?;
                    let (fw, fh, f) = downscale_to(w, h, rgba, 2048);
                    Some((fw, fh, f.len()))
                });
                let (_, probe) = alloc_probe::measure(|| {
                    std::hint::black_box(crate::media::decode::decode_jxl_rgba(&bytes).ok())
                });
                println!(
                    "[bench] scan JXL decode allocates {} ops, {:.1} MB",
                    probe.allocs,
                    probe.bytes as f64 / 1e6
                );
                if let Ok((w, h, rgba)) = crate::media::decode::decode_jxl_rgba(&bytes) {
                    let (_, _, t) = downscale_to(w, h, rgba, 256);
                    bench_warm_hit("scan-thumb", &Arc::from(t.into_boxed_slice()));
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
/// single-thread. This is the parallel denominator Task 5's priority pool improves on.
#[test]
#[ignore = "release benchmark; needs E:\\audio-library; run with --release -- --ignored --nocapture"]
fn bench_real_throughput() {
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

    let cores = std::thread::available_parallelism()
        .map(|p| p.get())
        .unwrap_or(4);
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
        println!(
            "[bench] pool={workers} ({} cores avail): {ms:.0} ms total, {:.1} ms/img, {:.1} img/s, {:.2}x vs single",
            cores,
            ms / batch.len() as f64,
            batch.len() as f64 / (ms / 1000.0),
            if ms > 0.0 { single_ms / ms } else { 0.0 }
        );
    }
}

/// The Task 5 headline, measured on the largest REAL JXL booklet: the scan-thumb path goes from a
/// full-JXL decode on EVERY view to a one-time decode that writes the disk thumb cache, after which
/// every later view and every restart is a sub-millisecond disk read + an instant ThumbHash
/// placeholder. Decode once (writes disk), read forever. Reports three numbers through the REAL
/// module primitives (`media::decode::decode_jxl_rgba`, `media::disk::DiskThumbCache`,
/// `media::disk::thumbhash_of`/`placeholder_rgba`): the COLD full-JXL decode+downscale, the WARM
/// disk read (the win), and the placeholder decode latency. Reads E: only; writes a tempdir thumb
/// cache it deletes. The end-to-end "a fresh MediaCache serves disk without re-decoding" guarantee
/// is asserted by the `media` unit test `disk_cache_survives_a_fresh_media_cache_and_skips_the_second_decode`.
#[test]
#[ignore = "release benchmark; needs E:\\audio-library; run with --release -- --ignored --nocapture"]
fn bench_scan_disk_hit() {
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
    bench_cold(
        "scan-thumb COLD (full JXL decode + downscale 256)",
        RUNS,
        || {
            let (w, h, rgba) = crate::media::decode::decode_jxl_rgba(&bytes).ok()?;
            let (tw, th, t) = crate::media::decode::downscale_rgba(w, h, rgba, THUMB_PX);
            Some((tw, th, t.len()))
        },
    );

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
    bench_cold("scan-thumb WARM (disk read, no decode)", 50, || {
        let (gw, gh, grgba, _hash) = disk.get(stamp)?;
        Some((gw, gh, grgba.len()))
    });

    // (3) Placeholder latency: the ThumbHash -> ~32px blurred RGBA shown instantly under a still
    // loading scan. Decoded from the disk sidecar, so it is available on the very first disk hit.
    bench_cold("scan placeholder (thumbhash -> rgba)", 50, || {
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

/// The scans de-duplication win (Resp-D Fix 1), measured two ways:
///   * a SYNTHETIC Genshin-shaped duplicate album that ALWAYS runs: `N` unique scans each also
///     present as a byte-identical `Disc 1 - ` copy (the plain name parsed as disc 0, the prefixed
///     copy as disc 1), with no content hash and matching `(size, dims)` -- the real-library shape.
///     `build_scan_model` must collapse it to `N` single-disc survivors; that invariant is asserted
///     RELEASE-gated (a debug build just prints, mirroring `bench_nav_first_paint`); and
///   * a REAL-library layer (self-skips when `SOUL_MEDIA_BENCH_LIB` is absent): the richest album's
///     raw image-scan count vs its unique count after dedup, `multi_disc` before/after, and the cold
///     scan-grid "all thumbs ready" wall-clock for the RAW set (decodes the duplicates too) vs the
///     DEDUPED set, on the decode pool. The per-scan cold JXL decode is unchanged (jxl-oxide 0.12.6
///     exposes no reduced-resolution decode; see `bench_scan_disk_hit` for the per-scan number), so
///     the grid-fill win is entirely the duplicate decodes the dedup removes (~2x for this album).
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_scan_grid_dedup() {
    use soul_player_host::{AlbumUidRef, ImageFormat, PlayerHandle, SideKind, SideRole, SideView};
    use std::sync::atomic::{AtomicUsize, Ordering};

    // ---- Synthetic layer: a purely-duplicate "multi-disc" album (always runs) ------------------
    const N: u32 = 35;
    let mk = |index: u32, disc: u8, name: String, w: u16, h: u16, size: u64| SideView {
        index,
        kind: SideKind::Image,
        role: SideRole::Booklet,
        disc,
        format: Some(ImageFormat::Jxl),
        width: w,
        height: h,
        name,
        content_key: 0, // a local scan computes none; dedup falls back to (size, dims)
        size,
        mtime_s: 0,
    };
    let mut views: Vec<SideView> = Vec::new();
    for k in 0..N {
        // Distinct dims + size per UNIQUE scan (distinct pictures never alias); the `Disc 1 - `
        // copy is byte-identical to its plain sibling (same size + dims), so it collapses.
        let (w, h) = (4000 + u16::try_from(k).unwrap(), 2700);
        let size = 5_000_000 + u64::from(k);
        views.push(mk(2 * k, 0, format!("booklet ({k}).jxl"), w, h, size));
        views.push(mk(
            2 * k + 1,
            1,
            format!("Disc 1 - booklet ({k}).jxl"),
            w,
            h,
            size,
        ));
    }
    let album = AlbumUidRef {
        source_uid: 1,
        album_uid: 1,
    };
    let model = crate::scans::build_scan_model(&views, album, None);
    let raw = views.len();
    let unique = model.items.len();
    println!(
        "[bench] synthetic dedup: {raw} raw sides -> {unique} unique, multi_disc {}",
        model.multi_disc
    );
    if cfg!(debug_assertions) {
        if unique != N as usize || model.multi_disc {
            println!(
                "    (debug build: got {unique} unique / multi_disc {}, expected {N} / false; run --release to gate)",
                model.multi_disc
            );
        }
    } else {
        assert_eq!(
            unique, N as usize,
            "every byte-identical duplicate collapses to one representative"
        );
        assert!(
            !model.multi_disc,
            "an album whose only second disc was duplicate files is single-disc"
        );
    }

    // ---- Real-library layer (self-skips when the library is absent) ----------------------------
    let Some(root) = bench_lib_root() else {
        return;
    };
    let _g = crate::config::use_test_config_dir();
    let host = PlayerHandle::offline();
    host.set_sources(&[(root.clone(), true)])
        .expect("scan the library");
    let s = crate::State::new(host);
    let mut refs: Vec<AlbumUidRef> = s.library.iter().filter_map(|t| t.album_ref).collect();
    refs.sort_by_key(|a| (a.source_uid, a.album_uid));
    refs.dedup();
    let raw_image_count = |a: &AlbumUidRef| {
        s.host
            .album_side_views(*a)
            .iter()
            .filter(|v| v.kind == SideKind::Image)
            .count()
    };
    let Some(album) = refs.iter().copied().max_by_key(raw_image_count) else {
        println!("[bench] no album with image sides; skipping real dedup");
        return;
    };
    let views = s.host.album_side_views(album);
    let cover = s.host.album_cover_side_index(album);
    // Raw image sides shown in the grid today (every image side minus the header cover file).
    let raw_sides: Vec<(u32, Option<ImageFormat>)> = views
        .iter()
        .filter(|v| v.kind == SideKind::Image && Some(v.index) != cover)
        .map(|v| (v.index, v.format))
        .collect();
    let model = crate::scans::build_scan_model(&views, album, cover);
    let unique_sides: Vec<(u32, Option<ImageFormat>)> =
        model.items.iter().map(|i| (i.index, i.format)).collect();
    let raw = raw_sides.len();
    let unique = unique_sides.len();
    println!(
        "[bench] REAL scan dedup: richest album {raw} grid scans -> {unique} unique ({} duplicates collapsed), multi_disc {}",
        raw.saturating_sub(unique),
        model.multi_disc
    );

    // Cold scan-grid fill: decode each side at the 256px grid thumb tier on a worker pool (full JXL
    // decode + downscale, the fallback path), read-only. The dups decode identically, so the RAW
    // set is the "before" wall-clock and the deduped set the "after".
    const THUMB_PX: u32 = 256;
    let workers = crate::media::pool::pool_size();
    let fill = |sides: &[(u32, Option<ImageFormat>)]| -> std::time::Duration {
        let next = AtomicUsize::new(0);
        let t = Instant::now();
        std::thread::scope(|sc| {
            for _ in 0..workers {
                let host = s.host.clone();
                let next = &next;
                sc.spawn(move || {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= sides.len() {
                            break;
                        }
                        let (index, format) = sides[i];
                        let Ok(side) = host.side_bytes(album, index) else {
                            continue;
                        };
                        if side.bytes.len() as u64 > crate::media::decode::MAX_DECODE_BYTES {
                            continue;
                        }
                        match crate::media::decode::decode_kind(format) {
                            crate::media::decode::Decode::Jxl => {
                                if let Ok((w, h, rgba)) =
                                    crate::media::decode::decode_jxl_rgba(&side.bytes)
                                {
                                    let _ = std::hint::black_box(
                                        crate::media::decode::downscale_rgba(w, h, rgba, THUMB_PX),
                                    );
                                }
                            }
                            crate::media::decode::Decode::ImageCrate => {
                                let _ =
                                    std::hint::black_box(crate::media::decode::decode_any_rgba(
                                        &side.bytes,
                                        &side.mime,
                                        THUMB_PX,
                                    ));
                            }
                            crate::media::decode::Decode::Broken => {}
                        }
                    }
                });
            }
        });
        t.elapsed()
    };
    let raw_fill = fill(&raw_sides);
    let deduped_fill = fill(&unique_sides);
    let speedup = raw_fill.as_secs_f64() / deduped_fill.as_secs_f64().max(f64::MIN_POSITIVE);
    println!(
        "[bench] cold scan-grid fill ({workers} workers): RAW {raw} scans {raw_fill:?} -> DEDUPED {unique} scans {deduped_fill:?} ({speedup:.2}x faster)"
    );
    println!(
        "[bench] scan-grid HEADLINE: content dedup shows each scan once ({raw} -> {unique}) and the \
         cold grid decodes only the unique scans; the per-scan cold JXL decode is unchanged \
         (jxl-oxide 0.12.6 has no reduced-resolution decode)."
    );
}

/// `n` cold decodes of `sides` (as `media::decode` does for a scan thumb), spread over
/// `workers` threads pulling a shared index in submission order (mirrors
/// `bench_scan_grid_dedup`'s own `fill` helper, duplicated here so a per-item completion
/// time is recorded too): returns each item's elapsed time SINCE THE BATCH STARTED, in its
/// original `sides` order, so a caller can read off "when is the k-th-submitted item done"
/// regardless of how many more are queued behind it. No `MediaCache` -- a raw decode read
/// straight off disk through the host, so neither arm of a before/after comparison can be
/// shortcut by the other's cache.
fn timed_decode_fill(
    host: &soul_player_host::PlayerHandle,
    album: soul_player_host::AlbumUidRef,
    sides: &[(u32, Option<soul_player_host::ImageFormat>)],
    workers: usize,
    thumb_px: u32,
) -> Vec<std::time::Duration> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<Option<std::time::Duration>>> = Mutex::new(vec![None; sides.len()]);
    let t = Instant::now();
    std::thread::scope(|sc| {
        for _ in 0..workers.max(1) {
            let host = host.clone();
            let next = &next;
            let done = &done;
            sc.spawn(move || {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= sides.len() {
                        break;
                    }
                    let (index, format) = sides[i];
                    if let Ok(side) = host.side_bytes(album, index)
                        && side.bytes.len() as u64 <= crate::media::decode::MAX_DECODE_BYTES
                    {
                        match crate::media::decode::decode_kind(format) {
                            crate::media::decode::Decode::Jxl => {
                                if let Ok((w, h, rgba)) =
                                    crate::media::decode::decode_jxl_rgba(&side.bytes)
                                {
                                    let _ = std::hint::black_box(
                                        crate::media::decode::downscale_rgba(w, h, rgba, thumb_px),
                                    );
                                }
                            }
                            crate::media::decode::Decode::ImageCrate => {
                                let _ =
                                    std::hint::black_box(crate::media::decode::decode_any_rgba(
                                        &side.bytes,
                                        &side.mime,
                                        thumb_px,
                                    ));
                            }
                            crate::media::decode::Decode::Broken => {}
                        }
                    }
                    done.lock().unwrap()[i] = Some(t.elapsed());
                }
            });
        }
    });
    done.into_inner()
        .unwrap()
        .into_iter()
        .map(|o| o.unwrap_or_default())
        .collect()
}

/// A fresh temp library dir unique to this bench run (process id + an atomic counter),
/// mirroring `main.rs`'s own (private, so not reusable here) `e2e_lib_dir` test helper.
fn bench_scan_fixture_dir(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "soul_bench_scans_{tag}_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the bench fixture root");
    dir
}

/// Resp-E (decode scans visible-first): the Scans grid is now ONE virtualized
/// `El::virtual_rows` list (`views::scans::section`), so first paint builds only the
/// on-screen window of cells -- and so schedules a decode (`State::media::scan_image`) only
/// for those -- instead of every scan unconditionally. Measured two ways, mirroring
/// `bench_scan_grid_dedup`'s dual layers:
///   * a SYNTHETIC 40-scan single-disc album, ALWAYS runs: rendered through the REAL
///     top-level `view` (a `rune::Runtime`) in a SHORT window. GATES (release-only,
///     mirroring `bench_nav_first_paint`/`bench_scan_grid_dedup`; a debug build just prints)
///     that first paint builds strictly fewer `scan-*` cells than the full 40 -- the exact
///     regression this task exists to prevent is a return to building every scan
///     unconditionally. Deterministic (counts built elements, not a wall-clock), so it runs
///     in CI with no real library; and
///   * a REAL-library layer (self-skips when `SOUL_MEDIA_BENCH_LIB` is absent): the richest
///     album's cells-built-on-first-paint (the same Runtime technique) as a fraction of its
///     total scans, then the POOL-level "time to first row ready" BEFORE (every scan
///     scheduled at once, as the old unconditional grid did) vs AFTER (only the measured
///     first-paint window scheduled), plus the full-grid cold fill PRINTED as the baseline
///     (unchanged by this task -- see `bench_scan_grid_dedup` / `bench_scan_disk_hit` for the
///     per-scan decode cost, which this task does not touch).
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_scan_grid_virtualize_first_paint() {
    use rune::{Env, Runtime};
    use soul_player_host::{AlbumUidRef, PlayerHandle, SideKind};
    use std::collections::HashSet;

    /// `scan-*`-keyed elements mounted after two frames (the second reads back the measured
    /// content-pane width, the same convention every `views::scans` Runtime test uses).
    fn built_scan_cells(rt: &mut Runtime<crate::State>) -> HashSet<u32> {
        rt.frame(0.0);
        rt.frame(0.0);
        rt.elements()
            .iter()
            .filter_map(|e| e.key.as_deref()?.strip_prefix("scan-")?.parse().ok())
            .collect()
    }

    // ---- Synthetic layer: a 40-scan single-disc album, ALWAYS runs -----------------------------
    const SYN_N: u32 = 40;
    let _cfg = crate::config::use_test_config_dir();
    let host = PlayerHandle::offline();
    let root = bench_scan_fixture_dir("virtualize");
    crate::test_fixtures::put(
        &root,
        "Album/01.flac",
        &crate::test_fixtures::flac_with_comments_and_art(&[
            "ALBUM=A",
            "ARTIST=B",
            "TITLE=T",
            "TRACKNUMBER=1",
        ]),
    );
    for i in 1..=SYN_N {
        // Distinct WIDTH per scan (height fixed) so the content-dedup (keyed on `(size,
        // dims)` for a local scan with no content hash) keeps every one, and each cell is
        // near-square (unlike an extreme aspect, which could make even ONE row taller than a
        // short bench window).
        let img = image::RgbImage::from_pixel(160 + i, 160, image::Rgb([60, 200, 60]));
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut buf, image::ImageFormat::Png)
            .expect("encode the synthetic scan fixture");
        crate::test_fixtures::put(
            &root,
            &format!("Album/booklet ({i}).png"),
            &buf.into_inner(),
        );
    }
    host.set_sources(&[(root.clone(), true)])
        .expect("scan the synthetic bench library");
    let mut s = crate::State::new(host);
    let album = s
        .library
        .iter()
        .find_map(|t| t.album_ref)
        .expect("the synthetic album has a durable ref");
    let syn_total = s
        .scan_model(&album)
        .expect("the synthetic album has image scans")
        .items
        .len();
    assert_eq!(
        syn_total, SYN_N as usize,
        "every distinct-width synthetic scan survives the content dedup"
    );
    s.media.wire(Arc::new(|| {}));
    s.open_album = Some(crate::AlbumRef {
        key: 0,
        name: "A".into(),
        album: Some(album),
    });
    s.route = crate::Route::Album;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, crate::view, (900.0, 220.0), env);
    rt.set_live_waker(Arc::new(|| {}));
    let built = built_scan_cells(&mut rt);
    println!(
        "[bench] scan-grid virtualize SYNTHETIC: {syn_total} scans, first paint built {} cells",
        built.len()
    );
    if cfg!(debug_assertions) {
        if built.len() >= syn_total {
            println!(
                "    (debug build: built {} of {syn_total}; run --release to gate)",
                built.len()
            );
        }
    } else {
        assert!(
            !built.is_empty(),
            "first paint must build at least the on-screen window (non-vacuous)"
        );
        assert!(
            built.len() < syn_total,
            "first paint must build only the on-screen window, not every one of the \
             {syn_total} synthetic scans (built {})",
            built.len()
        );
    }
    let _ = std::fs::remove_dir_all(&root);

    // ---- Real-library layer (self-skips when the library is absent) ----------------------------
    let Some(root) = bench_lib_root() else {
        return;
    };
    let _g = crate::config::use_test_config_dir();
    let host = PlayerHandle::offline();
    host.set_sources(&[(root.clone(), true)])
        .expect("scan the library");
    let s = crate::State::new(host);
    let mut refs: Vec<AlbumUidRef> = s.library.iter().filter_map(|t| t.album_ref).collect();
    refs.sort_by_key(|a| (a.source_uid, a.album_uid));
    refs.dedup();
    let raw_image_count = |a: &AlbumUidRef| {
        s.host
            .album_side_views(*a)
            .iter()
            .filter(|v| v.kind == SideKind::Image)
            .count()
    };
    let Some(album) = refs.iter().copied().max_by_key(raw_image_count) else {
        println!("[bench] no album with image sides; skipping scan-grid virtualize real layer");
        return;
    };
    let views = s.host.album_side_views(album);
    let cover = s.host.album_cover_side_index(album);
    let model = crate::scans::build_scan_model(&views, album, cover);
    let n = model.items.len();
    if n == 0 {
        println!("[bench] richest album has no scans; skipping scan-grid virtualize real layer");
        return;
    }
    let host_for_decode = s.host.clone();

    let mut s = s;
    s.media.wire(Arc::new(|| {}));
    s.open_album = Some(crate::AlbumRef {
        key: 0,
        name: "richest".into(),
        album: Some(album),
    });
    s.route = crate::Route::Album;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, crate::view, (1100.0, 500.0), env);
    rt.set_live_waker(Arc::new(|| {}));
    let built = built_scan_cells(&mut rt);
    let first_row = built.len().clamp(1, n);
    println!(
        "[bench] scan-grid virtualize REAL: richest album {n} scans, first paint built {} cells \
         ({:.0}% of the grid)",
        built.len(),
        100.0 * built.len() as f64 / n as f64
    );

    // Pool-level "time to first row ready": BEFORE (every scan competing on the pool, exactly
    // as the old unconditional grid scheduled them) vs AFTER (only the measured first-paint
    // window scheduled). The per-scan decode cost is UNCHANGED by this task (a separate
    // follow-up); only which scans compete for the pool differs.
    let sides: Vec<(u32, Option<soul_player_host::ImageFormat>)> =
        model.items.iter().map(|i| (i.index, i.format)).collect();
    const THUMB_PX: u32 = 256;
    let workers = crate::media::pool::pool_size();
    let before_times = timed_decode_fill(&host_for_decode, album, &sides, workers, THUMB_PX);
    let before_first_row_ready = before_times[..first_row]
        .iter()
        .max()
        .copied()
        .unwrap_or_default();
    let before_full_fill = before_times.iter().max().copied().unwrap_or_default();
    let after_times = timed_decode_fill(
        &host_for_decode,
        album,
        &sides[..first_row],
        workers,
        THUMB_PX,
    );
    let after_first_row_ready = after_times.iter().max().copied().unwrap_or_default();

    println!(
        "[bench] scan-grid HEADLINE ({workers} workers): BEFORE (eager) built all {n} cells, \
         scheduled all {n} decodes, first-{first_row}-ready {before_first_row_ready:?} (full \
         {n}-scan cold fill {before_full_fill:?}, printed as the baseline) -> AFTER \
         (virtualized) built {} cells, scheduled {first_row} decodes, first-{first_row}-ready \
         {after_first_row_ready:?}",
        built.len()
    );
}

/// Decoder performance overhaul (decoder-perf Resp-F): "benchmark it all". Measured two ways, like
/// the other benches:
///   * a SYNTHETIC layer that ALWAYS runs and GATES (release-only, a debug build just prints) the
///     stable invariants - the rayon-parallel viewer decoder is byte-identical to the single-
///     threaded grid decoder (pixels never depend on threading; Win 2), and the pool-width formula
///     stays in 2..=12 (Win 1) - plus a per-format cold-decode cost table on a large synthetic
///     image (PNG, JPEG full-res via the image crate's zune-jpeg vs JPEG decoded-at-scale via
///     jpeg-decoder; Win 3), printed as machine-variable baselines; and
///   * a REAL-library layer (self-skips when SOUL_MEDIA_BENCH_LIB is absent) that measures the
///     headline on the ACTUAL pain: a full-res JXL scan decoded single-threaded (the grid path)
///     vs with the rayon runner (the viewer path), the ~5-6x the decoder swap buys; the largest
///     JPEG cover full-res vs decoded-at-scale; and the cold scan-grid fill at pool=6 vs pool=12
///     (Win 1 pool-size sensitivity).
///
/// The per-scan JXL baseline BEFORE this task (jxl-oxide 0.12.6, single global-rayon decode) was
/// ~480-600 ms on a 4072x2716 scan; AFTER, the single-threaded grid decode is ~a wash with that and
/// the rayon viewer decode is ~90-110 ms (research `.superpowers/sdd/decoder-perf-research.md`).
/// jxl-oxide is removed, so the "before" is that documented baseline, not a live reference; the
/// numbers printed here are the AFTER measurements on this machine.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_decoder_perf() {
    use crate::media::decode::{
        Produced, decode_any_rgba, decode_jxl_rgba, decode_jxl_rgba_parallel,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    // ---- Synthetic invariants (always run) --------------------------------------------------
    let tiny = fixture_jxl();
    let single = decode_jxl_rgba(&tiny).expect("tiny fixture decodes single-threaded");
    let parallel = decode_jxl_rgba_parallel(&tiny).expect("tiny fixture decodes parallel");
    let cores = std::thread::available_parallelism()
        .map(|p| p.get())
        .unwrap_or(4);
    let pool = crate::media::pool::pool_size();
    println!(
        "[bench] decoder parity (tiny 2x2 fixture): single {} B, parallel {} B, equal {}",
        single.2.len(),
        parallel.2.len(),
        single == parallel
    );
    println!("[bench] pool width (Win 1): {pool} workers on {cores} cores");
    if cfg!(debug_assertions) {
        if single != parallel {
            println!("    (debug build: parity mismatch; run --release to gate)");
        }
    } else {
        assert_eq!(
            single, parallel,
            "the rayon runner must not change the decoded pixels"
        );
        assert!(
            (2..=12).contains(&pool),
            "the pool width stays in 2..=12 (Win 1 formula)"
        );
    }

    // ---- Synthetic per-format cold decode cost (always available) ---------------------------
    const SYN: u32 = 2048;
    let jpeg = fixture_jpeg(SYN);
    time_ms("JPEG 2048 full-res decode (image/zune-jpeg)", 10, || {
        let _ = std::hint::black_box(image::load_from_memory(&jpeg).map(|i| i.to_rgba8()));
    });
    time_ms(
        "JPEG 2048 -> 256 decoded-at-scale (jpeg-decoder, Win 3)",
        10,
        || {
            let _ = std::hint::black_box(decode_any_rgba(&jpeg, "image/jpeg", 256));
        },
    );
    let mut png_img = image::RgbImage::new(SYN, SYN);
    for (x, y, p) in png_img.enumerate_pixels_mut() {
        *p = image::Rgb([(x % 256) as u8, (y % 256) as u8, 70]);
    }
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(png_img)
        .write_to(&mut png, image::ImageFormat::Png)
        .expect("encode synthetic png");
    let png = png.into_inner();
    time_ms(
        "PNG 2048 full-res decode (image, no reduced-res path)",
        10,
        || {
            let _ = std::hint::black_box(image::load_from_memory(&png).map(|i| i.to_rgba8()));
        },
    );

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

    // ---- Real-library layer (self-skips) ----------------------------------------------------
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
                bench_cold("JXL scan single-threaded (grid path)", 5, || {
                    decode_jxl_rgba(&bytes)
                        .ok()
                        .map(|(w, h, r)| (w, h, r.len()))
                });
                bench_cold("JXL scan rayon runner (viewer path)", 5, || {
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
                println!(
                    "[bench] JXL HEADLINE ({cores} cores): single-threaded {st:.1} ms (grid) -> rayon runner {par:.1} ms (viewer), {:.2}x faster per-image",
                    st / par.max(f64::MIN_POSITIVE)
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
        bench_cold("JPEG cover full-res (image/zune-jpeg)", 5, || {
            decode_image_rgba(&bytes).map(|(w, h, r)| (w, h, r.len()))
        });
        bench_cold(
            "JPEG cover -> 256 decoded-at-scale (jpeg-decoder)",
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
        println!(
            "[bench] JPEG cover (Win 3): full-res {full:.1} ms -> decoded-at-scale {scaled:.1} ms, {:.2}x faster",
            full / scaled.max(f64::MIN_POSITIVE)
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
    println!(
        "[bench] pool-size sensitivity (Win 1): {} scans cold-fill, pool=6 {at6:?} -> pool=12 {at12:?}, {:.2}x faster grid throughput on this {cores}-core box",
        batch.len(),
        at6.as_secs_f64() / at12.as_secs_f64().max(f64::MIN_POSITIVE)
    );
}
