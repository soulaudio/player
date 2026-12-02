# Performance suite

soul-player-ng's performance suite lives under `app/src/perf/` (`nav.rs`, `queue.rs`,
`scans.rs`, `decode.rs`, `load.rs`). Every bench is a normal `#[cfg(test)] #[ignore]`
test in the `soul-player-rune` binary, so it never runs as part of a plain `cargo test`
and only runs on demand, in release mode, via `cargo xtask perf`.

## Running it

From the repo root (not from `app/`: `cargo xtask` is the root workspace's alias, and
`app` is its own independent workspace):

```sh
cargo xtask perf --tier pr        # the fast gate: every bench_pr_* test
cargo xtask perf --tier nightly   # the slow scale reports: every bench_nightly_* test
cargo xtask perf --tier all       # both of the above
```

Add `--local` to also run the real-library layer (`bench_real_*`), which reads an
actual on-disk music library instead of a synthetic one. `--local` requires
`SOUL_MEDIA_BENCH_LIB` to already be set to a library root, for example:

```sh
SOUL_MEDIA_BENCH_LIB=/path/to/your/library cargo xtask perf --tier all --local
```

Without `--local`, `SOUL_MEDIA_BENCH_LIB` is stripped from the child process even if it
is set in your shell, so an ambient value can never leak into a tier run by accident.
`bench_real_*` benches are not part of any `--tier` mapping on their own; they only run
when `--local` adds them on top of whichever tier you asked for.

Each tier is one or more `cargo test --release <filter> -- --ignored --nocapture
--test-threads=1` invocations under the hood, so a local run and the CI run are the
exact same command. `--test-threads=1` is deliberate: these are wall-clock
measurements, and a parallel run would have benches contend for CPU and skew every
timing.

## The PERF line format

Every bench reports its numbers through the `perf!` macro (`app/src/perf/mod.rs`),
which always prints in one format:

```
PERF <area>/<name> <metric>=<value> [n=<n>]
```

For example:

```
PERF decode/jxl ratio=5.8
PERF nav/browse built=42 n=50000
```

`area/name` identifies the bench, `metric` is whatever it measured (`ratio`, `ms`,
`ms_per_iter`, `allocs`, `built`, and so on), `value` is a plain number, and the
optional `n=` records the input size the measurement was taken at. This is the one
format CI tooling (and `xtask/src/perf.rs`'s own parser) ever has to understand,
regardless of which bench emitted the line. `perf::parse_perf_line` round-trips it in
`app/src/perf/mod.rs`'s own tests if you need a reference implementation.

## Gating philosophy

A bench may hard-`assert!` only a runner-independent invariant or ratio: an allocation
count that must stay O(window) and not O(library size), a dedup ratio, a decoded image
being byte-identical across a single-threaded and a parallel code path, a cache hit
returning the same `Rc`, and so on.

A bench must NEVER assert an absolute wall-clock millisecond figure as a pass/fail
gate. CI runners vary too widely in speed for a millisecond threshold to be both tight
enough to catch a real regression and loose enough not to flake on a slow runner.

The one sanctioned exception is the 16 ms single-frame paint deadline, asserted by
`nav::bench_pr_nav_first_paint` and `queue::bench_pr_queue_op_latency`. That is not a
speed-tuning target; it is a pre-existing product UX SLA (one frame at 60 Hz), a
correctness bound the product must meet on any plausible runner, not a between-runs
speed comparison. It is release-only so a slow debug build cannot flake it.

Every other wall-clock number is printed via `perf!`, never gated. CI's step summary
shows the numbers; a human (or a future drift-detection tool reading the nightly
artifact) decides whether a trend is worth acting on.

## Adding a bench

1. Pick the area file it belongs to (`nav.rs`, `queue.rs`, `scans.rs`, `decode.rs`,
   `load.rs`), or add a new one under `app/src/perf/` and register it in
   `app/src/perf/mod.rs` if the area is new.
2. Name the function by tier: `bench_pr_<area>_<name>` for a fast PR-tier gate,
   `bench_nightly_<area>_<name>` for a slower nightly-only scale report, or
   `bench_real_<area>_<name>` for a benchmark that needs a real on-disk library
   (self-skip when `SOUL_MEDIA_BENCH_LIB` is unset).
3. Mark it `#[test]` and `#[ignore]` like the existing benches.
4. Assert a runner-independent invariant (see "Gating philosophy" above), and emit at
   least one `perf!(...)` line with the wall-clock or scale number you measured.
5. That's it. No workflow edit is needed: `cargo xtask perf --tier pr` (or `nightly`,
   or `all`) picks up any test whose name matches its `bench_pr_` / `bench_nightly_`
   prefix by substring filter (`xtask/src/perf.rs`'s `tier_filters`), so a new
   correctly-named bench is wired into CI automatically the moment it lands.

## Where CI runs it

- `.github/workflows/ci.yml`, the `rune (native UI head)` job: one consolidated
  "Performance suite (PR tier, release)" step runs `cargo xtask perf --tier pr` under
  Xvfb on every PR and push to main. This is the hard gate: a failed invariant assert
  fails the job. A follow-up "Performance suite summary" step (runs even if the gate
  failed) scrapes the `PERF ` lines into a markdown table in the job's step summary, so
  the numbers are visible without digging through the raw log.
- `.github/workflows/perf.yml`: a separate nightly-only workflow (cron + manual
  `workflow_dispatch`) that runs `cargo xtask perf --tier all`, which is still a hard
  gate on the same invariants, plus the slower `bench_nightly_*` scale reports the PR
  tier skips. Its summary step writes the same kind of markdown table to the step
  summary and additionally writes the `PERF` numbers to a fresh `perf-baseline.json`
  (a flat `{"<area>/<name> <metric>": value}` map), which it uploads as a build
  artifact alongside the raw log. The nightly workflow does not commit this file back
  to the repository; the committed `perf-baseline.json` at the repo root is a seed
  (`{}`), and the artifact from the most recent nightly run is the actual current
  reference if you want to compare against it.

## Fixture approach

Almost every fixture a bench needs is generated at runtime, not committed to the repo:
synthetic libraries come from `app/src/perf/gen.rs`'s generators, and raster images
(JPEG, PNG, WebP) come from `app/src/perf/decode.rs`'s `fixture_jpeg` / `fixture_png` /
`fixture_webp`, which build a small in-memory image with the `image` crate and encode
it on the fly. This keeps the repo free of binary blobs and makes every fixture
trivially inspectable from the code that builds it.

The one exception is `app/src/perf/testdata/tiny.jxl`, a tiny (2x2) checked-in JPEG XL
fixture. It is committed because there is no JXL encoder dependency in this codebase to
generate one at runtime; it exists purely so the decode benches have a real JXL byte
stream to exercise, and its decoded pixels are pinned against a known-expected value in
`media::decode`'s own tests so a corrupting change to the JXL path is still caught.

## Coverage and follow-ups

A few matrix refinements are intentionally not covered yet. These are follow-ups, not
defects:

1. Large-dimension decode-to-tier coverage (`bench_pr_decode_downsample`) is proven at
   2048px. A 4K/8K source decode is a future nightly add.
2. Concurrent decode (`bench_pr_load_concurrent_decode`) gates on all-jobs-complete at
   `pool_size()` width. The core-count-dependent speedup sweep was intentionally
   dropped from the hard gate, since it is not runner-independent.
3. Decode allocation (`bench_pr_decode_alloc`) is measured per single cold decode, not
   under a full 50/1000-item grid fill.
4. Nightly library nav (`bench_nightly_nav_browse_1m`) is benched at 1M tracks, which
   subsumes a 500k run.
