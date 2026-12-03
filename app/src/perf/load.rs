//! Load composites: a bigger-library scale report, task 6 of the perf suite. One STRUCTURAL,
//! runner-independent invariant is proven here, asserted UNCONDITIONALLY (in debug and release)
//! per the suite's assert-guard convention:
//!
//! * decode churn / warm-vs-cold / concurrent-decode (REMOVED): the former
//!   `bench_pr_load_warm_vs_cold`, `bench_pr_load_concurrent_decode` and
//!   `bench_nightly_load_decode_churn` benches measured the app-side in-process JXL decode +
//!   byte-budgeted `MediaCache` LRU + priority decode pool. The media migration moved all of
//!   that into core's sealed `soul-audio-media::MediaStore`, so there is nothing at the app
//!   level left to measure and those benches were removed; media-perf regression gating now
//!   belongs in `soul-audio-core` (which owns the store).
//! * 1M scroll (`bench_nightly_load_1m_scroll`): the Albums grid's row window stays BOUNDED not
//!   just at first paint (already covered at 50k/100k by `nav::bench_pr_nav_browse_windowed` and
//!   the always-run `albums_grid_virtualizes_a_huge_library`) but THROUGHOUT a scroll of a
//!   1M-track library -- a dimension `nav::bench_nightly_nav_browse_1m` does not add (it
//!   re-renders the SAME scroll position repeatedly to cost a committing frame; it never moves
//!   the viewport).
//!
//! Every wall-clock or count figure is reported through the [`crate::perf!`] macro in the
//! `PERF <area>/<name> <metric>=<value> [n=<n>]` line format (`area` = `"load"`), never via an
//! ad-hoc `println!`. The bench is `#[test] #[ignore]`: run it on demand with `--ignored`. This
//! whole module is reachable only through `#[cfg(test)] mod perf;` in `main.rs`, so no separate
//! `#![cfg(test)]` is needed here (matching `nav`/`queue`/`scans`).

use rune::{Cx, El, Env, Runtime, Tx};
use soul_player_host::PlayerHandle;

use super::generators::synth_library;
use crate::{Route, State};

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
