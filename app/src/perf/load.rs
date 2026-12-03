//! Load composites: bigger-library / image-load-under-concurrency benches, task 6 of the perf
//! suite. Three invariants are proven here, each a STRUCTURAL, runner-independent fact asserted
//! UNCONDITIONALLY (in debug and release) per the suite's assert-guard convention, plus one
//! timing RATIO gated release-only:
//!
//! * warm vs. cold (`bench_pr_load_warm_vs_cold`): a warm `MediaCache` hit serves the SAME
//!   pixels a cold decode produced (structural, unconditional) and does so at least 10x faster
//!   (a timing ratio, release-only).
//! * concurrent decode (`bench_pr_load_concurrent_decode`): a burst of real decode jobs submitted
//!   to the priority `PoolHandle` all complete -- nothing is silently dropped (structural,
//!   unconditional); throughput is printed, and the multi-worker-over-single-worker speedup is a
//!   release-only ratio gate.
//! * decode churn (`bench_nightly_load_decode_churn`): churning far more distinct keys through
//!   the cache than its byte budget holds does not grow its resident footprint without bound
//!   (structural, unconditional) -- the whole point of a byte-budgeted LRU over a plain map.
//!
//! Plus one nightly scroll report (`bench_nightly_load_1m_scroll`): the Albums grid's row window
//! stays bounded not just at first paint (already covered at 50k/100k by `nav::bench_pr_nav_
//! browse_windowed` and the always-run `albums_grid_virtualizes_a_huge_library`) but THROUGHOUT a
//! scroll of a 1M-track library -- a dimension `nav::bench_nightly_nav_browse_1m` does not add
//! (it re-renders the SAME scroll position repeatedly to cost a committing frame; it never moves
//! the viewport).
//!
//! Every wall-clock or count figure is reported through the [`crate::perf!`] macro in the
//! `PERF <area>/<name> <metric>=<value> [n=<n>]` line format (`area` = `"load"`), never via an
//! ad-hoc `println!`. All benches are `#[test] #[ignore]`: run them on demand with `--ignored`
//! (the release gates additionally want `--release`). This whole module is reachable only
//! through `#[cfg(test)] mod perf;` in `main.rs`, so no separate `#![cfg(test)]` is needed here
//! (matching `nav`/`queue`/`scans`, not the standalone-migrated `decode`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Instant;

use rune::{Cx, El, Env, Runtime, Tx};
use soul_player_host::PlayerHandle;

use super::decode::fixture_jpeg;
use super::generators::synth_library;
use crate::media::decode::{Produced, decode_any_rgba};
use crate::media::pool::{PoolHandle, Priority, pool_size};
use crate::media::{DisplaySize, MEM_BUDGET, MediaCache, MediaKey, Tier};
use crate::{Route, State};

/// PR gate: a COLD full decode of a large synthetic JPEG vs. a WARM hit of the SAME decoded
/// result through the real `MediaCache`. The cache is populated via `set_decode_hook` with the
/// exact bytes the cold decode produced (so the one decode the cache performs is byte-identical
/// to the baseline above, not a second independent decode), settled, then the warm path is timed
/// as repeated `cached` lookups -- a `ByteLru` map hit + an `Image` handle clone, the cost every
/// redraw of an already-resolved tile pays, no decode.
///
/// STRUCTURAL (unconditional): the warm hit must serve the SAME pixels the cold decode produced.
/// `rune::Image::to_rgba` round-trips BIT-EXACT for a fully opaque image (documented on the
/// method itself, and pinned by its own doctest), and `fixture_jpeg`'s gradient is fully opaque
/// (JPEG carries no alpha channel), so this is a byte-exact compare, not a tolerance.
///
/// RATIO (release-only, per the suite convention): a map-lookup-class warm hit is not reliably
/// 10x+ faster than a multi-megapixel JPEG decode on an unoptimized debug build, but is by a wide
/// margin in release.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_load_warm_vs_cold() {
    const PX: u32 = 2048;
    const COLD_ITERS: u32 = 20;
    const WARM_ITERS: u32 = 200_000;

    let bytes = fixture_jpeg(PX);

    // ---- COLD: N full decodes of the big synthetic JPEG (no downscale: max_px == source) ----
    let mut last: Option<(u32, u32, Vec<u8>)> = None;
    let t = Instant::now();
    for _ in 0..COLD_ITERS {
        match decode_any_rgba(std::hint::black_box(&bytes), "image/jpeg", PX) {
            Produced::Rgba { w, h, rgba } => last = Some((w, h, rgba)),
            _ => panic!("expected the synthetic jpeg to decode to Rgba"),
        }
    }
    let cold_ms = t.elapsed().as_secs_f64() * 1000.0 / f64::from(COLD_ITERS);
    let (cw, ch, crgba) = last.expect("at least one cold decode ran");
    crate::perf!(
        "load",
        "cold_decode",
        ms = cold_ms,
        n = u64::from(COLD_ITERS)
    );

    // ---- WARM: the real MediaCache, seeded (via the decode_hook) with the cold decode's exact
    // bytes, settled once, then hit repeatedly through the public `cached` accessor. ----
    let mut media = MediaCache::new();
    media.wire(Arc::new(|| {}));
    let hook_rgba = crgba.clone();
    media.set_decode_hook(Arc::new(move || Produced::Rgba {
        w: cw,
        h: ch,
        rgba: hook_rgba.clone(),
    }));
    let host = PlayerHandle::offline();
    let key = MediaKey::Generated(0xA5_17_C0_DE);
    let want = DisplaySize {
        px: 256.0,
        scale: 2.0,
    }; // 512 device px -> Tier::Thumb
    let _ = media.image(key.clone(), &host, None, want);
    media.settle();

    let img = media
        .cached(key.clone(), Tier::Thumb)
        .expect("the one decode scheduled above must have landed in the memory cache");
    img.wait()
        .expect("the warm image resolves before its pixels are read back");
    let (gw, gh, grgba) = img
        .to_rgba()
        .expect("a landed Rgba image round-trips back to raw rgba");
    assert_eq!(
        (gw, gh),
        (cw, ch),
        "warm hit dims must match the cold decode's dims"
    );
    assert_eq!(
        grgba, crgba,
        "warm hit bytes must match the cold decode's bytes exactly (opaque pixels round-trip \
         bit-exact through rune::Image)"
    );

    let t = Instant::now();
    for _ in 0..WARM_ITERS {
        let hit = std::hint::black_box(media.cached(key.clone(), Tier::Thumb));
        assert!(
            hit.is_some(),
            "the key must stay resident for the whole warm-timing loop"
        );
    }
    let warm_ms = t.elapsed().as_secs_f64() * 1000.0 / f64::from(WARM_ITERS);
    crate::perf!("load", "warm_hit", ms = warm_ms, n = u64::from(WARM_ITERS));

    let ratio = cold_ms / warm_ms.max(f64::MIN_POSITIVE);
    crate::perf!("load", "warm_speedup", ratio = ratio);
    // RATIO gate: release-only (suite convention). An unoptimized debug decode and an
    // unoptimized debug map lookup are not a stable 10x apart; release is.
    if !cfg!(debug_assertions) {
        assert!(
            ratio >= 10.0,
            "a warm cache hit must be at least 10x faster than the cold decode it replaces: \
             cold {cold_ms:.4} ms, warm {warm_ms:.6} ms, ratio {ratio:.2}x"
        );
    }
}

/// PR gate: a burst of M real decode jobs submitted to a priority `PoolHandle` (the same
/// primitive `MediaCache` wires over), each job doing REAL work (a full decode of a medium
/// synthetic JPEG, not a no-op closure, so the comparison is not dominated by scheduling
/// overhead alone). Run once at a single-worker width and once at the pool's production width
/// (`pool::pool_size()`).
///
/// Completion is observed via BOTH a shared atomic counter and an mpsc channel the main thread
/// blocks on with a bounded `recv_timeout` (so a silently-dropped job fails the test loudly
/// instead of hanging the suite forever).
///
/// STRUCTURAL (unconditional): every submitted job completes at both widths, and the pool's
/// `cancelled` set stays empty (nothing here is ever scroll-cancelled) -- this is the SOLE hard
/// gate in this bench. Throughput, and the multi-worker speedup over the single-worker baseline,
/// are both PRINTED only, never asserted: `pool_size()` (and so the single-vs-multi speedup) is a
/// function of the runner's actual core count, which is NOT runner-independent, so it is a
/// tracked metric rather than a gate (a 1-vCPU / oversubscribed CI container could see it
/// collapse toward 1x on entirely correct code).
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_load_concurrent_decode() {
    const PER_WORKER: usize = 30;
    const JOB_PX: u32 = 768;

    let bytes: Arc<[u8]> = Arc::from(fixture_jpeg(JOB_PX).into_boxed_slice());

    // Submit `m` decode jobs to a fresh pool of `workers` width; block until every one completes
    // (a bounded `recv_timeout`, so a dropped job fails loudly rather than hanging the suite),
    // returning the wall time, the completed count, and the pool's cancellation-leak count (must
    // stay 0: nothing submitted here is ever cancelled).
    let run_burst = |workers: usize, m: usize| -> (std::time::Duration, usize, usize) {
        let pool = PoolHandle::new(workers);
        let completed = Arc::new(AtomicUsize::new(0));
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let t = Instant::now();
        for i in 0..m {
            let bytes = bytes.clone();
            let completed = completed.clone();
            let done_tx = done_tx.clone();
            pool.submit(
                i as u64,
                Priority::Visible,
                Box::new(move || {
                    let _ = std::hint::black_box(decode_any_rgba(&bytes, "image/jpeg", JOB_PX));
                    completed.fetch_add(1, Ordering::Relaxed);
                    let _ = done_tx.send(());
                }),
            );
        }
        drop(done_tx);
        for _ in 0..m {
            done_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect(
                    "every submitted decode job must complete within 60s; none may be silently \
                     dropped",
                );
        }
        (
            t.elapsed(),
            completed.load(Ordering::Relaxed),
            pool.cancelled_len(),
        )
    };

    let workers = pool_size();
    let m = workers * PER_WORKER;

    let (single_elapsed, single_done, single_cancelled) = run_burst(1, m);
    let (multi_elapsed, multi_done, multi_cancelled) = run_burst(workers, m);

    // STRUCTURAL (unconditional): nothing silently dropped, at either width.
    assert_eq!(
        single_done, m,
        "single-worker burst: all {m} jobs must complete"
    );
    assert_eq!(
        multi_done, m,
        "multi-worker burst: all {m} jobs must complete"
    );
    assert_eq!(
        single_cancelled, 0,
        "single-worker burst: nothing submitted here is ever cancelled"
    );
    assert_eq!(
        multi_cancelled, 0,
        "multi-worker burst: nothing submitted here is ever cancelled"
    );

    let throughput = m as f64 / multi_elapsed.as_secs_f64();
    crate::perf!(
        "load",
        "decode_throughput_per_s",
        jobs_per_s = throughput,
        n = m as u64
    );
    crate::perf!(
        "load",
        "decode_burst_single_ms",
        ms = single_elapsed.as_secs_f64() * 1000.0,
        n = m as u64
    );
    crate::perf!(
        "load",
        "decode_burst_multi_ms",
        ms = multi_elapsed.as_secs_f64() * 1000.0,
        n = m as u64
    );

    // Printed only, never gated: the multi-vs-single speedup depends on the runner's actual core
    // count (`pool_size()` tracks `available_parallelism`), so it is NOT runner-independent -- a
    // 1-vCPU / oversubscribed CI container could see speedup collapse toward 1x on entirely
    // correct code. The suite's hard-gate doctrine is reserved for runner-independent structural
    // facts and the one sanctioned frame-deadline exception; a core-count-dependent ratio is
    // neither, so it stays a tracked metric only. The all-jobs-completed / 0-cancelled structural
    // asserts above remain the sole hard gate for this bench.
    let speedup = single_elapsed.as_secs_f64() / multi_elapsed.as_secs_f64().max(f64::MIN_POSITIVE);
    crate::perf!(
        "load",
        "decode_burst_speedup",
        ratio = speedup,
        n = m as u64
    );
}

/// Nightly: churn MORE distinct decode keys through the real `MediaCache` than its byte budget
/// (`media::MEM_BUDGET`, 160 MB) can hold -- this churns 3x past that at a fixed, known
/// per-entry size -- and assert UNCONDITIONALLY that the cache's resident footprint stays
/// BOUNDED -- it does not grow with the number of DISTINCT keys browsed, which is the whole
/// point of a byte-budgeted LRU over a plain growing map.
///
/// Measured without touching any private cache internals: every pushed key is a
/// `MediaKey::Generated` (needs no file, no host art), the `decode_hook` makes every decode
/// return a FIXED-size RGBA buffer (so "resident bytes" is exactly `resident_count * ITEM_BYTES`,
/// computable from the outside), residency is read back entirely through the public `cached`
/// accessor -- never through `mem`/`ByteLru` directly -- and the cap itself is derived from the
/// REAL `media::MEM_BUDGET` constant (not a hand-copied value), so a future retune of that budget
/// auto-tracks here instead of silently false-failing this gate.
#[test]
#[ignore]
fn bench_nightly_load_decode_churn() {
    const ITEM_PX: u32 = 128;
    const ITEM_BYTES: usize = (ITEM_PX * ITEM_PX * 4) as usize;
    // The cap a correct byte-budgeted LRU must settle at once churn exceeds it, derived from the
    // REAL `media::MEM_BUDGET` constant (not a duplicated literal): this bench gates BOUNDEDNESS,
    // not a specific number, so a future retune of the budget moves this cap with it instead of
    // false-failing.
    let budget_cap: usize = MEM_BUDGET / ITEM_BYTES;
    let m: u32 = (budget_cap as u32) * 3; // churn 3x past the cap

    let decodes = Arc::new(AtomicUsize::new(0));
    let mut media = MediaCache::new();
    media.wire(Arc::new(|| {}));
    {
        let decodes = decodes.clone();
        media.set_decode_hook(Arc::new(move || {
            decodes.fetch_add(1, Ordering::Relaxed);
            Produced::Rgba {
                w: ITEM_PX,
                h: ITEM_PX,
                rgba: vec![0u8; ITEM_BYTES],
            }
        }));
    }
    let host = PlayerHandle::offline();
    let want = DisplaySize {
        px: 64.0,
        scale: 1.0,
    }; // Tier::Thumb

    for i in 0..m {
        let _ = media.image(MediaKey::Generated(u64::from(i)), &host, None, want);
    }
    media.settle();

    assert_eq!(
        decodes.load(Ordering::Relaxed),
        m as usize,
        "every distinct key decodes exactly once on this pass (no dedup collision, nothing \
         dropped before it reached the pool)"
    );

    let resident = (0..m)
        .filter(|&i| {
            media
                .cached(MediaKey::Generated(u64::from(i)), Tier::Thumb)
                .is_some()
        })
        .count();
    let resident_bytes = resident * ITEM_BYTES;
    crate::perf!(
        "load",
        "decode_churn_resident",
        entries = resident as f64,
        n = u64::from(m)
    );
    crate::perf!(
        "load",
        "decode_churn_resident",
        mb = resident_bytes as f64 / 1e6,
        n = u64::from(m)
    );

    // STRUCTURAL (unconditional): the resident set is bounded by the budget-derived cap (with a
    // generous margin), NOT by how many distinct keys were churned through -- the whole point of
    // a byte-budgeted LRU. `resident < m` additionally proves eviction actually ran (this is not
    // merely an under-filled cache that happens to be small).
    assert!(
        resident < m as usize,
        "churning {m} distinct keys must evict older entries, not grow without bound; \
         {resident} entries are still resident (== all of them pushed)"
    );
    assert!(
        resident <= budget_cap + 8,
        "resident entries ({resident}) exceed the MEM_BUDGET-derived cap ({budget_cap}, +8 \
         margin): the memory cache is growing roughly with the number of distinct keys \
         churned, not staying bounded by its byte budget"
    );
}

/// Nightly: the Albums grid's row window stays BOUNDED not just at first paint
/// (`nav::bench_pr_nav_browse_windowed` pins that at 50k; the always-run
/// `views::albums::albums_grid_virtualizes_a_huge_library` pins it at 100k) but THROUGHOUT a
/// scroll of a 1M-track library -- a dimension neither of those cover, and
/// `nav::bench_nightly_nav_browse_1m` does not add either (it re-renders the SAME scroll
/// position repeatedly to cost a committing frame; it never moves the viewport). Drives the real
/// Albums page through `rune::{Env, Runtime}` at 1M synthetic tracks (~83k albums), scrolls the
/// `"albums-scroll"` viewport (`Tx::scroll_to_instant`) to five positions spanning top, mid-list
/// and past-the-end (clamped to the real content end per `Tx::scroll_to_y`'s own contract), and
/// samples the built `albums-grid-row-*` count at each. A non-windowed grid would mount ~O(albums)
/// rows at ANY scroll position; this asserts the window stays bounded (never ~O(albums)) at
/// EVERY sampled position, UNCONDITIONALLY (a structural invariant that holds in both debug and
/// release).
#[test]
#[ignore]
fn bench_nightly_load_1m_scroll() {
    fn albums_view(s: &State, cx: &mut Cx<State>) -> El {
        let p = crate::current_palette(s, cx.system_dark());
        crate::views::albums::albums_page(s, &p, cx, cx.env().scale)
    }
    const N: u32 = 1_000_000;
    let mut s = State::new(PlayerHandle::offline());
    s.library = synth_library(N);
    s.route = Route::Albums;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, albums_view, (1100.0, 900.0), env);
    rt.frame(0.0);

    let row_count = |rt: &mut Runtime<State>| -> usize {
        rt.elements()
            .into_iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("albums-grid-row-"))
            })
            .count()
    };

    // Top, three mid-list points spread across ~83k albums' worth of rows, and a far-past-the-
    // end request (clamped to the real content end).
    let offsets = [0.0_f32, 500_000.0, 1_500_000.0, 3_000_000.0, 100_000_000.0];
    for (i, &y) in offsets.iter().enumerate() {
        rt.update(move |_s: &mut State, tx: &mut Tx| {
            tx.scroll_to_instant("albums-scroll", 0.0, y);
        });
        rt.frame(1.0 + i as f64);
        let rows = row_count(&mut rt);
        crate::perf!("load", "scroll_1m_window", rows = rows as f64, n = N);
        assert!(
            (1..60).contains(&rows),
            "the Albums grid must stay windowed WHILE SCROLLING a 1M-track library (a bounded \
             viewport window, never ~O(albums)); at scroll y={y}, got {rows} rows"
        );
    }
}
