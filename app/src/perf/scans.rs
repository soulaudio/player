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
//! Two tiers run here:
//! * PR-tier gates (`bench_pr_*`): fast, purely synthetic, no real library.
//! * Nightly-tier coverage (`bench_nightly_*`): the same two invariants proven at
//!   bigger scale (2000 raw / 1000 unique scans), where a dedup or virtualization
//!   regression would actually start to show up.
//!
//! (The former real-library layer, `bench_real_scans_grid`, decoded scan sides through the
//! app-side `media::decode` + decode pool that the media migration moved into core's sealed
//! `MediaStore`, so it was removed along with its `timed_decode_fill` helper; a real-library
//! scan-decode baseline now belongs in `soul-audio-core`.)
//!
//! Every wall-clock or cell-count figure is reported through the [`crate::perf!`]
//! macro in the `PERF <area>/<name> <metric>=<value> [n=<n>]` line format, never via
//! an ad-hoc `println!`/`eprintln!`. All benches are `#[test] #[ignore]`: run them on
//! demand with `--ignored` (the release gate additionally wants `--release`).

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
///   `cargo test -p soul-player-rune --bin soul-audio-player bench_pr_scans_dedup -- --ignored --nocapture`.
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
///   `cargo test -p soul-player-rune --bin soul-audio-player bench_pr_scans_virtualize -- --ignored --nocapture`.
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
///   `cargo test -p soul-player-rune --release --bin soul-audio-player bench_nightly_scans_dedup_2000 -- --ignored --nocapture`.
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
///   `cargo test -p soul-player-rune --release --bin soul-audio-player bench_nightly_scans_virtualize_1000 -- --ignored --nocapture`.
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
