//! Sidebar queue-rail scale benches, migrated out of `main.rs`'s `#[cfg(test)]
//! mod tests` so every scale/profiling bench lives under the shared `perf`
//! harness. Three tiers run here:
//!
//! * PR-tier gates (`bench_pr_*`): `bench_pr_queue_op_latency` pins the
//!   queue-op / steady-tick repaint budget (release-only timing, per the
//!   suite's sanctioned 16 ms frame-deadline exception) plus two STRUCTURAL,
//!   unconditional row-build-count invariants (a representative op touches
//!   only O(window) rows, never O(context)) -- purely SYNTHETIC, per the PR
//!   tier's rule that `bench_pr_*` never touches a real on-disk library;
//!   `bench_pr_queue_steady_tick_memo` isolates the memo-holds claim on its
//!   own (a steady tick over an unchanged, populated queue rebuilds ZERO
//!   rows), asserted unconditionally since a rebuild-count equality is a
//!   runner-independent STRUCTURAL invariant, not a timing figure.
//! * Real-library layer (`bench_real_*`): `bench_real_queue_op_latency` runs
//!   the same op-latency / steady-tick checks as `bench_pr_queue_op_latency`
//!   against a real on-disk library (`SOUL_MEDIA_BENCH_LIB`, default
//!   `E:/audio-library`), self-skipping (printing a SKIP line) when it is
//!   absent. Split out of the PR-tier bench (task 7 review fix) so the two
//!   tiers' library sources stay cleanly separated.
//! * Nightly-tier reports (`bench_nightly_*`): `bench_nightly_queue_load`
//!   proves both invariants hold at HEAVY scale (10,000 context rows / 10,000
//!   manual rows), where a memo or virtualization regression would actually
//!   show up.
//!
//! Every wall-clock or row-build figure is reported through the [`crate::perf!`]
//! macro in the `PERF <area>/<name> <metric>=<value> [n=<n>]` line format,
//! never via an ad-hoc `println!`/`eprintln!`. All benches are `#[test]
//! #[ignore]`: run them on demand with `--ignored` (the release gate
//! additionally wants `--release`).

use std::sync::Arc;
use std::time::Instant;

use rune::{Env, Runtime, Tx};
use soul_player_host::PlayerHandle;

use super::generators::synth_tracks;
use crate::views::queue::{reset_row_builds, row_builds};
use crate::{Route, State};

/// QUEUE-INSTANT benchmark (responsiveness-audit F-Q1 / §1b): a queue op -> the frame that
/// repaints after it, and a steady playback tick over a populated queue, must each land within
/// one 60 Hz frame (16 ms). BEFORE virtualizing + memoizing the rail (`views/queue.rs`), a
/// populated queue rebuilt + laid out + text-shaped ~150 context rows on EVERY frame, so a
/// queue op cost 13-34 ms (add-album up to 34) and every ~8 Hz playback tick paid the same;
/// now the rail windows its rows (only the viewport's worth build) and a steady tick reuses
/// every built row via its `memo`.
///
/// Shared by both this (synthetic) bench and [`bench_real_queue_op_latency`] below (split out
/// in a task 7 review fix so the PR-tier bench stays purely synthetic): [`queue_op_gate`],
/// [`queue_measure_op`], [`queue_op_latency_run`].
const QUEUE_OP_BUDGET_MS: f64 = 16.0;

fn queue_op_gate(label: &str, name: &str, ms: f64) {
    if cfg!(debug_assertions) {
        if ms >= QUEUE_OP_BUDGET_MS {
            eprintln!(
                "    (debug build: {name} {ms:.2} ms over the {QUEUE_OP_BUDGET_MS:.0} ms RELEASE budget, expected; run --release to gate)"
            );
        }
    } else {
        assert!(
            ms < QUEUE_OP_BUDGET_MS,
            "[queue {label}] {name} {ms:.2} ms exceeds the {QUEUE_OP_BUDGET_MS:.0} ms frame budget: \
             a queue op / steady tick must repaint within a frame (is the rail still \
             virtualized + memoized?)"
        );
    }
}

fn queue_measure_op(
    rt: &mut Runtime<State>,
    label: &str,
    name: &str,
    t: f64,
    mutate: impl FnOnce(&mut State),
) {
    rt.update(move |s: &mut State, _tx: &mut Tx| mutate(s));
    let start = Instant::now();
    rt.frame(t);
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    let label_slug = label.replace([' ', '='], "_");
    let name_perf = format!("op_latency_{label_slug}_{}", name.replace('-', "_"));
    crate::perf!("queue", &name_perf, ms = ms);
    queue_op_gate(label, name, ms);
}

/// Runs the full op-latency / steady-tick check sequence against `s`'s library, whatever its
/// source (synthetic, in [`bench_pr_queue_op_latency`]; real, in
/// [`bench_real_queue_op_latency`]).
fn queue_op_latency_run(label: &str, mut s: State) {
    s.media.wire(Arc::new(|| {}));
    s.sidebar_collapsed = false;
    s.route = Route::Home; // isolate the rail (audit §1b)
    let ids: Vec<u32> = s.library.iter().map(|t| t.id).collect();
    assert!(ids.len() >= 20, "need a realistic library");
    s.now_playing_id = ids.first().copied();
    // A populated queue: 8 manual rows + a 1000-long context (the view caps the band at
    // CONTEXT_CAP built rows; the model windows it).
    s.up_next = ids.iter().skip(1).take(8).copied().collect();
    s.context_ids = ids.iter().copied().cycle().take(1000).collect();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, crate::view, (1280.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(0.016);
    // Warm covers so a steady tick has no decode landing (the memo holds).
    rt.update(|s: &mut State, _tx: &mut Tx| s.media.settle());
    rt.frame(0.02);
    rt.frame(0.03);

    let label_slug = label.replace([' ', '='], "_");

    // Steady playback tick over the UNCHANGED queue: re-run the view (as a ~8 Hz tick
    // does) and time the repaint; it must rebuild NO rows (the memo holds).
    reset_row_builds();
    rt.invalidate();
    let start = Instant::now();
    rt.frame(0.1);
    let steady_ms = start.elapsed().as_secs_f64() * 1000.0;
    let steady_builds = row_builds();
    let steady_name = format!("op_latency_{label_slug}_steady_tick");
    crate::perf!("queue", &steady_name, ms = steady_ms);
    crate::perf!("queue", &steady_name, rebuilds = steady_builds as f64);
    queue_op_gate(label, "steady-tick", steady_ms);
    // STRUCTURAL (unconditional): a rebuild-count equality is a runner-independent
    // structural fact, not a timing figure (confirmed: `rebuilds=0` holds in a DEBUG build
    // too, at all three layers here, not just release), so per the suite's assert-guard
    // doctrine it is asserted in both debug and release, unlike `queue_op_gate`'s 16 ms budget
    // above.
    assert_eq!(
        steady_builds, 0,
        "[queue {label}] a steady tick rebuilt {steady_builds} rows: the rail's memo \
         must hold over an unchanged queue"
    );

    // Each op mutates the queue; time the frame that repaints after it.
    let album: Vec<u32> = ids.iter().copied().take(12).collect();
    reset_row_builds();
    queue_measure_op(&mut rt, label, "add-album", 1.0, move |s: &mut State| {
        s.up_next.extend(album);
    });
    // STRUCTURAL (unconditional): `add-album` is the heaviest mutation here (it appends 12
    // rows to the manual band); the rows it rebuilds must stay O(window) -- the handful the
    // virtualized rail actually mounts -- never anything close to O(context) (the 1000-row
    // context band backing this populated queue, 150 of which are built behind CONTEXT_CAP).
    // A rebuild COUNT is a runner-independent structural fact, not a timing figure, so (per
    // the suite's assert-guard doctrine) this holds in both debug and release.
    let add_album_builds = row_builds();
    crate::perf!(
        "queue",
        &format!("op_latency_{label_slug}_add_album"),
        rebuild_rows = add_album_builds as f64
    );
    assert!(
        add_album_builds <= 40,
        "[queue {label}] add-album rebuilt {add_album_builds} rows: expected O(window) \
         (<=40), not O(context) (1000) -- did the virtualized rail's memo degrade to \
         rescanning the whole context band?"
    );
    queue_measure_op(&mut rt, label, "add-track", 2.0, |s: &mut State| {
        let v = s.up_next.first().copied().unwrap_or(0);
        s.up_next.push(v);
    });
    queue_measure_op(&mut rt, label, "play-next", 3.0, |s: &mut State| {
        let v = s.up_next.first().copied().unwrap_or(0);
        s.up_next.insert(0, v);
    });
    queue_measure_op(&mut rt, label, "reorder", 4.0, |s: &mut State| {
        if s.up_next.len() >= 2 {
            s.up_next.swap(0, 1);
        }
    });
    queue_measure_op(&mut rt, label, "remove", 5.0, |s: &mut State| {
        if !s.up_next.is_empty() {
            s.up_next.remove(0);
        }
    });
    queue_measure_op(&mut rt, label, "clear", 6.0, |s: &mut State| {
        s.up_next.clear();
    });
}

/// SYNTHETIC ONLY (Genshin scale and larger, offline host): the PR tier's rule is that
/// `bench_pr_*` never touches a real on-disk library. The real-library layer is
/// [`bench_real_queue_op_latency`] below (split out of this bench in a task 7 review fix).
/// Routed on Home to isolate the sidebar rail. Covers are warmed (`media.settle`) so a steady
/// tick has no pending decode and the memo holds. `#[ignore]`, release-gated (a debug build is
/// ~50-100x slower, so it only REPORTS there); run with:
///   `cargo test -p soul-player-rune --release --bin soul-audio-player bench_pr_queue_op_latency -- --ignored --nocapture`.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_pr_queue_op_latency() {
    for &n in &[2_047u32, 50_000] {
        let mut s = State::new(PlayerHandle::offline());
        s.library = synth_tracks(n);
        queue_op_latency_run(&format!("synthetic n={n}"), s);
    }
}

/// Real-library layer for the op-latency / steady-tick checks above: the same
/// [`queue_op_latency_run`] sequence as `bench_pr_queue_op_latency`, but against a real
/// on-disk library (real embedded covers on the rail), split out (task 7 review fix) so the
/// PR-tier bench stays purely synthetic. Self-skips (printing a SKIP line) when
/// `SOUL_MEDIA_BENCH_LIB` (default `E:/audio-library`) is absent. Run with
/// `cargo xtask perf --tier pr --local`, or directly:
/// `cargo test -p soul-player-rune --release --bin soul-audio-player bench_real_queue_op_latency -- --ignored --nocapture`.
#[test]
#[ignore = "release benchmark; run with --release -- --ignored --nocapture"]
fn bench_real_queue_op_latency() {
    let root = std::env::var_os("SOUL_MEDIA_BENCH_LIB").map_or_else(
        || std::path::PathBuf::from("E:/audio-library"),
        std::path::PathBuf::from,
    );
    if root.is_dir() {
        let host = PlayerHandle::offline();
        if let Ok(views) = host.open_folder(&root)
            && !views.is_empty()
        {
            eprintln!(
                "[queue real] library {} -- {} tracks (real embedded covers, read-only)",
                root.display(),
                views.len()
            );
            let mut s = State::new(host);
            s.library = views;
            queue_op_latency_run("real", s);
        }
    } else {
        eprintln!("[queue real] SKIP: {} absent", root.display());
    }
}

/// Builds a populated, covers-warmed queue `Runtime` routed to Home (isolating the sidebar
/// rail), the shared setup every bench below builds on: `up_next_n` manual rows, `context_n`
/// context rows, drawn from a library of `up_next_n + context_n + 1` synthetic tracks (so both
/// bands have distinct ids to draw from).
fn populated_queue_runtime(up_next_n: usize, context_n: usize) -> Runtime<State> {
    let lib_n = (up_next_n + context_n + 1) as u32;
    let mut s = State::new(PlayerHandle::offline());
    s.library = synth_tracks(lib_n);
    s.media.wire(Arc::new(|| {}));
    s.sidebar_collapsed = false;
    s.route = Route::Home;
    let ids: Vec<u32> = s.library.iter().map(|t| t.id).collect();
    s.now_playing_id = ids.first().copied();
    s.up_next = ids.iter().skip(1).take(up_next_n).copied().collect();
    s.context_ids = ids.iter().copied().cycle().take(context_n).collect();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, crate::view, (1280.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(0.016);
    // Warm covers so a steady tick has no decode landing (the memo holds).
    rt.update(|s: &mut State, _tx: &mut Tx| s.media.settle());
    rt.frame(0.02);
    rt.frame(0.03);
    rt
}

/// PR gate (memo-holds): isolates the queue rail's memo-holds claim on its own, separate from
/// the op-latency timing budget above. A populated queue (8 manual rows, 200 context rows --
/// over `CONTEXT_CAP` (150), so the "+N more" summary and the windowing are both exercised) at
/// a STEADY playback tick (no queue mutation, just the ~8 Hz view re-run a `Tick` event drives)
/// must rebuild ZERO rows. A rebuild-count equality is a runner-independent STRUCTURAL
/// invariant, not a timing figure, so (per the suite's assert-guard doctrine) it is asserted
/// UNCONDITIONALLY, in both debug and release (unlike the 16 ms budget in
/// `bench_pr_queue_op_latency`, which only means something release-side). Run with:
///   `cargo test -p soul-player-rune --bin soul-audio-player bench_pr_queue_steady_tick_memo -- --ignored --nocapture`.
#[test]
#[ignore = "exercises the full Runtime harness; run explicitly"]
fn bench_pr_queue_steady_tick_memo() {
    let mut rt = populated_queue_runtime(8, 200);

    reset_row_builds();
    rt.invalidate();
    let start = Instant::now();
    rt.frame(0.1);
    let steady_ms = start.elapsed().as_secs_f64() * 1000.0;
    let rebuilds = row_builds();
    crate::perf!("queue", "steady_tick", ms = steady_ms);
    crate::perf!("queue", "steady_tick", rebuilds = rebuilds as f64);
    // UNCONDITIONAL: the memo must hold perfectly on an unchanged queue. If this ever
    // genuinely rebuilds rows, that is a real memo regression -- do NOT weaken this assert to
    // paper over it.
    assert_eq!(
        rebuilds, 0,
        "[queue steady-tick-memo] a steady tick over an unchanged, populated queue rebuilt \
         {rebuilds} rows: the rail's memo must hold perfectly (this is a memo regression, not \
         a timing flake)"
    );
}

/// Nightly load report + memo-at-scale gate: the same two invariants as the PR-tier gates
/// above (`bench_pr_queue_op_latency`'s op-touches-O(window) check and
/// `bench_pr_queue_steady_tick_memo`'s rebuilds-zero claim), but at HEAVY scale -- 10,000
/// context rows (a `CONTEXT_CAP`-busting ~67x over the 150-row window the rail actually caps
/// at) and 10,000 manual rows (an all-library-shuffle-sized "Up next"). This is the scale where
/// a memo or virtualization regression would actually show up:
///
/// 1. A STEADY tick over the unchanged 10k/10k queue rebuilds ZERO rows (the memo-holds claim,
///    now proven at scale, not just at a modest queue). Asserted UNCONDITIONALLY.
/// 2. A single queue op (`up_next.insert(0, v)`, inserting the new SOONEST-to-play manual row)
///    rebuilds a MEASURED, BOUNDED row count -- the window the virtualized rail actually
///    mounts, never anything close to O(10,000). `insert(0, ..)` (not `push`, which appends at
///    the FURTHEST-future end of the manual band -- outside the bottom-anchored
///    (`stick_bottom`) default viewport, see `views/queue.rs:130-144` + `:604`) shifts every
///    EXISTING manual row's backend index by one, so every row the viewport actually has
///    mounted (keyed `queue-manual-{i}`) gets a new key and must rebuild: this genuinely
///    exercises the window instead of landing outside it. The bound below is the OBSERVED count
///    at this scale (see the module's perf-run report for the measured number), not a guessed
///    constant; it is asserted UNCONDITIONALLY too (it is a row count, not a timing figure).
///    Per-op WALL-CLOCK is only PRINTED via `perf!`, never asserted here (only the migrated
///    `bench_pr_queue_op_latency` keeps the sanctioned 16 ms budget assert).
///
/// `#[ignore]` (slow: builds a 10k/10k queue); run with:
///   `cargo test -p soul-player-rune --release --bin soul-audio-player bench_nightly_queue_load -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_nightly_queue_load() {
    const N: usize = 10_000;
    let mut rt = populated_queue_runtime(N, N);

    // 1. Steady tick at scale: the memo must still hold with 0 rebuilds.
    reset_row_builds();
    rt.invalidate();
    let t = Instant::now();
    rt.frame(1.0);
    let steady_ms = t.elapsed().as_secs_f64() * 1000.0;
    let steady_rebuilds = row_builds();
    crate::perf!("queue", "load_steady_ms", ms = steady_ms, n = N as u64);
    crate::perf!(
        "queue",
        "load_steady_rebuilds",
        rebuilds = steady_rebuilds as f64,
        n = N as u64
    );
    assert_eq!(
        steady_rebuilds, 0,
        "[queue load] a steady tick over a {N}/{N} queue rebuilt {steady_rebuilds} rows: the \
         memo must hold at scale too, not just for a modest queue"
    );

    // 2. One op's rebuild count stays O(window), not O(N). `up_next.insert(0, v)` inserts the
    // new SOONEST-to-play manual row (NOT `up_next.push`, which appends at the furthest-future
    // end -- the TOP of the manual band, outside the bottom-anchored default viewport, so it
    // would never touch anything built and the gate could never fail). Inserting at the FRONT
    // shifts every OTHER manual row's backend index by one, so every row the viewport currently
    // has mounted (keyed `queue-manual-{i}`) gets a new key -- a cache miss -- and rebuilds.
    reset_row_builds();
    rt.update(|s: &mut State, _tx: &mut Tx| {
        let v = s.up_next.first().copied().unwrap_or(0);
        s.up_next.insert(0, v);
    });
    let t = Instant::now();
    rt.frame(2.0);
    let op_ms = t.elapsed().as_secs_f64() * 1000.0;
    let op_rebuilds = row_builds();
    crate::perf!("queue", "load_op_ms", ms = op_ms, n = N as u64);
    crate::perf!(
        "queue",
        "load_op_rebuilds",
        rebuilds = op_rebuilds as f64,
        n = N as u64
    );
    // MEASURED bound, not a guessed constant: at N=10_000/10_000, inserting at the front of the
    // manual band observed 31 rebuilt rows on this harness (the mounted window's worth of
    // visible manual rows, every one of which got a new `queue-manual-{i}` key -- a genuine,
    // NON-ZERO exercise of the window, unlike the vacuous `push` this replaced). 60 is used as
    // the asserted bound (roughly double the observed 31, mirroring how `add_album_builds`
    // uses a margin over its own observed 23 -> 40 in `bench_pr_queue_op_latency`), so a little
    // viewport/overscan variance does not flake this, while still firmly separating "touches
    // the window" (tens of rows) from anything resembling O(N=10_000) (a regression that lost
    // virtualization would rebuild thousands).
    assert!(
        op_rebuilds > 0 && op_rebuilds <= 60,
        "[queue load] a single queue op at N={N} rebuilt {op_rebuilds} rows: expected a \
         NON-ZERO, O(window) count (observed 31 on this harness; bound <=60), not O(N) -- \
         either the op landed outside the mounted window again (0 proves nothing) or the \
         virtualized rail's memo degraded to scanning the whole queue"
    );
}
