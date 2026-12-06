//! Home bento-page scale benches, following `nav.rs`/`queue.rs`'s pattern so every
//! scale/profiling bench in the crate lives under the shared `perf` harness. Three
//! tiers run here:
//!
//! * PR-tier gates (`bench_pr_*`): `bench_pr_home_pick_memo_holds` pins the Home
//!   pick layer's memo-holds claim (Task 1/3's `(fingerprint, seed)`-keyed cache on
//!   `State::home_picks`) -- a STRUCTURAL, unconditional rebuild-count invariant,
//!   mirrored on `queue::bench_pr_queue_steady_tick_memo`; `bench_pr_home_pick_alloc_sublinear`
//!   pins that the FIRST `home_picks` recompute (a cache miss) scales sub-quadratically
//!   with the album count, and that a cache hit allocates far less than a miss, both
//!   allocation-RATIO gates release-guarded per the suite convention (mirrors
//!   `nav::bench_pr_nav_search_alloc`); `bench_pr_home_render_windowed` pins that the
//!   bento shows a BOUNDED small set of tiles at scale, never ~O(albums) -- a
//!   STRUCTURAL invariant asserted unconditionally, mirrored on
//!   `nav::bench_pr_nav_browse_windowed`.
//! * Nightly-tier report (`bench_nightly_home_1m`): the same memo-holds gate plus a
//!   render report, at 1M tracks -- the scale where a memo or windowing regression
//!   would actually show up.
//! * Real-library layer (`bench_real_home_first_paint`): the same checks against the
//!   real on-disk library at `SOUL_MEDIA_BENCH_LIB` (default `E:/audio-library`,
//!   read-only), self-skipping (printing a SKIP line) when it is absent. NON-gated
//!   (no budget assert), mirroring `nav::bench_real_nav_first_paint` exactly.
//!
//! Every wall-clock, allocation, or tile-count figure is reported through the
//! [`crate::perf!`] macro in the `PERF <area>/<name> <metric>=<value> [n=<n>]` line
//! format, never via an ad-hoc `println!`/`eprintln!`. All benches are `#[test]
//! #[ignore]`: run them on demand with `--ignored` (the release gates additionally
//! want `--release`).

use std::time::Instant;

use rune::{Cx, El, Env, Runtime};
use soul_player_host::PlayerHandle;

use super::generators::synth_library;
use crate::{Route, State, home_pick_builds, reset_home_pick_builds};

/// Builds the Home page directly (bypassing the top-level chrome/routing), the same
/// isolation `nav::bench_pr_nav_browse_windowed`'s `albums_view` uses for the Albums
/// grid: this lets a render bench count Home's OWN built tiles, not the whole app
/// shell's.
fn home_view(s: &State, cx: &mut Cx<State>) -> El {
    let p = crate::current_palette(s, cx.system_dark());
    crate::views::home::home_page(s, &p, cx, cx.env().scale)
}

/// Ensures the album/artist groupings backing Home's bento sections are READY before
/// a render measurement, so the frame paints the real page instead of the
/// cold-first-visit skeleton (F-P1). The synthetic offline host these benches use
/// never wires the warmer, so `grouped_albums_ready`/`grouped_artists_ready` already
/// build synchronously on the very first call; this loop is a defensive mirror of how
/// the nav benches prime the grid grouping before measuring, in case a future
/// warmer-wiring change makes Home's cold build genuinely async too. Panics (a setup
/// failure, not a timing flake) if the groupings never land.
fn prime_home_groupings(s: &State) {
    for _ in 0..8 {
        if s.grouped_albums_ready().is_some() && s.grouped_artists_ready().is_some() {
            return;
        }
    }
    panic!("Home's album/artist groupings never became ready");
}

/// Counts the Home page's built tiles: the featured band's, crate-digging band's,
/// AND genre-discovery section's album tiles (all `album_card`'s fixed
/// `"album-{slot}"` key, since Task 2 replaced the old static Genres preview's
/// `genre_tile`s with a handful of real, playable albums), plus the featured
/// band's own container/track-tile keys (`"home-band-*"`, e.g. the Time-Capsule
/// big tile and its eyebrow). A fixed, small set regardless of library size is the
/// whole point of the bento: it ALWAYS shows a handful of picks, never ~O(albums).
fn count_home_tiles(rt: &Runtime<State>) -> usize {
    rt.elements()
        .into_iter()
        .filter(|e| {
            e.key.as_deref().is_some_and(|k| {
                k.starts_with("album-")
                    || k.starts_with("genre-tile-")
                    || k.starts_with("home-band-")
                    || k.starts_with("home-recents-")
            })
        })
        .count()
}

/// PR gate: `State::home_picks`'s pick layer (Task 1/3) is memoized by
/// `(library_fingerprint, home_seed)`: a repeated read over an UNCHANGED library and
/// seed must be a cache hit every time, so the O(albums) recompute (rediscovery pick +
/// band-pool sample) happens ONCE, not per render. A rebuild-count equality is a
/// runner-independent STRUCTURAL invariant, not a timing figure, so (per the suite's
/// assert-guard doctrine) it is asserted UNCONDITIONALLY, in both debug and release,
/// like `queue::bench_pr_queue_steady_tick_memo`. Run with:
///   `cargo test -p soul-player-rune --bin soul-player bench_pr_home_pick_memo_holds -- --ignored --nocapture`.
#[test]
#[ignore = "exercises the full home_picks harness; run explicitly"]
fn bench_pr_home_pick_memo_holds() {
    let mut s = State::new(PlayerHandle::offline());
    s.library = synth_library(50_000);

    reset_home_pick_builds();
    let _ = s.home_picks(); // fill: the one real recompute
    for _ in 0..64 {
        let _ = s.home_picks(); // repeated reads over the SAME (fingerprint, seed)
    }
    let builds = home_pick_builds();
    crate::perf!(
        "home",
        "pick_memo_holds",
        rebuilds = (builds.saturating_sub(1)) as f64,
        n = 50_000
    );
    // UNCONDITIONAL: the pick cache must hold perfectly over an unchanged library and
    // seed. If this ever genuinely recomputes, that is a real memo regression -- do
    // NOT weaken this assert to paper over it.
    assert_eq!(
        builds, 1,
        "[home pick-memo-holds] {builds} home_picks recomputes over 65 calls at an \
         unchanged (fingerprint, seed): the pick cache must hold, the O(albums) \
         recompute must happen once, not per render"
    );
}

/// PR gate: `State::home_picks`'s first recompute (a cache MISS, forced here by
/// measuring a FRESH `State` at each scale so the cache starts empty) allocates
/// sub-quadratically in the album count -- it samples `pick::rediscover` and
/// `pick::sample_excluding` over `grouped_albums()`, O(albums) work, never O(albums^2).
/// Because the allocation is therefore O(albums), the runner-independent invariant is a
/// SCALING RATIO on the allocation count (deterministic, measured in the same run,
/// independent of CPU speed): doubling the album count must not more than ~3.5x the
/// allocations. A second call over the SAME (fingerprint, seed) -- a cache HIT -- must
/// allocate far less than the miss that filled it, since it only clones the cached
/// `Rc<HomePicks>` (a refcount bump, no heap allocation). Per the suite convention, both
/// ratio gates are guarded to release builds, mirroring `nav::bench_pr_nav_search_alloc`.
/// Run with:
///   `cargo test -p soul-player-rune --release --bin soul-player bench_pr_home_pick_alloc_sublinear -- --ignored --nocapture`.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_home_pick_alloc_sublinear() {
    fn miss_allocs(n: u32) -> (u64, State) {
        let mut s = State::new(PlayerHandle::offline());
        s.library = synth_library(n);
        // A fresh State's pick cache starts empty, so this first call is always a
        // genuine cache MISS.
        let (_, probe) = alloc_probe::measure(|| {
            let _ = s.home_picks();
        });
        (probe.allocs, s)
    }

    let n = 25_000u32;
    let (allocs_n, s_n) = miss_allocs(n);
    let (allocs_2n, _s_2n) = miss_allocs(2 * n);
    let ratio = allocs_2n as f64 / allocs_n as f64;
    crate::perf!("home", "pick_alloc", allocs = allocs_n as f64, n = n);
    crate::perf!("home", "pick_alloc", allocs = allocs_2n as f64, n = 2 * n);
    crate::perf!("home", "pick_alloc", ratio = ratio, n = 2 * n);

    // A second call over the SAME (fingerprint, seed) is a cache HIT.
    let (_, hit_probe) = alloc_probe::measure(|| {
        let _ = s_n.home_picks();
    });
    let hit_allocs = hit_probe.allocs;
    crate::perf!("home", "pick_alloc_hit", allocs = hit_allocs as f64, n = n);

    // RATIO gates: guarded to release (suite convention for timing/alloc ratio gates).
    // Linear per-album work gives ~2x on a doubled album count; a super-linear
    // regression (a quadratic re-scan) would blow past 3.5x.
    if !cfg!(debug_assertions) {
        assert!(
            (allocs_2n as f64) < 3.5 * (allocs_n as f64),
            "home_picks' first recompute must scale sub-quadratically with the album \
             count: doubling n={n} -> {} went {allocs_n} -> {allocs_2n} allocs \
             (ratio {ratio:.2}), expected < 3.5x (linear work is ~2x)",
            2 * n
        );
        assert!(
            hit_allocs.saturating_mul(10) < allocs_n.max(1),
            "a home_picks cache HIT allocated {hit_allocs} (vs {allocs_n} for the MISS \
             that filled it): a hit must allocate far less, it only clones the cached Rc"
        );
    }
}

/// PR gate: the Home bento shows a BOUNDED small set of tiles at scale, never
/// ~O(albums) -- the featured band's handful of picks, the Genres preview's capped
/// row, and the crate-digging band's fixed strip all stay the same size regardless of
/// library size. Drives the REAL `home_page` (see [`home_view`]) through the
/// `rune::Runtime` harness at a 50k-track synthetic library, with the album/artist
/// groupings primed first (see [`prime_home_groupings`]) so the frame paints the real
/// bento, not the cold-first-visit skeleton. This is a STRUCTURAL invariant that holds
/// in both debug and release builds, so it is asserted UNCONDITIONALLY, mirrored on
/// `nav::bench_pr_nav_browse_windowed`. Run with:
///   `cargo test -p soul-player-rune --release --bin soul-player bench_pr_home_render_windowed -- --ignored --nocapture`.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_home_render_windowed() {
    let mut s = State::new(PlayerHandle::offline());
    s.library = synth_library(50_000);
    s.route = Route::Home;
    prime_home_groupings(&s);

    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, home_view, (1280.0, 900.0), env);
    rt.frame(0.0);
    let tiles = count_home_tiles(&rt);
    crate::perf!("home", "render_tiles", tiles = tiles as f64, n = 50000);
    // STRUCTURAL: the built tile set is bounded by the bento's fixed handful of
    // sections, never ~O(albums). Holds in debug and release, so assert
    // unconditionally.
    assert!(
        (1..64).contains(&tiles),
        "the Home bento must show a BOUNDED small set of tiles at 50k tracks (a fixed \
         handful across the band + recents + genre + crate sections, regardless of \
         library size), NOT ~O(albums); got {tiles} tiles"
    );
}

/// Nightly 1M-track report: the same memo-holds invariant as
/// `bench_pr_home_pick_memo_holds` (kept as a hard gate even at this scale -- a
/// rebuild-count equality is a structural fact, not a timing figure), plus the
/// render-tile-count and frame-time numbers reported (not gated) at the scale where a
/// memo or windowing regression would actually show up. `#[ignore]` (slow: it builds a
/// million synthetic tracks); run with:
///   `cargo test -p soul-player-rune --release --bin soul-player bench_nightly_home_1m -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_nightly_home_1m() {
    const N: u32 = 1_000_000;
    let mut s = State::new(PlayerHandle::offline());
    s.library = synth_library(N);

    reset_home_pick_builds();
    let t = Instant::now();
    let _ = s.home_picks();
    let cold_ms = t.elapsed().as_secs_f64() * 1000.0;
    for _ in 0..64 {
        let _ = s.home_picks();
    }
    let builds = home_pick_builds();
    crate::perf!("home", "pick_memo_holds_1m", cold_ms = cold_ms, n = N);
    crate::perf!(
        "home",
        "pick_memo_holds_1m",
        rebuilds = (builds.saturating_sub(1)) as f64,
        n = N
    );
    assert_eq!(
        builds, 1,
        "[home pick-memo-holds 1M] {builds} home_picks recomputes over 65 calls: the \
         pick cache must hold at scale too, not just for a modest library"
    );

    s.route = Route::Home;
    prime_home_groupings(&s);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, home_view, (1280.0, 900.0), env);
    let t = Instant::now();
    rt.frame(0.0);
    let cold_frame_ms = t.elapsed().as_secs_f64() * 1000.0;
    let tiles = count_home_tiles(&rt);
    rt.invalidate();
    let t = Instant::now();
    rt.frame(0.016);
    let warm_frame_ms = t.elapsed().as_secs_f64() * 1000.0;
    crate::perf!("home", "render_tiles_1m", tiles = tiles as f64, n = N);
    crate::perf!("home", "render_cold_ms_1m", ms = cold_frame_ms, n = N);
    crate::perf!("home", "render_warm_ms_1m", ms = warm_frame_ms, n = N);
}

/// Home real-library baseline (NON-gated): the same memo-holds + render checks as
/// above, but against the REAL on-disk library at `SOUL_MEDIA_BENCH_LIB` (default
/// `E:/audio-library`, read-only). This is a `bench_real_*` tier test
/// (machine-specific, not runner-independent): it SELF-SKIPS (printing a SKIP line)
/// when the library directory is absent, and its passes are NON-gated baselines (no
/// budget assert), so it never flakes a CI that lacks the library. Mirrors
/// `nav::bench_real_nav_first_paint` exactly. Run with:
///   `cargo test -p soul-player-rune --release --bin soul-player bench_real_home_first_paint -- --ignored --nocapture`.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_real_home_first_paint() {
    let root = std::env::var_os("SOUL_MEDIA_BENCH_LIB").map_or_else(
        || std::path::PathBuf::from("E:/audio-library"),
        std::path::PathBuf::from,
    );
    if root.is_dir() {
        let host = PlayerHandle::offline();
        match host.open_folder(&root) {
            Ok(views) if !views.is_empty() => {
                let n = views.len();
                eprintln!(
                    "[home real] library {} -- {n} tracks (real embedded covers, read-only)",
                    root.display()
                );
                let mut s = State::new(host);
                s.library = views;
                s.route = Route::Home;

                reset_home_pick_builds();
                let t = Instant::now();
                let _ = s.home_picks();
                let pick_cold_ms = t.elapsed().as_secs_f64() * 1000.0;
                let t = Instant::now();
                let _ = s.home_picks();
                let pick_hit_ms = t.elapsed().as_secs_f64() * 1000.0;

                prime_home_groupings(&s);
                let env = Env {
                    system_dark: true,
                    scale: 2.0,
                };
                let mut rt = Runtime::new(s, home_view, (1280.0, 900.0), env);
                let t = Instant::now();
                rt.frame(0.0);
                let cold_frame_ms = t.elapsed().as_secs_f64() * 1000.0;
                let tiles = count_home_tiles(&rt);
                rt.invalidate();
                let t = Instant::now();
                rt.frame(0.016);
                let warm_frame_ms = t.elapsed().as_secs_f64() * 1000.0;

                crate::perf!(
                    "home",
                    "real_first_paint",
                    pick_cold_ms = pick_cold_ms,
                    n = n as u64
                );
                crate::perf!(
                    "home",
                    "real_first_paint",
                    pick_hit_ms = pick_hit_ms,
                    n = n as u64
                );
                crate::perf!(
                    "home",
                    "real_first_paint",
                    cold_frame_ms = cold_frame_ms,
                    n = n as u64
                );
                crate::perf!(
                    "home",
                    "real_first_paint",
                    warm_frame_ms = warm_frame_ms,
                    n = n as u64
                );
                crate::perf!(
                    "home",
                    "real_first_paint",
                    tiles = tiles as f64,
                    n = n as u64
                );
            }
            _ => eprintln!("[home real] SKIP: could not open {}", root.display()),
        }
    } else {
        eprintln!(
            "[home real] SKIP: {} absent (set SOUL_MEDIA_BENCH_LIB to a library root)",
            root.display()
        );
    }
}
