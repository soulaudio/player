//! ADR coverage gate (docs/guardrails/adr.md): every ADR has a valid Status
//! line, an index entry and an enforcing test; ADRs from 0021 on have their own
//! test file here (`crates/guardrail-tests/tests/`); no guardrail test is empty or ignored.
//!
//! Root workspace, stable toolchain, no GUI deps: it runs in pre-push and in
//! `CI - Guardrails` on every change. `architecture_decisions_are_all_recorded`
//! in `app/src/arch_tests.rs` keeps an overlapping check inside the app head.

mod common;

use std::collections::BTreeSet;

use common::{adr_files, root, rust_sources};

/// The first ADR that must have its own `tests/adr_NNNN_*.rs` file in this crate.
const OWN_FILE_FROM: u32 = 21;

#[test]
fn every_adr_has_a_valid_status_on_line_3() {
    let mut problems = Vec::new();
    for (name, text) in adr_files() {
        let line = text.lines().nth(2).unwrap_or("").trim_end();
        let status = line.strip_prefix("- Status: ").unwrap_or("");
        let superseded = status
            .strip_prefix("Superseded by ADR-")
            .or_else(|| status.strip_prefix("Superseded by ADR "))
            .is_some_and(|n| n.len() == 4 && n.bytes().all(|b| b.is_ascii_digit()));
        if !(["Proposed", "Accepted", "Deprecated"].contains(&status) || superseded) {
            problems.push(format!("{name}: line 3 is {line:?}"));
        }
    }
    assert!(
        problems.is_empty(),
        "line 3 of an ADR must be `- Status: Proposed|Accepted|Deprecated|Superseded by \
         ADR-NNNN` (docs/adr/README.md):\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn the_adr_index_lists_every_adr() {
    let readme = std::fs::read_to_string(root().join("docs/adr/README.md"))
        .expect("docs/adr/README.md is the ADR index");
    let files: BTreeSet<String> = adr_files().into_iter().map(|(n, _)| n).collect();
    let mut problems: Vec<String> = files
        .iter()
        .filter(|f| !readme.contains(&format!("]({f})")))
        .map(|f| format!("{f} is not linked from the index"))
        .collect();
    for link in readme.split("](").skip(1) {
        let target = link.split(')').next().unwrap_or("");
        let numbered = target.len() > 5 && target[..4].bytes().all(|b| b.is_ascii_digit());
        if numbered && target.ends_with(".md") && !files.contains(target) {
            problems.push(format!("the index links {target}, which does not exist"));
        }
    }
    assert!(
        problems.is_empty(),
        "docs/adr/README.md must index every ADR:\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn every_adr_is_cited_by_a_test() {
    let repo = root();
    let mut sources = Vec::new();
    for dir in ["app/src", "app/tests", "crates"] {
        rust_sources(&repo.join(dir), &mut sources);
    }
    // Only files that hold tests count as enforcement.
    let tests: String = sources
        .into_iter()
        .filter(|(_, t)| t.contains("#[test]"))
        .map(|(_, t)| t)
        .collect();
    let own: Vec<String> = std::fs::read_dir(repo.join("crates/guardrail-tests/tests"))
        .expect("read crates/guardrail-tests/tests")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let mut problems = Vec::new();
    for (name, _) in adr_files() {
        let num = &name[..4];
        if !tests.contains(&format!("ADR {num}")) {
            problems.push(format!("{name}: no test cites `ADR {num}`"));
        }
        let n: u32 = num.parse().expect("a 4-digit ADR number");
        let file = format!("adr_{num}_");
        if n >= OWN_FILE_FROM && !own.iter().any(|f| f.starts_with(&file)) {
            problems.push(format!(
                "{name}: no crates/guardrail-tests/tests/{file}*.rs"
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "every ADR needs an enforcing test (docs/guardrails/adr.md):\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn no_guardrail_test_is_empty_or_ignored() {
    let ignore_attr = concat!("#[", "ignore");
    let mut sources = Vec::new();
    rust_sources(&root().join("crates/guardrail-tests/tests"), &mut sources);
    let mut problems = Vec::new();
    for (path, text) in sources {
        let name = path.display().to_string();
        if text.contains(ignore_attr) {
            problems.push(format!("{name}: has an ignored test"));
        }
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        for (i, l) in lines.iter().enumerate() {
            if *l == "#[test]" {
                let sig = lines.get(i + 1).copied().unwrap_or("");
                let next = lines.get(i + 2).copied().unwrap_or("");
                if sig.ends_with("{}") || (sig.ends_with('{') && next == "}") {
                    problems.push(format!("{name}: empty test `{sig}`"));
                }
            }
        }
    }
    assert!(
        problems.is_empty(),
        "guardrail tests must not be empty or ignored (docs/guardrails/adr.md):\n  {}",
        problems.join("\n  ")
    );
}
