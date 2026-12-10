//! Repo automation for soul-player-ng. Run via `cargo xtask <command>`.
//!
//! Pure Rust (no external task runner) so it behaves identically on Windows,
//! macOS, Linux, and CI. Git hooks are managed by lefthook (`lefthook.yml`):
//! pre-commit runs `cargo xtask precommit`, pre-push runs `cargo xtask verify`.

use std::process::exit;

mod admin_ui;
mod gate;
mod perf;

const USAGE: &str = "usage: cargo xtask <precommit|verify|ci|perf --tier <pr|nightly|all> [--local]|build-admin-ui>";

fn main() {
    let cmd = std::env::args().nth(1).unwrap_or_default();
    let rest: Vec<String> = std::env::args().skip(2).collect();
    let result = match cmd.as_str() {
        "precommit" => gate::precommit(),
        "verify" => gate::verify(&rest),
        "ci" => gate::ci(),
        "perf" => perf::perf(&rest),
        "build-admin-ui" => admin_ui::build(),
        "" => {
            eprintln!("{USAGE}");
            exit(2);
        }
        other => {
            eprintln!("unknown xtask command: {other:?}");
            eprintln!("{USAGE}");
            exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("xtask failed: {e}");
        exit(1);
    }
}
