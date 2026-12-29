//! ADR 0021: commits and PR titles follow the shared convention.
//!
//! The checker itself is `xtask/src/commit_msg.rs`; it is compiled into this
//! test too, so the shared vectors run as part of the guardrail suite.

mod common;

#[path = "../../../xtask/src/commit_msg.rs"]
#[allow(dead_code)]
mod commit_msg;

use common::{missing, read, root};

#[test]
fn adr_0021_the_checker_passes_every_shared_vector() {
    let path = root().join("docs/guardrails/commit-vectors.json");
    let (ok, total, fails) = commit_msg::run_vectors(&path).expect("ADR 0021: read the vectors");
    assert!(
        fails.is_empty() && total == 53,
        "ADR 0021: the commit checker must pass all 53 shared cases, got {ok}/{total}:\n{}",
        fails.join("\n")
    );
}

#[test]
fn adr_0021_hooks_and_ci_run_the_checker() {
    let lefthook = read("0021", "lefthook.yml");
    let title = read("0021", ".github/workflows/pr-title.yml");
    let guard = read("0021", ".github/workflows/ci-guardrails.yml");
    let wired = [
        (
            lefthook.contains("cargo xtask check-commit-msg {1}"),
            "lefthook commit-msg",
        ),
        (
            lefthook.contains("cargo xtask commit-vectors"),
            "lefthook pre-push vectors",
        ),
        (title.contains("cargo xtask check-pr-title"), "pr-title.yml"),
        (
            guard.contains("cargo xtask check-commits"),
            "ci-guardrails.yml PR commits",
        ),
        (
            guard.contains("cargo xtask check-main"),
            "ci-guardrails.yml main headers",
        ),
        (
            guard.contains("cargo xtask commit-vectors"),
            "ci-guardrails.yml vectors",
        ),
    ];
    let gaps = missing(&wired);
    assert!(
        gaps.is_empty(),
        "ADR 0021: the commit checker is not wired into: {gaps:?}"
    );
}
