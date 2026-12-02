//! `cargo xtask perf --tier <pr|nightly|all> [--local]`: runs a whole perf
//! tier with one command so local runs and CI runs are identical. A tier is
//! one or more `cargo test --release <filter> -- --ignored --nocapture`
//! invocations against the `app` workspace's `soul-player` binary, where
//! `filter` is a substring match on the `bench_pr_*` / `bench_nightly_*`
//! test names declared under `app/src/perf/` (see that module's doc comment
//! for the `PERF <area>/<name> <metric>=<value>` line format and gating
//! doctrine these benches follow).
//!
//! `bench_real_*` benches (which read a real on-disk library) are not part
//! of any `--tier` mapping; `--local` adds a `"bench_real_"` filter on top
//! of whichever tier was requested (and requires `SOUL_MEDIA_BENCH_LIB` to
//! already be set, since those benches need a real library root). Without
//! `--local`, `SOUL_MEDIA_BENCH_LIB` is stripped from the child env so an
//! ambient value in the caller's shell can't leak into a tier run by
//! accident.

use std::io::{self, BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use crate::gate::{self, ws_by_name};

const USAGE: &str = "usage: cargo xtask perf --tier <pr|nightly|all> [--local]";

/// Maps a tier name to the cargo-test substring filter(s) that select its
/// benches. Pure and unit-tested on its own: a future rename of the
/// `bench_pr_` / `bench_nightly_` prefixes that isn't mirrored here fails
/// fast in `cargo test -p xtask`, instead of silently emptying the suite.
fn tier_filters(tier: &str) -> Option<Vec<&'static str>> {
    match tier {
        "pr" => Some(vec!["bench_pr_"]),
        "nightly" => Some(vec!["bench_nightly_"]),
        "all" => Some(vec!["bench_pr_", "bench_nightly_"]),
        _ => None,
    }
}

struct Args {
    tier: String,
    local: bool,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut tier: Option<String> = None;
    let mut local = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--tier" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| format!("--tier needs a value\n{USAGE}"))?;
                tier = Some(v.clone());
                i += 2;
            }
            "--local" => {
                local = true;
                i += 1;
            }
            other => return Err(format!("unknown perf argument {other:?}\n{USAGE}")),
        }
    }
    let tier = tier.ok_or_else(|| format!("--tier is required\n{USAGE}"))?;
    Ok(Args { tier, local })
}

/// Counts completed tests in a captured `cargo test -- --nocapture
/// --test-threads=1` run. Pure so the parsing logic is unit-testable without
/// spawning a process; a run that matched zero tests yields `(0, 0)`, which
/// the caller treats as the empty-filter guard tripping.
///
/// Two line shapes both count, because `--test-threads=1 --nocapture`
/// produces different output depending on whether the test printed
/// anything: a silent test's status lands on the SAME line as its
/// `test <name> ... ` header (`test ... ok`); a test that printed output
/// (every bench here does, via `perf!`) has the header print immediately
/// (before the test body runs), its own stdout interleave right after with
/// no newline in between, and then a BARE `ok`/`FAILED` on its own line once
/// the test returns (the harness never reprints the name). Assumes one
/// `test result: ...` summary per run (true with `--test-threads=1`, since
/// without it concurrent tests could interleave their header/body/status
/// lines against each other).
fn count_results(output: &str) -> (u64, u64) {
    let mut passed = 0u64;
    let mut failed = 0u64;
    for raw in output.lines() {
        let line = raw.trim_end();
        let bare = line.trim();
        if (line.starts_with("test ") && line.ends_with("... ok")) || bare == "ok" {
            passed += 1;
        } else if (line.starts_with("test ") && line.ends_with("... FAILED")) || bare == "FAILED" {
            failed += 1;
        }
    }
    (passed, failed)
}

/// Runs one filter's release benches in the `app` workspace, streaming the
/// child's stdout (so CI can scrape the `PERF ...` lines live) while also
/// accumulating it to parse the pass/fail/empty-match outcome once the child
/// exits. `local` controls whether the ambient `SOUL_MEDIA_BENCH_LIB` reaches
/// the child: passed through verbatim when true, explicitly stripped when
/// false so `bench_real_*` can't pick up an ambient library path when it
/// wasn't asked for. `--test-threads=1` serializes the run: these are
/// wall-clock benchmarks (parallel runs would contend for CPU and skew every
/// timing), and it guarantees one `test result: ...` summary line per run,
/// which `count_results` relies on.
fn run_filter(filter: &str, local: bool) -> Result<u64, String> {
    let ws = ws_by_name("app");
    let dir = gate::repo_root().join(ws.dir);
    let args = [
        "test",
        "-p",
        "soul-player-rune",
        "--bin",
        "soul-player",
        "--release",
        filter,
        "--",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
    ];
    println!("+ (app) cargo {}", args.join(" "));
    let mut cmd = Command::new(gate::cargo_shim());
    cmd.current_dir(&dir)
        .env_remove("RUSTUP_TOOLCHAIN")
        .env_remove("RUSTC")
        .env_remove("RUSTDOC")
        .env_remove("CARGO")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    if !local {
        cmd.env_remove("SOUL_MEDIA_BENCH_LIB");
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawning cargo test in app: {e}"))?;
    let stdout = child.stdout.take().expect("stdout was piped");
    let reader = BufReader::new(stdout);
    let mut captured = String::new();
    let out = io::stdout();
    for line in reader.lines() {
        let line = line.map_err(|e| format!("reading cargo test output: {e}"))?;
        {
            let mut lock = out.lock();
            let _ = writeln!(lock, "{line}");
            let _ = lock.flush();
        }
        captured.push_str(&line);
        captured.push('\n');
    }
    let status = child
        .wait()
        .map_err(|e| format!("waiting on cargo test in app: {e}"))?;
    let (passed, failed) = count_results(&captured);
    if !status.success() || failed > 0 || captured.contains("test result: FAILED") {
        return Err(format!(
            "perf filter {filter:?} FAILED in app ({status}, {passed} passed, {failed} failed)"
        ));
    }
    if passed == 0 {
        return Err(format!(
            "perf filter {filter:?} matched 0 tests (suite may have been renamed/emptied)"
        ));
    }
    Ok(passed)
}

pub fn perf(args: &[String]) -> Result<(), String> {
    let parsed = parse_args(args)?;
    let mut filters = tier_filters(&parsed.tier).ok_or_else(|| {
        format!(
            "unknown --tier {:?} (expected pr, nightly, or all)\n{USAGE}",
            parsed.tier
        )
    })?;

    if parsed.local {
        let has_lib = std::env::var_os("SOUL_MEDIA_BENCH_LIB").is_some_and(|v| !v.is_empty());
        if !has_lib {
            return Err(
                "--local given but SOUL_MEDIA_BENCH_LIB is unset; set it to a library root so bench_real_* benches can run".into(),
            );
        }
        // --local additionally runs the real-library layer on top of the requested tier.
        filters.push("bench_real_");
    }

    let mut total = 0u64;
    for filter in &filters {
        let passed = run_filter(filter, parsed.local)?;
        println!("perf {}: {filter} -> {passed} benches passed", parsed.tier);
        total += passed;
    }
    println!("perf {}: {total} benches passed", parsed.tier);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{count_results, tier_filters};

    #[test]
    fn tier_filters_maps_each_tier() {
        assert_eq!(tier_filters("pr"), Some(vec!["bench_pr_"]));
        assert_eq!(tier_filters("nightly"), Some(vec!["bench_nightly_"]));
        assert_eq!(
            tier_filters("all"),
            Some(vec!["bench_pr_", "bench_nightly_"])
        );
        assert_eq!(tier_filters("bogus"), None);
    }

    #[test]
    fn count_results_reads_pass_and_fail_lines() {
        let output = "\
running 2 tests
PERF decode/jxl ratio=5.8
test perf::decode::bench_pr_decode_jxl ... ok
test perf::decode::bench_pr_decode_cover ... FAILED

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 10 filtered out
";
        assert_eq!(count_results(output), (1, 1));
    }

    #[test]
    fn count_results_is_zero_for_an_empty_match() {
        let output = "\
running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 12 filtered out
";
        assert_eq!(count_results(output), (0, 0));
    }

    /// `--test-threads=1 --nocapture`'s real shape (observed running the actual suite): the
    /// `test <name> ... ` header prints before the test body runs, the test's own `perf!`
    /// output interleaves right after with no newline in between, and a BARE `ok`/`FAILED`
    /// lands on its own line once the test returns.
    #[test]
    fn count_results_handles_single_threaded_nocapture_format() {
        let output = "\
running 2 tests
test perf::decode::bench_pr_decode_alloc ... PERF decode/cold_alloc allocs=9
PERF decode/cold_alloc mb=1.88378
ok
test perf::decode::bench_pr_decode_cover ... PERF decode/cover_decode_cold_fullres ms_per_iter=30.68
ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 15 filtered out; finished in 0.05s
";
        assert_eq!(count_results(output), (2, 0));
    }
}
