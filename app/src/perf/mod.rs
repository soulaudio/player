//! Perf test harness: the shared synthetic load generators ([`generators`])
//! and the `PERF` line emitter every scale/profiling bench in this crate
//! reports through. Test-only (`#[cfg(test)]` in `main.rs`): every bench
//! that uses it is itself a `#[cfg(test)] #[ignore]` test, run on demand
//! with `--ignored`, never as part of the normal suite.
//!
//! # Gating philosophy
//!
//! A bench may hard-`assert!` only a runner-independent invariant or ratio:
//! an allocation count that must stay O(window) not O(library), a dedup
//! ratio, a cache hit returning the same `Rc`, and so on. It must NEVER
//! assert an absolute wall-clock millisecond figure AS A PERF-REGRESSION GATE,
//! because CI runners vary too widely in speed for a ms-based gate to be both
//! tight enough to catch a regression and loose enough not to flake. The SOLE
//! sanctioned exception is a pre-existing product FRAME-DEADLINE budget: the
//! 16 ms single-frame paint deadline (a hard 60 Hz UX SLA, not a speed-tuning
//! target), asserted by `nav::bench_pr_nav_first_paint` and
//! `queue::bench_pr_queue_op_latency`, both release-guarded so a slow debug
//! build cannot flake them. That deadline is a correctness bound the product
//! must meet on any plausible runner, not a between-runs speed comparison.
//! Wall-clock numbers are otherwise always PRINTED, via the [`perf!`] macro below in the
//! `PERF <area>/<name> <metric>=<value> [n=<n>]` line format later CI tooling
//! parses (see [`parse_perf_line`]), and are never themselves the subject of
//! an `assert!`. Where a bench still wants a guard against a gross
//! regression on top of the printed number, that guard's `assert!` is gated
//! behind `!cfg!(debug_assertions)` (RELEASE builds only), since debug-build
//! timings are not comparable run to run and would make the guard flake
//! under a plain `cargo test`.

// NOTE: `gen` is a reserved keyword under the 2024 edition (reserved for a
// future `gen {}` generator-block syntax), so the module holding the shared
// synthetic-library generators is named `generators` (not `gen`) while its
// file stays `gen.rs`.
#[path = "gen.rs"]
pub(crate) mod generators;

// Load composites (task 6): the 1M-track Albums-grid scroll report. The former warm-vs-cold /
// concurrent-decode / decode-churn benches measured the app-side media decode + byte-budgeted
// cache that the media migration moved into core (`soul-audio-media`'s sealed `MediaStore`), so
// they were removed here; media-perf gating now belongs to core. See `load`'s module doc.
pub(crate) mod load;

// Home bento-page scale benches: the pick-memo-holds / pick-alloc / render-window
// PR-tier gates (`bench_pr_*`), the nightly 1M-track report (`bench_nightly_*`), and
// the real-library baseline (`bench_real_*`, self-skips).
pub(crate) mod home;

// Navigation / library-browse scale benches (migrated out of `main.rs`): the
// PR-tier gates (`bench_pr_*`) and the nightly 1M-track reports (`bench_nightly_*`).
pub(crate) mod nav;

// Sidebar queue-rail scale benches (migrated out of `main.rs`): the op-latency /
// memo-holds PR-tier gates (`bench_pr_*`) and the 10k-scale nightly load report
// (`bench_nightly_*`).
pub(crate) mod queue;

// Scans-gallery scale benches (migrated out of the old release-bench module): the content-dedup
// + grid-virtualization PR-tier gates (`bench_pr_*`), the bigger-scan nightly coverage
// (`bench_nightly_*`), and the real-library layer (`bench_real_*`, self-skips).
pub(crate) mod scans;

/// Formats one `PERF` line: the hard line-format contract later CI parsing
/// depends on. Kept as a pure function (no I/O) so it is unit-testable
/// without capturing stdout; [`perf!`] only adds the `println!` around it.
pub(crate) fn perf_line(
    area: &str,
    name: &str,
    metric: &str,
    value: f64,
    n: Option<u64>,
) -> String {
    match n {
        Some(n) => format!("PERF {area}/{name} {metric}={value} n={n}"),
        None => format!("PERF {area}/{name} {metric}={value}"),
    }
}

/// Parses a line emitted by [`perf!`] back into `(area/name, metric, value,
/// n)`. Returns `None` for anything that isn't a well-formed `PERF` line, so
/// log scraping can filter a mixed stream without pre-checking each line.
pub(crate) fn parse_perf_line(line: &str) -> Option<(String, String, f64, Option<u64>)> {
    let rest = line.strip_prefix("PERF ")?;
    let mut parts = rest.split_whitespace();
    let area_name = parts.next()?;
    let (metric, value) = parts.next()?.split_once('=')?;
    let value: f64 = value.parse().ok()?;
    let n: Option<u64> = match parts.next() {
        Some(kv) => {
            let (key, n_val) = kv.split_once('=')?;
            if key != "n" {
                return None;
            }
            Some(n_val.parse().ok()?)
        }
        None => None,
    };
    Some((area_name.to_string(), metric.to_string(), value, n))
}

/// Prints one scale-profiling data point in the `PERF` line format every
/// bench in this crate reports through, so CI tooling has exactly one format
/// to parse regardless of which bench emitted it. `perf!(area, name, metric
/// = value)` prints `PERF area/name metric=value`; a trailing `, n = <n>`
/// adds ` n=<n>` (the input size the measurement was taken at).
#[macro_export]
macro_rules! perf {
    ($area:expr, $name:expr, $metric:ident = $value:expr) => {
        println!(
            "{}",
            $crate::perf::perf_line($area, $name, stringify!($metric), ($value) as f64, None)
        )
    };
    ($area:expr, $name:expr, $metric:ident = $value:expr, n = $n:expr) => {
        println!(
            "{}",
            $crate::perf::perf_line(
                $area,
                $name,
                stringify!($metric),
                ($value) as f64,
                Some(($n) as u64)
            )
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perf_line_roundtrips() {
        assert_eq!(
            perf_line("decode", "jxl", "ratio", 5.8, None),
            "PERF decode/jxl ratio=5.8"
        );
        assert_eq!(
            parse_perf_line("PERF decode/jxl ratio=5.8"),
            Some(("decode/jxl".into(), "ratio".into(), 5.8, None))
        );
        assert_eq!(
            parse_perf_line("PERF nav/browse built=42 n=50000"),
            Some(("nav/browse".into(), "built".into(), 42.0, Some(50000)))
        );
        assert_eq!(parse_perf_line("not a perf line"), None);
    }

    /// Forces the `perf!` macro itself to type-check and expand (both arms),
    /// not just the pure `perf_line` formatter it delegates to. No output
    /// assertion: the point is compile-time coverage of the macro body.
    #[test]
    fn perf_macro_expands() {
        perf!("decode", "jxl", ratio = 5.8);
        perf!("nav", "browse", built = 42, n = 50000);
    }
}
