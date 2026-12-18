# Performance suite

player's performance suite lives under `app/src/perf/` (`nav.rs`, `queue.rs`,
`scans.rs`, `load.rs`). Every bench is a normal `#[cfg(test)] #[ignore]`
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
PERF scans/dedup unique=35 n=70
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
count that must stay O(window) and not O(library size), a dedup collapsing byte-identical
scans to one survivor, a virtualized grid building only its on-screen window of cells (not
one per library item), a cache hit returning the same `Rc`, and so on.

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

1. Pick the area file it belongs to (`nav.rs`, `queue.rs`, `scans.rs`, `load.rs`), or
   add a new one under `app/src/perf/` and register it in `app/src/perf/mod.rs` if the
   area is new.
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

- `.github/workflows/ci-main.yml`, the `rune (native UI head)` job: one consolidated
  "Performance suite (PR tier, release)" step runs `cargo xtask perf --tier pr` under
  Xvfb on every PR and push to main. This is the hard gate: a failed invariant assert
  fails the job. A follow-up "Performance suite summary" step (runs even if the gate
  failed) scrapes the `PERF ` lines into a markdown table in the job's step summary, so
  the numbers are visible without digging through the raw log.
- `.github/workflows/ci-perf.yml`: a separate nightly-only workflow (cron + manual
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
synthetic libraries come from `app/src/perf/gen.rs`'s generators, and raster scan images
are built in memory with the `image` crate on the fly (`scans.rs`'s `synth_scan_runtime`
encodes distinct-width PNGs per scan). This keeps the repo free of binary blobs and makes
every fixture trivially inspectable from the code that builds it.

The one exception is `app/src/perf/testdata/tiny.jxl`, a tiny (2x2) checked-in JPEG XL
fixture. It is committed because there is no JXL encoder dependency in this codebase to
generate one at runtime; it gives the app's scan-model tests (`app/src/tests.rs`) a real
JXL side image to stage so the scan pipeline is exercised against an actual JXL stream.

## Coverage and follow-ups

A few matrix refinements are intentionally not covered yet. These are follow-ups, not
defects:

1. The app-side media-perf benches were REMOVED: the `decode` area in full
   (`app/src/perf/decode.rs`), the warm-vs-cold / concurrent-decode / decode-churn
   `load` benches, and the `scans` real-library decode baseline (`bench_real_scans_grid`
   and its `timed_decode_fill` helper). The media migration moved image decode, the
   byte-budgeted cache and the decode pool into core's sealed
   `soul-audio-media::MediaStore`, so there is nothing at the app level left to measure.
   Media-perf regression gating should be re-established in `soul-audio-core` (which owns
   the store); optionally, a coarse end-to-end app bench (cover / scan load latency
   through the `store_wrapper::MediaCache`) can be re-added here later.
2. Nightly library nav (`bench_nightly_nav_browse_1m`) is benched at 1M tracks, which
   subsumes a 500k run.

## Memory (RAM) profiling

RAM has two axes a heap profiler cannot combine, so measure both:

- **CPU heap / resident** - the process's own allocations (library, caches, runtime).
- **GPU memory** - textures/buffers owned by the kernel video-memory manager. This is
  **invisible to every heap profiler** (dhat, heaptrack, valgrind) and to the process
  working set; it only shows up in the OS's GPU performance counters.

### The metrics to trust (Windows)

Track these, not Task Manager's default "Memory" column (that is *active private working
set* and hides both untouched commit and GPU memory):

- `\Process(..)\Working Set - Private` - resident RAM exclusive to the process (the
  "footprint" number; noisy because the OS trims working sets to the standby list).
- `\Process(..)\Private Bytes` - private commit; trim-immune, so this is the authoritative
  **"did we leak"** signal.
- `\GPU Process Memory(pid_*)\Dedicated Usage` + `Shared Usage` - GPU memory, its own axis.

`scripts/measure-ram.ps1 -Name soul-audio-player` prints all of these for a running build.
Launch the app against a real library first: `SOUL_AUDIO_PLAYER_FOLDER=E:/audio-library` autoloads
it before the window opens.

### Measured baseline (release, E:/audio-library ~5700 tracks, idle)

CPU Private WS ~97 MB, Commit ~122 MB, GPU Dedicated ~14 MB -> ~111 MB footprint. For
reference a native Win32 player (foobar2000) is ~35-50 MB for a comparable library. **Parity
is not reachable for a GPU-composited app**: opening a wgpu surface loads the GPU driver +
D3D12/DXGI runtime + swapchain into the process (a measured ~50-140 MB fixed tax before the
app draws anything), which a GDI app never pays. The realistic target is **within ~2-4x of a
native player**, which this already meets; it stays an order of magnitude below Electron
players (250 MB-1 GB). The biggest wgpu lever - `MemoryHints::MemoryUsage` vs `Performance`
(~180 MB on D3D12) - is already the default in the `rune` device setup, which is why GPU
dedicated is only ~14 MB here.

### Heap attribution (when a CPU-side regression needs localizing)

`dhat-rs` is the one deep heap profiler that runs natively on Windows, and it is wired in
behind the **`dhat-heap`** cargo feature (off by default, never in shipped builds). Build and
run:

```
cargo build --release --features dhat-heap --bin soul-audio-player
SOUL_AUDIO_PLAYER_FOLDER=E:/audio-library SOUL_DHAT_SECS=90 \
  ./target/release/soul-audio-player     # loads the library, settles, flushes, exits
```

`SOUL_DHAT_SECS=<n>` auto-quits after `n` seconds (give the library time to load + settle),
flushing from a timer thread so no interactive quit is needed. It writes, to the cwd:

- `dhat-stats.txt` - the retained / peak / total-allocated figures (`dhat::HeapStats`), the
  reliable channel since a GUI-subsystem binary's stderr is often not captured.
- `dhat-heap.json` - the per-call-stack breakdown; load it in the DHAT viewer
  (`https://nnethercote.github.io/dh_view/dh_view.html`) and read the "At t-end" (retained)
  column. (Omit `SOUL_DHAT_SECS` and close the window by hand for an interactive capture.)

Measured (release, E:/audio-library ~5700 tracks, idle): **retained heap ~32 MiB**, peak
~61 MiB. That is the whole Rust heap - so of the ~97 MB Private Working Set, only ~a third is
our allocations; the rest is non-heap (the ~60 MB binary's resident code pages, the GPU driver
+ D3D12/DXGI runtime, thread stacks) which no heap profiler can see. The heap is already lean;
the footprint is dominated by the fixed GPU/runtime/code baseline. (jemalloc does not build on
`x86_64-pc-windows-msvc`; mimalloc would but was rejected for this app.)

### What is already bounded

The library view model interns artist/album/genre/format as `Arc<str>` (one allocation per
distinct value), so `TrackView` is ~200 B + unique title. The cover/texture caches are
byte-budgeted LRUs that are **cleared entirely on rest** (window hidden/minimised) and whose
main `tex` budget is **adaptive** to library size and available RAM
(`store_wrapper::adaptive_tex_budget`, ceiling `MEM_BUDGET`). Their summed active-browse
ceiling is guarded by `cover_cache_budget_ceilings_stay_bounded`.
