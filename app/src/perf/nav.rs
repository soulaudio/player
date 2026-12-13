//! Navigation / library-browse scale benches, migrated out of `main.rs`'s
//! `#[cfg(test)] mod tests` so every scale/profiling bench lives under the shared
//! `perf` harness. Two tiers run here:
//!
//! * PR-tier gates (`bench_pr_*`): fast, runner-independent invariants a pull
//!   request must hold. `bench_pr_nav_browse_windowed` pins grid virtualization
//!   at scale (a STRUCTURAL window bound, asserted unconditionally);
//!   `bench_pr_nav_search_alloc` pins that a library filter scales
//!   sub-quadratically (a deterministic allocation RATIO, asserted release-only
//!   per the suite convention); `bench_pr_nav_first_paint` gates the re-nav
//!   first-paint budget (release-only).
//! * Nightly-tier reports (`bench_nightly_*`): the heavy 1M-track diagnostics that
//!   PRINT numbers for a human / CI scraper via `perf!` but do not gate.
//!
//! Every wall-clock or allocation figure is reported through the [`perf!`] macro
//! in the `PERF <area>/<name> <metric>=<value> [n=<n>]` line format, never via an
//! ad-hoc `println!`. All benches are `#[test] #[ignore]`: run them on demand
//! with `--ignored` (the release gates additionally want `--release`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{Cx, El, Env, Runtime, Tx};
use soul_player_host::{PlayerHandle, TrackView};

use super::generators::{synth_library, synth_tracks};
use crate::views::albums::{filter_albums, group_albums};
use crate::{AlbumRef, Route, State, playlists};

/// PR gate: the Albums grid windows its card rows at scale. Modeled on
/// `views::albums::albums_grid_virtualizes_a_huge_library` (which runs at 100k
/// tracks), this builds the Albums page at a 50k-track synthetic library through
/// the `rune::{Env, Runtime}` harness, paints one cold frame, and counts the
/// built `albums-grid-row-*` elements. A non-windowed grid would mount ~O(albums)
/// rows (~4k albums at 50k tracks); virtualization keeps the built set to a
/// bounded viewport window instead. This is a STRUCTURAL invariant that holds in
/// both debug and release builds, so it is asserted UNCONDITIONALLY. Run with:
///   `cargo test -p soul-player-rune --release --bin soul-audio-player bench_pr_nav_browse_windowed -- --ignored --nocapture`.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_nav_browse_windowed() {
    // Build the Albums page directly (the same harness the always-run
    // `albums_grid_virtualizes_a_huge_library` test uses), so the window count is
    // read off the grid's own `albums-grid-row-*` keys.
    fn albums_view(s: &State, cx: &mut Cx<State>) -> El {
        let p = crate::current_palette(s, cx.system_dark());
        crate::views::albums::albums_page(s, &p, cx, cx.env().scale)
    }
    let mut s = State::new(PlayerHandle::offline());
    s.library = synth_library(50_000);
    s.route = Route::Albums;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, albums_view, (1100.0, 900.0), env);
    rt.frame(0.0);
    let rows = rt
        .elements()
        .into_iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("albums-grid-row-"))
        })
        .count();
    crate::perf!("nav", "browse_windowed", rows = rows as f64, n = 50000);
    // STRUCTURAL: the built row set is bounded by the viewport window, never
    // ~O(albums). Holds in debug and release, so assert unconditionally.
    assert!(
        (1..60).contains(&rows),
        "the Albums grid must window its card rows at 50k tracks (a bounded viewport \
         window, NOT ~O(albums)); got {rows} rows"
    );
}

/// PR gate: a library search/filter keystroke scales sub-quadratically with
/// library size. `views::albums::filter_albums` lowercases EACH album's name
/// (and, on a name miss, its artist) inside the filter predicate, so it allocates
/// O(albums) transient Strings (one-to-two per album): the output Vec is
/// output-sized (`into_iter().filter().collect()` moves matches, never clones the
/// whole list), but the per-album `to_lowercase()` dominates the allocation
/// count. Because the allocation is therefore O(albums), not O(matches), the
/// runner-independent invariant is a SCALING RATIO on the allocation count
/// (deterministic, measured in the same run, independent of CPU speed): doubling
/// the library must not more than ~3.5x the allocations, so linear filtering
/// (~2x) passes with margin while a quadratic blow-up fails. Per the suite
/// convention, a timing/alloc RATIO gate is guarded to release builds; the match
/// count (a structural sanity check) is asserted unconditionally. Run with:
///   `cargo test -p soul-player-rune --release --bin soul-audio-player bench_pr_nav_search_alloc -- --ignored --nocapture`.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_nav_search_alloc() {
    // A fixed, small-match query: exactly one album ("Album 0") matches at any
    // library size (no other album name or artist contains "album 0"), so the
    // OUTPUT stays constant and any growth in the measured allocation count comes
    // purely from the O(albums) per-album lowercasing, the thing the ratio gates.
    const QUERY: &str = "album 0";
    let measure_at = |n: u32| -> u64 {
        let albums = group_albums(&synth_library(n));
        let (out, probe) = alloc_probe::measure(|| filter_albums(albums, QUERY));
        // Structural sanity (unconditional): the fixed query must stay a
        // single-match query at every size, else the "constant output" premise
        // the ratio rests on would be wrong.
        assert_eq!(
            out.len(),
            1,
            "the fixed small-match query must match exactly one album at n={n}, got {}",
            out.len()
        );
        probe.allocs
    };
    let n = 25_000u32;
    let allocs_n = measure_at(n);
    let allocs_2n = measure_at(2 * n);
    let ratio = allocs_2n as f64 / allocs_n as f64;
    crate::perf!("nav", "search_alloc", allocs = allocs_n as f64, n = n);
    crate::perf!("nav", "search_alloc", allocs = allocs_2n as f64, n = 2 * n);
    crate::perf!("nav", "search_alloc", ratio = ratio, n = 2 * n);
    // RATIO gate: guarded to release (suite convention for timing/alloc ratio
    // gates). Linear per-album work gives ~2x on a doubled library; a super-linear
    // regression (a quadratic re-scan) would blow past 3.5x.
    if !cfg!(debug_assertions) {
        assert!(
            (allocs_2n as f64) < 3.5 * (allocs_n as f64),
            "library filter allocation must scale sub-quadratically: doubling the library \
             (n={n} -> {}) went {allocs_n} -> {allocs_2n} allocs (ratio {ratio:.2}), expected \
             < 3.5x (linear filtering is ~2x)",
            2 * n
        );
    }
}

// Shared harness for the two nav first-paint benches below: the cold / re-nav /
// content-ready pass over the browse routes (`run`), the skeleton-first + pre-warmed
// pass (`run_prewarm`), and the fixtures they need (`seed_playlist`, `setup_route`).
// Used by both the synthetic `bench_pr_nav_first_paint` and the real-library
// `bench_real_nav_first_paint`, which is why they live at module scope, not nested.

/// One cold / re-nav / content-ready pass over the browse routes for an already-built
/// State. `budget_ms` gates the RE-NAV first-paint (where set); the cold first paint and
/// content-ready are reported.
/// Seed a playlist of the first `count` library tracks (fabricated locators so it
/// is non-empty for the offline synthetic host too), for the Playlist route.
fn seed_playlist(s: &mut State, count: usize) -> playlists::PlaylistId {
    let pid = s.playlists.create("Bench Mix");
    let ids: Vec<u32> = s.library.iter().take(count).map(|t| t.id).collect();
    let entries: Vec<(soul_player_host::TrackLocator, _)> = ids
        .iter()
        .filter_map(|&id| {
            let v = s.track(id)?;
            let snapshot = v.snapshot();
            let locator = s
                .host
                .locator_of(id)
                .unwrap_or(soul_player_host::TrackLocator::Local {
                    path: format!("/bench/{id}.flac"),
                });
            Some((locator, snapshot))
        })
        .collect();
    for (locator, snapshot) in entries {
        s.playlists.add_entry(
            pid,
            soul_player_host::PlaylistEntry {
                locator,
                snapshot,
                mbid: None,
                track_ref: None,
                audio_key: None,
            },
        );
    }
    pid
}

/// Point `open_album` / `open_artist` / `open_playlist` at a real target for a
/// detail route (the grid groupings are warm by the time the loop reaches a detail
/// route, so reading them here is a cache hit, not a cold build).
fn setup_route(s: &mut State, route: Route, pid: playlists::PlaylistId) {
    match route {
        Route::Album => s.open_album = s.grouped_albums().first().map(|a| a.open_ref()),
        Route::Artist => {
            s.open_artist = s.grouped_artists().first().map(|a| a.name.clone());
        }
        Route::Playlist => s.open_playlist = Some(pid),
        _ => {}
    }
}

fn run(label: &str, mut s: State, budget_ms: Option<f64>) {
    s.media.wire(Arc::new(|| {})); // memory + pool (disk is skipped under cfg(test))
    // NOTE: the warmer is left UNWIRED here, so the `*_ready` accessors build
    // synchronously: this keeps the cold-first-paint a faithful RAW baseline (the
    // one-time O(library) build) and the re-nav the warm steady state. The
    // skeleton-first + pre-warmed path is measured separately in `run_prewarm`.
    let pid = seed_playlist(&mut s, 24);
    s.route = Route::Home;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, crate::view, (1280.0, 900.0), env);
    rt.frame(0.0); // mount the chrome once so we time the NAV, not first startup
    rt.frame(0.016);
    let label_slug = label.replace([' ', '='], "_");
    // `gate` = enforce the <16 ms re-nav budget on this route. Every route is gated:
    // a re-nav paints a warm (or library-independent) page, which must land within a
    // frame. Settings is a large static form (~2 ms, well under budget), gated like the
    // rest so a regression that put blocking work on its re-nav would fail the budget.
    for (name, route, gate) in [
        ("Albums", Route::Albums, true),
        ("Artists", Route::Artists, true),
        ("Tracks", Route::Library, true),
        ("Album", Route::Album, true),
        ("Artist", Route::Artist, true),
        ("Playlist", Route::Playlist, true),
        ("Settings", Route::Settings, true),
        ("Home", Route::Home, true),
    ] {
        rt.update(move |s: &mut State, _tx: &mut Tx| setup_route(s, route, pid));
        // COLD first visit: the first frame ALSO builds this page's memoized grouping /
        // resolution (a ONE-TIME, per-library cost) on top of mounting + laying out the
        // page. Reported, not gated. (The grid groupings are already warm once the loop
        // reaches a detail route, so a detail COLD isolates its own build: scan model /
        // playlist resolution / album page.)
        rt.update(|s: &mut State, _tx: &mut Tx| s.route = route);
        let t = Instant::now();
        rt.frame(1.0);
        let cold = t.elapsed();
        // content-ready: pump the visible covers (async decode on the pool) + one frame.
        let t = Instant::now();
        rt.update(|s: &mut State, _tx: &mut Tx| s.media.settle());
        rt.frame(2.0);
        let content_ready = t.elapsed();
        // RE-NAV: leave to Home, then return, repeated; the grouping is now warm, so this
        // isolates the COVER-INDEPENDENT first paint (F1). GATED on the BEST of three
        // samples, so a one-off scheduler hiccup does not flake CI while a real regression
        // (blocking work back on the view build) still fails every sample.
        let mut renav = std::time::Duration::MAX;
        for _ in 0..3 {
            rt.update(|s: &mut State, _tx: &mut Tx| s.route = Route::Home);
            rt.frame(3.0);
            rt.update(move |s: &mut State, _tx: &mut Tx| s.route = route);
            let t = Instant::now();
            rt.frame(4.0);
            renav = renav.min(t.elapsed());
        }
        let name_perf = format!("first_paint_{label_slug}_{}", name.to_lowercase());
        crate::perf!("nav", &name_perf, cold_ms = cold.as_secs_f64() * 1000.0);
        crate::perf!("nav", &name_perf, renav_ms = renav.as_secs_f64() * 1000.0);
        crate::perf!(
            "nav",
            &name_perf,
            ready_ms = content_ready.as_secs_f64() * 1000.0
        );
        if let Some(budget) = budget_ms.filter(|_| gate) {
            let ms = renav.as_secs_f64() * 1000.0;
            // The budget is a RELEASE figure; a debug build is unoptimized (~50-100x
            // slower), so gate the assert on release only and just report in debug. Run
            // `--release` to enforce it (the CI gate runs it in release).
            if cfg!(debug_assertions) {
                if ms >= budget {
                    eprintln!(
                        "    (debug build: re-nav {ms:.2} ms over the {budget:.0} ms RELEASE budget, expected; run --release to gate)"
                    );
                }
            } else {
                assert!(
                    ms < budget,
                    "[nav {label}] {name} re-nav first-paint {ms:.2} ms exceeds the \
                     {budget:.0} ms budget: a re-nav must paint within a frame, so a \
                     regression here means blocking work (cover I/O) crept back onto the view."
                );
            }
        }
        rt.update(|s: &mut State, _tx: &mut Tx| s.route = Route::Home);
        rt.frame(5.0);
    }
}

/// Skeleton-first + pre-warmed measurement for the five cold-first-visit pages (F-P1),
/// including Home (the DEFAULT landing route, whose cold first paint builds BOTH the
/// album and artist groupings), with the warmer WIRED so the off-thread build path is
/// exercised. This is where a COLD Home landing is actually measured: the `run` loop
/// above mounts the chrome at `Route::Home` first (pre-warming it), so its re-nav "Home"
/// entry can never prove a cold Home fix; here Home is mounted on a neutral route and
/// navigated to cold, so a regression to a synchronous Home would redden its gate. Per
/// page it reports two figures:
///
/// * `raw-cold` = the first frame at the page on a cold cache: the warmer has not
///   landed, so the view paints a SKELETON (no O(library) build on the UI thread).
///   Reported, not gated (it carries route-transition noise).
/// * `pre-warmed` = after the warmer (and covers) settle: the real page, windowed,
///   covers cached. GATED (`<16` ms) on the synthetic layer; this is the steady state,
///   the tripwire that reddens if the synchronous O(library) build returns to the view.
///
/// The real library prints both as NON-gated baselines (`gated` = false).
fn run_prewarm(label: &str, make: impl Fn() -> State, gated: bool) {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let label_slug = label.replace([' ', '='], "_");
    for (name, route) in [
        ("Albums", Route::Albums),
        ("Artists", Route::Artists),
        ("Album", Route::Album),
        ("Playlist", Route::Playlist),
        // Home is the DEFAULT landing route: its cold first paint builds BOTH the album
        // and artist groupings, so gate it here (a synchronous Home would blow 16 ms).
        ("Home", Route::Home),
    ] {
        let mut s = make();
        s.media.wire(Arc::new(|| {}));
        s.warmer.wire(); // the off-thread browse-model builder (F-P1)
        let pid = seed_playlist(&mut s, 24);
        // Targets for the detail routes WITHOUT warming the grid grouping: a manual
        // album ref / artist name, so the cold cache below is genuinely cold.
        if route == Route::Album {
            s.open_album = s.library.first().and_then(|t| {
                t.album.as_deref().map(|name| AlbumRef {
                    key: t.album_key,
                    name: name.to_string(),
                    album: t.album_ref,
                })
            });
        }
        s.open_playlist = Some(pid);
        // Mount the chrome on a NEUTRAL, light route (the Tracks list touches no album
        // / artist grouping), so the grouping / resolution is still cold when we
        // navigate to the page but the mount cost does not pollute the cold paint.
        s.route = Route::Library;
        let mut rt = Runtime::new(s, crate::view, (1280.0, 900.0), env);
        rt.frame(0.0);
        rt.frame(0.016);
        // RAW COLD: first paint at the page, warmer not yet landed -> a skeleton.
        rt.update(move |s: &mut State, _tx: &mut Tx| s.route = route);
        let t = Instant::now();
        rt.frame(1.0);
        let raw_cold = t.elapsed();
        // Let the off-thread builds (grouping / resolution, then the scan model the
        // real album frame kicks) and the covers settle, then measure the warm frame.
        rt.update(|s: &mut State, _tx: &mut Tx| {
            s.settle_warm();
            s.media.settle();
        });
        rt.frame(1.5);
        rt.update(|s: &mut State, _tx: &mut Tx| {
            s.settle_warm();
            s.media.settle();
        });
        // The warm steady-state paint, BEST of three (like the re-nav gate), so a
        // one-off scheduler hiccup does not flake the budget while a real regression
        // (synchronous build / blocking cover read) still fails every sample.
        let mut prewarmed = std::time::Duration::MAX;
        for i in 0..3 {
            rt.invalidate();
            let t = Instant::now();
            rt.frame(2.0 + i as f64);
            prewarmed = prewarmed.min(t.elapsed());
        }
        let name_perf = format!("prewarm_{label_slug}_{}", name.to_lowercase());
        crate::perf!(
            "nav",
            &name_perf,
            raw_cold_ms = raw_cold.as_secs_f64() * 1000.0
        );
        crate::perf!(
            "nav",
            &name_perf,
            prewarmed_ms = prewarmed.as_secs_f64() * 1000.0
        );
        // GATE the pre-warmed first-paint (the <16 ms steady state once the off-thread
        // build + covers have landed): the tripwire that goes red if the synchronous
        // O(library) build (or a blocking per-tile cover read) returns to the view. The
        // raw-cold skeleton paint is REPORTED, not gated: it is subject to mount /
        // route-transition noise, and the skeleton-first behaviour itself is pinned by
        // the always-run `albums_shows_a_skeleton_until_the_off_thread_grouping_lands`.
        if gated && !cfg!(debug_assertions) {
            let pw = prewarmed.as_secs_f64() * 1000.0;
            assert!(
                pw < 16.0,
                "[nav-prewarm {label}] {name} pre-warmed first-paint {pw:.2} ms exceeds \
                 16 ms: once the off-thread build has landed the page must paint within a \
                 frame (did the synchronous O(library) build return to the view?)."
            );
        }
    }
}

/// NAV-INSTANT PR gate (nav-latency-report B1): click -> first-paint / re-nav /
/// content-ready over the browse pages, driving the REAL top-level [`crate::view`]
/// through the `Runtime` on a purely SYNTHETIC offline-host library (no disk, no real
/// covers), so it is deterministic and runner-independent. Per route it reports
/// cold-first-paint, re-nav-first-paint, and content-ready; the re-nav paint is GATED
/// against the 16 ms single-frame deadline at the Genshin-complaint scale (2047), where it
/// must land within a frame (release-guarded, best-of-three). The offline host answers
/// `host.art` instantly (None), so this measures CPU mount/layout, NOT cover I/O (the real
/// cover-I/O layer is `bench_real_nav_first_paint`; the regression gate is the arch test +
/// the F1 stamp test).
///
/// `#[ignore]`, release: run with (note `--bin soul-audio-player` avoids rebuilding the normal
/// release bin, which may be running and locked):
///   `cargo test -p soul-player-rune --release --bin soul-audio-player bench_pr_nav_first_paint -- --ignored --nocapture`.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_nav_first_paint() {
    // ---- B1: synthetic, offline host (always runs) ----------------------------------------
    // NOTE: the offline host answers `host.art` instantly (None), so this layer measures the
    // CPU mount/layout/grouping cost, NOT cover I/O (the real cover-I/O regression gate is the
    // arch test `no_blocking_media_or_file_io_on_the_ui_thread_in_views` + the F1 stamp test).
    // The re-nav budget is gated at the Genshin-complaint scale (2047), where it is well under
    // a frame; the larger scale is reported (its cold first paint pays a bigger one-time
    // grouping cold-fill, and the 50k Tracks LIST mount is a heavier, pre-existing CPU cost
    // that list-virtualization tuning / F3 owns, unrelated to this change).
    for &n in &[2_047u32, 50_000] {
        let mut s = State::new(PlayerHandle::offline());
        s.library = synth_tracks(n);
        let budget = (n <= 2_047).then_some(16.0);
        run(&format!("synthetic n={n}"), s, budget);
    }
    // Skeleton-first + pre-warmed gates (F-P1), gated at the Genshin-complaint scale.
    run_prewarm(
        "synthetic n=2047",
        || {
            let mut s = State::new(PlayerHandle::offline());
            s.library = synth_tracks(2_047);
            s
        },
        true,
    );
}

/// NAV-INSTANT real-library layer (nav-latency-report B2): the same cold / re-nav /
/// content-ready passes as `bench_pr_nav_first_paint`, but over the REAL library at
/// `SOUL_MEDIA_BENCH_LIB` (default `E:/audio-library`, READ-ONLY), opened through the host
/// so `host.art` serves real embedded covers and the cold content-ready reflects real cover
/// I/O. This is a `bench_real_*` tier test (machine-specific, not runner-independent): it
/// SELF-SKIPS (printing a SKIP line) when the library directory is absent, and its passes are
/// NON-gated baselines (no budget assert), so it never flakes a CI that lacks the library.
///
/// `#[ignore]`, release: run with:
///   `cargo test -p soul-player-rune --release --bin soul-audio-player bench_real_nav_first_paint -- --ignored --nocapture`.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_real_nav_first_paint() {
    // ---- B2: the REAL library (read-only), if present -------------------------------------
    let root = std::env::var_os("SOUL_MEDIA_BENCH_LIB").map_or_else(
        || std::path::PathBuf::from("E:/audio-library"),
        std::path::PathBuf::from,
    );
    if root.is_dir() {
        let host = PlayerHandle::offline();
        match host.open_folder(&root) {
            Ok(views) if !views.is_empty() => {
                eprintln!(
                    "[nav real] library {} -- {} tracks (real embedded covers, read-only)",
                    root.display(),
                    views.len()
                );
                // Pre-warmed/skeleton baselines on the REAL library (NON-gated: the real
                // one-time build cost stays visible without flaking CI). Clone the host +
                // views so each page gets a fresh, genuinely-cold State.
                let host_c = host.clone();
                let views_c = views.clone();
                run_prewarm(
                    "real",
                    move || {
                        let mut s = State::new(host_c.clone());
                        s.library = views_c.clone();
                        s
                    },
                    false,
                );
                let mut s = State::new(host);
                s.library = views;
                run("real", s, None);
            }
            _ => eprintln!("[nav real] SKIP: could not open {}", root.display()),
        }
    } else {
        eprintln!(
            "[nav real] SKIP: {} absent (set SOUL_MEDIA_BENCH_LIB to a library root)",
            root.display()
        );
    }
}

/// WARM-START real-library validation (nav-latency B3): proves the instant relaunch publish
/// against the real library at `SOUL_MEDIA_BENCH_LIB` (default `E:/audio-library`, READ-ONLY).
/// Opens it cold once (the first-ever scan), captures its baked index bytes
/// (`local_index_bytes`, what the app persists), then on a FRESH handle times
/// `publish_index_bytes` - the warm-start path a relaunch takes - and asserts it reconstructs
/// the WHOLE library (same track count) reading NO audio files. The win it gates: a relaunch
/// shows the full library in a few ms instead of waiting out the multi-second rescan.
/// `bench_real_*` tier: SELF-SKIPS (prints SKIP) when the library is absent, non-gated.
///   `cargo test -p soul-player-rune --release --bin soul-audio-player bench_real_warm_start -- --ignored --nocapture`.
#[test]
#[ignore = "real-library benchmark; run with --release -- --ignored --nocapture"]
fn bench_real_warm_start() {
    let root = std::env::var_os("SOUL_MEDIA_BENCH_LIB").map_or_else(
        || std::path::PathBuf::from("E:/audio-library"),
        std::path::PathBuf::from,
    );
    if !root.is_dir() {
        eprintln!(
            "[warm-start real] SKIP: {} absent (set SOUL_MEDIA_BENCH_LIB)",
            root.display()
        );
        return;
    }
    let host = PlayerHandle::offline();
    let t = Instant::now();
    // `set_sources` (not `open_folder`): it CONFIGURES the root, so `local_index_bytes`
    // (which reads the configured local roots' baked bytes) returns it, exactly the app's path.
    let views = match host.set_sources(&[(root.clone(), true)]) {
        Ok(up) if !up.views.is_empty() => up.views,
        _ => {
            eprintln!("[warm-start real] SKIP: could not scan {}", root.display());
            return;
        }
    };
    let cold_ms = t.elapsed().as_secs_f64() * 1000.0;
    let n = views.len();
    let bytes = host.local_index_bytes();
    assert!(
        !bytes.is_empty(),
        "the scanned library has baked index bytes to persist"
    );

    // A fresh handle that only KNOWS the persisted bytes (no scan): the relaunch path.
    let host2 = PlayerHandle::offline();
    host2.configure_sources(&[(root, true)]);
    let t = Instant::now();
    let warm = host2.publish_index_bytes(bytes);
    let warm_ms = t.elapsed().as_secs_f64() * 1000.0;

    crate::perf!(
        "nav",
        "warm_start_real",
        cold_scan_ms = cold_ms,
        n = n as u64
    );
    crate::perf!(
        "nav",
        "warm_start_real",
        warm_publish_ms = warm_ms,
        n = warm.len() as u64
    );
    assert_eq!(
        warm.len(),
        n,
        "warm start publishes the whole library ({n} tracks) from the persisted index alone"
    );
    eprintln!(
        "[warm-start real] {n} tracks: cold scan {cold_ms:.0} ms -> warm publish {warm_ms:.1} ms \
         ({:.0}x faster to first browse)",
        cold_ms / warm_ms.max(0.001)
    );
}

/// End-to-end 1M-track profiling run. `#[ignore]` (slow: it builds a million
/// synthetic tracks); run with:
///   `cargo test -p soul-player-rune bench_nightly_nav_browse_1m -- --ignored --nocapture`
///
/// Drives the REAL top-level [`crate::view`] through the `Runtime` at a million tracks and
/// reports, per browse page: the COLD first-frame cost (which builds that page's
/// memoized grouping/filter) vs the WARM steady-state frame time (the "is it smooth
/// at 1M?" number), and ALLOCATIONS PER WARM FRAME (the per-frame memoization holds
/// iff this is ~0, no re-grouping/re-filtering/clone churn). Plus a resident-memory
/// estimate for the view model. Not an assertion harness; it reports numbers for a
/// human / CI scraper to read, alongside the `bench_*_at_scale` micro-benchmarks it
/// complements.
#[test]
#[ignore]
fn bench_nightly_nav_browse_1m() {
    const N: u32 = 1_000_000;
    // Realistic fan-out: ~12 tracks/album, ~8 albums/artist, 10 genres
    // => ~83k albums, ~10.4k artists, 10 genres at 1M (the string-interning target).
    let lib: Vec<TrackView> = synth_tracks(N);

    // ---- Resident view-model footprint (the dominant terms) ----
    let n = N as usize;
    let struct_sz = std::mem::size_of::<TrackView>();
    let vec_mb = (n * struct_sz) as f64 / 1e6;
    // Unique titles ("Track {i}"): heap content only (the 24-byte String header sits
    // inside the struct). Averaged over an even sample.
    let sample: Vec<usize> = (0..N)
        .step_by(n / 200)
        .map(|i| format!("Track {i}").len())
        .collect();
    let title_mb = (sample.iter().sum::<usize>() as f64 / sample.len() as f64) * n as f64 / 1e6;
    // Interned artist/album/genre: each DISTINCT value stored once (16-byte Arc
    // header + content). The 16-byte fat pointers per field are already in struct_sz.
    let distinct_mb = ((n / 96) * (16 + 12) + (n / 12) * (16 + 11) + 10 * (16 + 7)) as f64 / 1e6;
    crate::perf!(
        "nav",
        "browse_1m_resident",
        struct_bytes = struct_sz as f64,
        n = N
    );
    crate::perf!("nav", "browse_1m_resident", mb_structs = vec_mb, n = N);
    crate::perf!("nav", "browse_1m_resident", mb_titles = title_mb, n = N);
    crate::perf!(
        "nav",
        "browse_1m_resident",
        mb_interned = distinct_mb,
        n = N
    );
    crate::perf!(
        "nav",
        "browse_1m_resident",
        mb_total = vec_mb + title_mb + distinct_mb,
        n = N
    );

    // ---- Frame-time + allocations per browse page ----
    let mut s = State::new(PlayerHandle::offline());
    s.library = lib;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, crate::view, (1280.0, 900.0), env);

    let warm_avg = |rt: &mut Runtime<State>, frames: u32| -> Duration {
        let t = Instant::now();
        for i in 0..frames {
            rt.frame(f64::from(i) * 0.016);
        }
        t.elapsed() / frames
    };

    for route in [Route::Library, Route::Albums, Route::Artists, Route::Genres] {
        let slug = match route {
            Route::Library => "browse_1m_library",
            Route::Albums => "browse_1m_albums",
            Route::Artists => "browse_1m_artists",
            Route::Genres => "browse_1m_genres",
            _ => "browse_1m_other",
        };
        rt.update(move |s: &mut State, _tx: &mut Tx| s.route = route);
        let t = Instant::now();
        rt.frame(1000.0); // COLD: builds this page's memoized grouping / filter
        let cold = t.elapsed();
        let avg = warm_avg(&mut rt, 60); // WARM steady-state
        // A COMMITTING frame: `invalidate` re-runs the view, which is what a playback
        // tick does ~8x/sec. This is the per-frame cost that matters DURING use; a
        // non-committing frame hides it. With `virtual_rows_version` in place this is
        // O(window), not the O(count) per-row re-keying it was.
        rt.invalidate();
        let (_, p) = alloc_probe::measure(|| rt.frame(9999.0));
        crate::perf!("nav", slug, cold_ms = cold.as_secs_f64() * 1000.0, n = N);
        crate::perf!("nav", slug, warm_ms = avg.as_secs_f64() * 1000.0, n = N);
        crate::perf!("nav", slug, commit_allocs = p.allocs as f64, n = N);
    }

    // ---- A search keystroke on the Tracks page: re-filter 1M once, memoized after ----
    rt.update(|s: &mut State, _tx: &mut Tx| {
        s.route = Route::Library;
        s.library_search = rune::TextEdit::new("track 5");
    });
    let t = Instant::now();
    rt.frame(5000.0); // COLD: visible_tracks re-filters the whole library once
    let search_cold = t.elapsed();
    let search_warm = warm_avg(&mut rt, 30);
    crate::perf!(
        "nav",
        "browse_1m_search",
        cold_ms = search_cold.as_secs_f64() * 1000.0,
        n = N
    );
    crate::perf!(
        "nav",
        "browse_1m_search",
        warm_ms = search_warm.as_secs_f64() * 1000.0,
        n = N
    );
}

/// Diagnostic: breaks the 1M cold-open cost down by memoized method, to pinpoint
/// what a page's first frame actually spends its time on. `#[ignore]`; run with
///   `cargo test -p soul-player-rune --release bench_nightly_nav_cold_open -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_nightly_nav_cold_open() {
    const N: u32 = 1_000_000;
    let lib: Vec<TrackView> = synth_tracks(N);
    let mut s = State::new(PlayerHandle::offline());
    s.library = lib;
    // Time an expression and report it as a `PERF nav/<name> breakdown_ms=<ms> n=<n>` line
    // (`breakdown_ms`: this is the cold-open-breakdown-by-method diagnostic's per-step time).
    macro_rules! timed {
        ($name:expr, $n:expr, $e:expr) => {{
            let t = Instant::now();
            let v = $e;
            crate::perf!(
                "nav",
                $name,
                breakdown_ms = t.elapsed().as_secs_f64() * 1000.0,
                n = $n
            );
            v
        }};
    }
    // COLD (first call after a library load):
    let _ = timed!("cold_library_fingerprint", N, s.library_fingerprint());
    let _ = timed!("cold_library_arc", N, s.library_arc());
    let _ = timed!("cold_track_positions", N, s.track_positions());
    let _ = timed!("cold_visible_tracks", N, s.visible_tracks(""));
    let _ = timed!("cold_grouped_albums", N, s.grouped_albums());
    let _ = timed!("cold_grouped_artists", N, s.grouped_artists());
    let _ = timed!("cold_grouped_genres", N, s.grouped_genres());
    // WARM (cache hit):
    let _ = timed!("warm_library_arc", N, s.library_arc());
    let _ = timed!("warm_track_positions", N, s.track_positions());
    let _ = timed!("warm_grouped_albums", N, s.grouped_albums());

    // Isolate the FRAME cost from the data-prep: s's caches are now all warm, so
    // the first frame below pays only view() + layout, not the memoized rebuilds.
    let mut rt = Runtime::new(
        s,
        crate::view,
        (1280.0, 900.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.update(|s: &mut State, _tx: &mut Tx| s.route = Route::Library);
    let (first_frame, ff_probe) = {
        let t = Instant::now();
        let (_, p) = alloc_probe::measure(|| rt.frame(1.0));
        (t.elapsed(), p)
    };
    crate::perf!(
        "nav",
        "frame_first_1m",
        breakdown_ms = first_frame.as_secs_f64() * 1000.0,
        n = N
    );
    crate::perf!(
        "nav",
        "frame_first_1m",
        allocs = ff_probe.allocs as f64,
        n = N
    );
    let _ = timed!("frame_second_1m", N, rt.frame(2.0));
    // A COMMITTING frame: `invalidate` forces the view to re-run, which is what a
    // playback Tick does ~8x/sec. WITHOUT virtual_rows_version the tracks list
    // re-keys all 1M rows (a format! per row) on every such commit.
    rt.invalidate();
    let (_, commit_probe) = alloc_probe::measure(|| rt.frame(10.0));
    rt.invalidate();
    let _ = timed!("frame_committing_1m", N, rt.frame(11.0));
    crate::perf!(
        "nav",
        "frame_committing_1m",
        allocs = commit_probe.allocs as f64,
        n = N
    );

    // Same first frame at a TINY library, to see whether the frame cost scales
    // with N (a layout/virtual_rows O(library) cost) or is fixed framework warmup.
    let mut s2 = State::new(PlayerHandle::offline());
    s2.library = (0..1000u32)
        .map(|i| TrackView {
            id: i,
            title: Some(format!("Track {i}")),
            artist: Some(Arc::from("A")),
            album: Some(Arc::from("Al")),
            genre: Some(Arc::from("G")),
            duration_secs: 1.0,
            remote_source: None,
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some("Al")),
            ..Default::default()
        })
        .collect();
    let mut rt2 = Runtime::new(
        s2,
        crate::view,
        (1280.0, 900.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt2.update(|s: &mut State, _tx: &mut Tx| s.route = Route::Library);
    let _ = timed!("frame_first_1k", 1000u32, rt2.frame(1.0));
}

/// Reports the cold first-paint of a browse page WHILE a scan is live - the path every other
/// nav bench missed, because none of them ever set `scan_progress`. It is the nav-freeze
/// scenario: a first browse during a big library's scan used to build the O(library) grouping
/// synchronously on the UI thread. With the fix the grouping builds OFF the UI thread even
/// during a scan, so this first paint is a skeleton (O(window)), not the grouping. The HARD
/// regression gate is the always-run structural test
/// `the_albums_page_is_skeleton_first_then_grid_during_a_scan_e2e` (plus the artist-detail
/// skeleton test); this prints the wall-clock so a regression (grouping back on the UI thread
/// during a scan) also shows up as a number. Each sample is a FRESH, genuinely-cold State, so
/// the measured frame is the skeleton (the off-thread build has not landed yet). `#[ignore]`,
/// release:
///   `cargo test -p soul-player-rune --release --bin soul-audio-player bench_nightly_nav_scan_active -- --ignored --nocapture`.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_nightly_nav_scan_active() {
    for &(name, route) in &[("albums", Route::Albums), ("artists", Route::Artists)] {
        let mut best = Duration::MAX;
        for _ in 0..3 {
            let mut s = State::new(PlayerHandle::offline());
            s.library = synth_tracks(50_000);
            s.media.wire(Arc::new(|| {}));
            s.warmer.wire();
            // A live scan: the branch that used to force a synchronous O(library) build.
            s.scan_progress = Some(soul_player_host::ScanProgress {
                phase: soul_player_host::ScanPhase::Extracting,
                done: 1,
                total: 2,
            });
            s.route = Route::Library; // mount the chrome on a neutral route first
            let env = Env {
                system_dark: true,
                scale: 2.0,
            };
            let mut rt = Runtime::new(s, crate::view, (1280.0, 900.0), env);
            rt.frame(0.0);
            rt.frame(0.016);
            // Navigate to the browse page while the scan is live and time the first paint.
            rt.update(move |s: &mut State, _tx: &mut Tx| s.route = route);
            let t = Instant::now();
            rt.frame(1.0); // cold, mid-scan: a skeleton, built off the UI thread (not O(library))
            best = best.min(t.elapsed());
        }
        let slug = format!("scan_active_first_paint_{name}");
        crate::perf!(
            "nav",
            &slug,
            cold_ms = best.as_secs_f64() * 1000.0,
            n = 50_000
        );
    }
}
