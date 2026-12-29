//! Shared helpers for the guardrail tests (`crates/guardrail-tests/tests/adr*.rs`).
//!
//! Each test file uses a different subset, so unused helpers are allowed.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// The repo root (this crate is `crates/guardrail-tests`).
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/guardrail-tests sits two levels below the repo root")
        .to_path_buf()
}

/// Read a repo file; `adr` names the ADR in the panic message.
pub fn read(adr: &str, rel: &str) -> String {
    std::fs::read_to_string(root().join(rel))
        .unwrap_or_else(|e| panic!("ADR {adr}: read {rel}: {e}"))
}

/// Every file git tracks, as repo-relative `/` paths.
pub fn tracked_files() -> Vec<String> {
    let out = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root())
        .output()
        .expect("the guardrail tests need git");
    assert!(out.status.success(), "git ls-files failed");
    String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// Every `NNNN-*.md` file under `docs/adr`, as (file name, text), sorted.
pub fn adr_files() -> Vec<(String, String)> {
    let dir = root().join("docs").join("adr");
    let mut out: Vec<(String, String)> = std::fs::read_dir(&dir)
        .expect("read docs/adr")
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let numbered = name.len() > 5 && name[..4].bytes().all(|b| b.is_ascii_digit());
            (numbered && name.ends_with(".md") && &name[4..5] == "-").then(|| {
                let text = std::fs::read_to_string(e.path()).expect("read an ADR file");
                (name, text)
            })
        })
        .collect();
    out.sort();
    out
}

/// Collect every `.rs` file under `dir` (skipping `target/` and `vendor/`).
pub fn rust_sources(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name();
        if p.is_dir() {
            if name != "target" && name != "vendor" && name != "node_modules" {
                rust_sources(&p, out);
            }
        } else if p.extension().is_some_and(|x| x == "rs") {
            if let Ok(t) = std::fs::read_to_string(&p) {
                out.push((p, t));
            }
        }
    }
}

/// Names of the ones in `wired` whose flag is false.
pub fn missing<'a>(wired: &[(bool, &'a str)]) -> Vec<&'a str> {
    wired
        .iter()
        .filter(|(ok, _)| !ok)
        .map(|(_, w)| *w)
        .collect()
}
