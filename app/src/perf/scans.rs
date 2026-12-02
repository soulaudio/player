//! Scans-gallery scale benches, migrated out of the old release-bench module so every
//! scale/profiling bench lives under the shared `perf` harness. Two invariants are
//! gated here, each a STRUCTURAL, runner-independent fact (never a timing figure),
//! so per the suite's assert-guard convention both are asserted UNCONDITIONALLY (in
//! debug and release), unlike the sanctioned 16 ms frame-deadline exception `nav`/
//! `queue` lean on for their own gates:
//!
//! * content dedup (Resp-D Fix 1): `crate::scans::build_scan_model` collapses a
//!   purely-duplicate "multi-disc" album (byte-identical `Disc 1 -` copies) back to
//!   its single-disc unique set, AND never collapses a genuinely different scan that
//!   only coincidentally shares an existing scan's `(size, dims)` (the dedup fallback
//!   for a local, un-hashed scan) but carries a different basename.
//! * grid virtualization (Resp-E): the Scans grid's first paint builds only the
//!   on-screen WINDOW of `scan-*`-keyed cells, never every scan unconditionally.
//!
//! Three tiers run here:
//! * PR-tier gates (`bench_pr_*`): fast, purely synthetic, no real library.
//! * Nightly-tier coverage (`bench_nightly_*`): the same two invariants proven at
//!   bigger scale (2000 raw / 1000 unique scans), where a dedup or virtualization
//!   regression would actually start to show up.
//! * The real-library layer (`bench_real_scans_grid`): self-skips (prints a SKIP
//!   line) when `SOUL_MEDIA_BENCH_LIB` is absent; its passes are non-gated baselines.
//!
//! Every wall-clock or cell-count figure is reported through the [`crate::perf!`]
//! macro in the `PERF <area>/<name> <metric>=<value> [n=<n>]` line format, never via
//! an ad-hoc `println!`/`eprintln!` (the real-library layer, which only ever prints
//! non-gated diagnostics, is the one exception, mirroring that old release-bench module's own
//! convention). All benches are `#[test] #[ignore]`: run them on demand with
//! `--ignored` (the release gate additionally wants `--release`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use rune::{Env, Runtime};
use soul_player_host::{AlbumUidRef, ImageFormat, PlayerHandle, SideKind, SideRole, SideView};

use super::generators::synth_scan_album;

/// A fresh temp library dir unique to this bench run (process id + an atomic
/// counter), mirroring `main.rs`'s own (private, so not reusable here) `e2e_lib_dir`
/// test helper. Moved verbatim from the old release-bench module's old `bench_scan_grid_
/// virtualize_first_paint`, whose only caller this was.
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

/// `n` cold decodes of `sides` (as `media::decode` does for a scan thumb), spread
/// over `workers` threads pulling a shared index in submission order. Returns each
/// item's elapsed time SINCE THE BATCH STARTED, in its original `sides` order, so a
/// caller can read off "when is the k-th-submitted item done" regardless of how many
/// more are queued behind it. No `MediaCache` -- a raw decode read straight off disk
/// through the host, so neither arm of a before/after comparison can be shortcut by
/// the other's cache. Moved verbatim from the old release-bench module's old `bench_scan_grid_
/// virtualize_first_paint`, whose only caller this was; now feeds `bench_real_
/// scans_grid`'s virtualize layer.
fn timed_decode_fill(
    host: &soul_player_host::PlayerHandle,
    album: AlbumUidRef,
    sides: &[(u32, Option<ImageFormat>)],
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

/// `scan-*`-keyed elements mounted after two frames (the second reads back the
/// measured content-pane width, the same convention every `views::scans` Runtime
/// test uses).
fn built_scan_cells(rt: &mut Runtime<crate::State>) -> std::collections::HashSet<u32> {
    rt.frame(0.0);
    rt.frame(0.0);
    rt.elements()
        .iter()
        .filter_map(|e| e.key.as_deref()?.strip_prefix("scan-")?.parse().ok())
        .collect()
}

/// Writes a synthetic single-disc scan album (one audio track + `n` distinct-width
/// PNG side images, each near-square so no virtualized row is taller than a short
/// bench window) under a FRESH temp dir, scans it through an offline host, opens the
/// album, and renders ONE `Runtime` at `size`: the shared harness both
/// `bench_pr_scans_virtualize` (n=40) and `bench_nightly_scans_virtualize_1000`
/// (n=1000) drive, so the virtualization claim is checked by ONE code path at both
/// scales. Returns the rendered `Runtime`, the fixture root (the caller removes it
/// once done), and the scan model's total survivor count (so the caller can confirm
/// every distinct-width synthetic scan survived dedup before checking the window).
fn synth_scan_runtime(n: u32, size: (f32, f32)) -> (Runtime<crate::State>, PathBuf, usize) {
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
    for i in 1..=n {
        // Distinct WIDTH per scan (height fixed) so the content-dedup (keyed on
        // `(size, dims)` for a local scan with no content hash) keeps every one, and
        // each cell is near-square (unlike an extreme aspect, which could make even
        // ONE row taller than a short bench window).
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
    let total = s
        .scan_model(&album)
        .expect("the synthetic album has image scans")
        .items
        .len();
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
    let mut rt = Runtime::new(s, crate::view, size, env);
    rt.set_live_waker(Arc::new(|| {}));
    (rt, root, total)
}

/// PR gate: content dedup (Resp-D Fix 1). `synth_scan_album` builds a purely-duplicate
/// "multi-disc" album: `N` unique scans, each ALSO present as a byte-identical `Disc 1
/// -` copy (no content hash, matching `(size, dims)`, the real-library shape), which
/// `build_scan_model` must collapse to `N` single-disc survivors -- a dedup COUNT plus
/// the `multi_disc` bool, both STRUCTURAL and so asserted UNCONDITIONALLY. A
/// SEPARATELY appended scan that shares an EXISTING scan's `(size, dims)` but carries a
/// genuinely different (non-`Disc N -`-normalizing) basename must SURVIVE, proving the
/// `(size, dims)` dedup fallback needs the basename corroboration: it can never
/// silently erase a different picture just because it happens to share a byte size and
/// decoded dimensions with another scan. This is the ONE dedup gate (no second
/// near-duplicate dedup bench alongside it). Run with:
///   `cargo test -p soul-player-rune --bin soul-player bench_pr_scans_dedup -- --ignored --nocapture`.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_scans_dedup() {
    const N: u32 = 35;
    const DIMS: (u16, u16) = (4000, 2700);
    let album = AlbumUidRef {
        source_uid: 1,
        album_uid: 1,
    };

    // (a) N unique scans, each duplicated under a `Disc 1 -` prefix: 2N raw sides
    // collapse to exactly N single-disc survivors.
    let views = synth_scan_album(N, DIMS, true);
    let raw = views.len();
    assert_eq!(
        raw,
        2 * N as usize,
        "dup=true emits a plain + Disc-1 copy per scan"
    );
    let model = crate::scans::build_scan_model(&views, album, None);
    let unique = model.items.len();
    crate::perf!("scans", "dedup", unique = unique as f64, n = raw as u64);
    assert_eq!(
        unique, N as usize,
        "every byte-identical duplicate collapses to one representative"
    );
    assert!(
        !model.multi_disc,
        "an album whose only second disc was duplicate files is single-disc"
    );

    // (b) a SEPARATELY appended scan shares the k=0 pair's exact (size, dims) --
    // (5_000_000, (4000, 2700)) -- but carries a genuinely different basename (no
    // `Disc N -` relationship to "booklet (0).jxl"). It must survive: the (size,
    // dims) fallback needs basename corroboration, so it can never collapse a
    // different picture away with zero survivors.
    let mut with_distinct = views;
    let distinct_index = with_distinct.len() as u32;
    with_distinct.push(SideView {
        index: distinct_index,
        kind: SideKind::Image,
        role: SideRole::Sticker,
        disc: 0,
        format: Some(ImageFormat::Jpeg),
        width: DIMS.0,
        height: DIMS.1,
        name: "sticker.jpg".to_string(),
        content_key: 0,
        size: 5_000_000, // the k=0 pair's exact size+dims, but a different name/picture
        mtime_s: 0,
    });
    let model2 = crate::scans::build_scan_model(&with_distinct, album, None);
    assert_eq!(
        model2.items.len(),
        N as usize + 1,
        "the distinct-basename scan survives alongside the {N} deduped survivors (no \
         false merge)"
    );
    assert!(
        model2.items.iter().any(|i| i.name == "sticker.jpg"),
        "the distinct scan itself is present"
    );
    assert!(
        model2.items.iter().any(|i| i.name == "booklet (0).jxl"),
        "the scan it shares (size, dims) with is still present too (neither erased \
         the other)"
    );
}

/// PR gate: grid virtualization (Resp-E, decode scans visible-first). The Scans grid
/// is ONE virtualized `El::virtual_rows` list (`views::scans::section`), so first
/// paint builds only the on-screen WINDOW of cells -- and so schedules a decode
/// (`State::media::scan_image`) only for those -- instead of every scan
/// unconditionally. Rendered through the REAL top-level `view` (a `rune::Runtime`)
/// in a SHORT window over a SYNTHETIC 40-scan single-disc album. The built-cell
/// count is a STRUCTURAL, runner-independent fact (not a timing figure), so per the
/// suite's assert-guard convention it is asserted UNCONDITIONALLY (mirroring
/// `nav::bench_pr_nav_browse_windowed`'s own windowed row-count invariant): the
/// exact regression this bench exists to prevent is a return to building every scan
/// unconditionally. Deterministic (counts built elements, not a wall-clock), so it
/// runs in CI with no real library. Run with:
///   `cargo test -p soul-player-rune --bin soul-player bench_pr_scans_virtualize -- --ignored --nocapture`.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_scans_virtualize() {
    const SYN_N: u32 = 40;
    let (mut rt, root, total) = synth_scan_runtime(SYN_N, (900.0, 220.0));
    assert_eq!(
        total, SYN_N as usize,
        "every distinct-width synthetic scan survives the content dedup"
    );
    let built = built_scan_cells(&mut rt);
    crate::perf!(
        "scans",
        "virtualize",
        built = built.len() as f64,
        n = u64::from(SYN_N)
    );
    // STRUCTURAL (O(window) cell count): holds in debug and release, so asserted
    // UNCONDITIONALLY, unlike the sanctioned 16 ms frame-deadline exception.
    // MEASURED bound (observed 9 built cells on this harness's 900x220 viewport), not a
    // guessed constant, mirroring `queue::bench_pr_queue_op_latency`'s own bound
    // convention: roughly double the observed count, so a little viewport/overscan
    // variance does not flake this while still firmly separating "a bounded window"
    // (single digits to tens) from anything resembling O(scans) (40, a regression
    // that lost virtualization would build every one).
    assert!(
        (1..20).contains(&built.len()),
        "first paint must build a bounded on-screen WINDOW of cells (observed 9 at this \
         bench's viewport; bound <20), not every one of the {total} synthetic scans \
         (built {})",
        built.len()
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Nightly bigger-scan coverage: the dedup gate's exact-count invariant, proven at
/// 2000 raw / 1000 unique scans (a `~29x` bump over the PR tier's 70/35), the scale
/// where a dedup regression that only shows up past some small-N coincidence would
/// actually surface. Same STRUCTURAL asserts as `bench_pr_scans_dedup`'s part (a):
/// an exact unique count and `multi_disc == false`, both UNCONDITIONAL. The
/// `build_scan_model` wall-clock is PRINTED via `perf!`, never asserted (per the
/// suite's doctrine: a wall-clock figure is reported, not gated). Run with:
///   `cargo test -p soul-player-rune --release --bin soul-player bench_nightly_scans_dedup_2000 -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_nightly_scans_dedup_2000() {
    const N: u32 = 1_000;
    const DIMS: (u16, u16) = (4000, 2700);
    let album = AlbumUidRef {
        source_uid: 1,
        album_uid: 1,
    };
    let views = synth_scan_album(N, DIMS, true);
    let raw = views.len();
    assert_eq!(
        raw,
        2 * N as usize,
        "dup=true emits a plain + Disc-1 copy per scan"
    );
    let t = Instant::now();
    let model = crate::scans::build_scan_model(&views, album, None);
    let build_ms = t.elapsed().as_secs_f64() * 1000.0;
    let unique = model.items.len();
    crate::perf!(
        "scans",
        "dedup_2000",
        unique = unique as f64,
        n = raw as u64
    );
    crate::perf!("scans", "dedup_2000", build_ms = build_ms, n = raw as u64);
    assert_eq!(
        unique, N as usize,
        "every byte-identical duplicate collapses to one representative, at 2000-raw scale too"
    );
    assert!(
        !model.multi_disc,
        "an album whose only second disc was duplicate files is single-disc, at scale too"
    );
}

/// Nightly bigger-scan coverage: the virtualization gate's O(window) invariant,
/// proven at 1000 scans (a 25x bump over the PR tier's 40), the scale where a
/// virtualization regression (a return to building every scan unconditionally)
/// would cost O(1000) cells instead of a small O(window) handful, actually visible
/// in the built-cell count. Same STRUCTURAL assert as `bench_pr_scans_virtualize`:
/// the built-cell window stays bounded, asserted UNCONDITIONALLY. Run with:
///   `cargo test -p soul-player-rune --release --bin soul-player bench_nightly_scans_virtualize_1000 -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_nightly_scans_virtualize_1000() {
    const N: u32 = 1_000;
    let (mut rt, root, total) = synth_scan_runtime(N, (1100.0, 500.0));
    assert_eq!(
        total, N as usize,
        "every distinct-width synthetic scan survives the content dedup, at 1000-scan scale too"
    );
    let t = Instant::now();
    let built = built_scan_cells(&mut rt);
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    crate::perf!(
        "scans",
        "virtualize_1000",
        built = built.len() as f64,
        n = u64::from(N)
    );
    crate::perf!("scans", "virtualize_1000", ms = ms, n = u64::from(N));
    // STRUCTURAL (O(window) cell count), UNCONDITIONAL: the built window must stay
    // ~flat as scan count grows 25x (40 -> 1000), never scale toward O(1000). MEASURED
    // bound (observed 24 built cells on this harness's 1100x500 viewport), not a
    // guessed constant, same "roughly double the observed count" margin convention as
    // `bench_pr_scans_virtualize` and `queue::bench_nightly_queue_load`.
    assert!(
        !built.is_empty(),
        "first paint must build at least the on-screen window (non-vacuous)"
    );
    assert!(
        (1..60).contains(&built.len()),
        "first paint must build a bounded on-screen WINDOW of cells (observed 24 at \
         this bench's viewport; bound <60), not scale toward the full {total} \
         synthetic scans (built {})",
        built.len()
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Real-library layer (self-skips, printing a SKIP line, when `SOUL_MEDIA_BENCH_LIB`
/// is absent): the two migrated benches' real-library halves, combined into ONE
/// `bench_real_*` tier test (machine-specific, not runner-independent) mirroring
/// `nav::bench_real_nav_first_paint`'s own split. Non-gated baselines (no budget/
/// count assert): it only ever READS the library and PRINTS before/after numbers.
///
/// * dedup (moved from `bench_scan_grid_dedup`'s real-library half): the richest
///   album's raw image-scan count vs its unique count after dedup, `multi_disc`
///   before/after, and the cold scan-grid "all thumbs ready" wall-clock for the RAW
///   set (decodes the duplicates too) vs the DEDUPED set, on the decode pool.
/// * virtualize (moved from `bench_scan_grid_virtualize_first_paint`'s real-library
///   half): the richest album's cells-built-on-first-paint as a fraction of its
///   total scans, then the POOL-level "time to first row ready" BEFORE (every scan
///   scheduled at once, as the old unconditional grid did) vs AFTER (only the
///   measured first-paint window scheduled).
///
/// Run with:
///   `cargo test -p soul-player-rune --release --bin soul-player bench_real_scans_grid -- --ignored --nocapture`.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_real_scans_grid() {
    let root = std::env::var_os("SOUL_MEDIA_BENCH_LIB")
        .map_or_else(|| PathBuf::from("E:/audio-library"), PathBuf::from);
    if !root.is_dir() {
        eprintln!(
            "[scans real] SKIP: {} absent (set SOUL_MEDIA_BENCH_LIB to a library root)",
            root.display()
        );
        return;
    }
    let _g = crate::config::use_test_config_dir();
    let host = PlayerHandle::offline();
    host.set_sources(&[(root, true)]).expect("scan the library");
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
        eprintln!("[scans real] no album with image sides; skipping");
        return;
    };

    // ---- dedup half (moved from `bench_scan_grid_dedup`'s real-library layer) -----------------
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
    eprintln!(
        "[scans real] dedup: richest album {raw} grid scans -> {unique} unique ({} \
         duplicates collapsed), multi_disc {}",
        raw.saturating_sub(unique),
        model.multi_disc
    );

    // Cold scan-grid fill: decode each side at the 256px grid thumb tier on a worker pool (full
    // JXL decode + downscale, the fallback path), read-only. The dups decode identically, so the
    // RAW set is the "before" wall-clock and the deduped set the "after".
    const THUMB_PX: u32 = 256;
    let workers = crate::media::pool::pool_size();
    let fill = |sides: &[(u32, Option<ImageFormat>)]| -> std::time::Duration {
        use std::sync::atomic::{AtomicUsize, Ordering};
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
    eprintln!(
        "[scans real] cold scan-grid fill ({workers} workers): RAW {raw} scans {raw_fill:?} -> \
         DEDUPED {unique} scans {deduped_fill:?} ({speedup:.2}x faster)"
    );

    // ---- virtualize half (moved from `bench_scan_grid_virtualize_first_paint`'s real layer) ---
    let n = model.items.len();
    if n == 0 {
        eprintln!("[scans real] richest album has no scans; skipping virtualize half");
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
    eprintln!(
        "[scans real] virtualize: richest album {n} scans, first paint built {} cells \
         ({:.0}% of the grid)",
        built.len(),
        100.0 * built.len() as f64 / n as f64
    );

    // Pool-level "time to first row ready": BEFORE (every scan competing on the pool, exactly as
    // the old unconditional grid scheduled them) vs AFTER (only the measured first-paint window
    // scheduled). The per-scan decode cost is unchanged by either bench; only which scans compete
    // for the pool differs.
    let sides: Vec<(u32, Option<ImageFormat>)> =
        model.items.iter().map(|i| (i.index, i.format)).collect();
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
    eprintln!(
        "[scans real] HEADLINE ({workers} workers): BEFORE (eager) built all {n} cells, \
         scheduled all {n} decodes, first-{first_row}-ready {before_first_row_ready:?} (full \
         {n}-scan cold fill {before_full_fill:?}) -> AFTER (virtualized) built {} cells, \
         scheduled {first_row} decodes, first-{first_row}-ready {after_first_row_ready:?}",
        built.len()
    );
}
