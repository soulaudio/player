//! ADR 0023: size limits (with a shrink-only baseline) and the toolchain pins.

mod common;

use std::collections::BTreeMap;

use common::{read, root, tracked_files};

const CODE_LIMIT: usize = 400;
const AGENTS_LIMIT: usize = 40;
const GUARDRAIL_LIMIT: usize = 150;
const CODE_EXT: &[&str] = &[
    "rs", "py", "sh", "ps1", "toml", "yml", "yaml", "ts", "tsx", "js", "mjs", "astro", "css", "tf",
    "nix",
];
/// Third-party code kept verbatim (see its own README); not ours to split.
const EXEMPT_DIRS: &[&str] = &["app/vendor/"];

fn baseline() -> BTreeMap<String, usize> {
    let v: serde_json::Value =
        serde_json::from_str(&read("0023", "docs/guardrails/size-baseline.json"))
            .expect("ADR 0023: size-baseline.json is JSON");
    v["files"]
        .as_object()
        .expect("ADR 0023: size-baseline.json has a `files` object")
        .iter()
        .map(|(k, n)| {
            let n = n.as_u64().expect("ADR 0023: a line count");
            (k.clone(), usize::try_from(n).expect("ADR 0023: fits usize"))
        })
        .collect()
}

#[test]
fn adr_0023_code_files_fit_or_only_shrink() {
    let base = baseline();
    let mut problems = Vec::new();
    let mut seen = BTreeMap::new();
    for f in tracked_files() {
        let ext = f.rsplit('.').next().unwrap_or("");
        if !CODE_EXT.contains(&ext) || EXEMPT_DIRS.iter().any(|d| f.starts_with(d)) {
            continue;
        }
        // Deleted in the work tree (not yet committed) or not UTF-8: skip.
        let Ok(text) = std::fs::read_to_string(root().join(&f)) else {
            continue;
        };
        if text.starts_with("// @generated") {
            continue;
        }
        let n = text.lines().count();
        seen.insert(f.clone(), n);
        match base.get(&f) {
            Some(&max) if n > max => {
                problems.push(format!("{f}: {n} lines, baseline {max} (may only shrink)"));
            }
            None if n > CODE_LIMIT => problems.push(format!("{f}: {n} lines (max {CODE_LIMIT})")),
            _ => {}
        }
    }
    for f in base.keys() {
        match seen.get(f) {
            None => problems.push(format!("{f}: in the baseline but gone; remove the entry")),
            Some(&n) if n <= CODE_LIMIT => problems.push(format!(
                "{f}: now {n} lines, fits; remove the baseline entry"
            )),
            _ => {}
        }
    }
    assert!(
        problems.is_empty(),
        "ADR 0023: size limits (docs/guardrails/size-baseline.json):\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn adr_0023_router_and_guardrail_docs_fit() {
    let mut problems = Vec::new();
    let agents = read("0023", "AGENTS.md").lines().count();
    if agents > AGENTS_LIMIT {
        problems.push(format!("AGENTS.md: {agents} lines (max {AGENTS_LIMIT})"));
    }
    let dir = root().join("docs/guardrails");
    for e in std::fs::read_dir(&dir)
        .expect("ADR 0023: docs/guardrails exists")
        .flatten()
    {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) == Some("md") {
            let n = std::fs::read_to_string(&p)
                .expect("ADR 0023: read a guardrail doc")
                .lines()
                .count();
            if n > GUARDRAIL_LIMIT {
                problems.push(format!(
                    "{}: {n} lines (max {GUARDRAIL_LIMIT})",
                    p.display()
                ));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "ADR 0023: doc size limits:\n  {}",
        problems.join("\n  ")
    );
}

/// The `channel = "..."` value of a rust-toolchain.toml.
fn channel(rel: &str) -> String {
    read("0023", rel)
        .lines()
        .find_map(|l| l.trim().strip_prefix("channel = "))
        .map(|v| v.trim_matches('"').to_string())
        .unwrap_or_default()
}

fn all_digits(parts: &[&str]) -> bool {
    parts
        .iter()
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

#[test]
fn adr_0023_the_rust_toolchains_are_pinned_exactly() {
    let stable = channel("rust-toolchain.toml");
    let parts: Vec<&str> = stable.split('.').collect();
    assert!(
        parts.len() == 3 && all_digits(&parts),
        "ADR 0023: rust-toolchain.toml must pin an exact X.Y.Z channel, found {stable:?}"
    );
    let nightly = channel("app/rust-toolchain.toml");
    let date: Vec<&str> = nightly
        .strip_prefix("nightly-")
        .unwrap_or("")
        .split('-')
        .collect();
    assert!(
        date.len() == 3 && all_digits(&date),
        "ADR 0023: app/rust-toolchain.toml must pin a dated nightly-YYYY-MM-DD, found {nightly:?}"
    );
    let mut problems = Vec::new();
    for e in std::fs::read_dir(root().join(".github/workflows"))
        .expect("ADR 0023: .github/workflows")
        .flatten()
    {
        let name = e.file_name().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(e.path()).unwrap_or_default();
        for bad in [
            "dtolnay/rust-toolchain",
            "rustup toolchain install",
            "rustup default",
        ] {
            if text.contains(bad) {
                problems.push(format!("{name}: `{bad}` selects another toolchain"));
            }
        }
        // `cargo +nightly ...` (but not prose like "cargo + rustup").
        let plus_toolchain = text.match_indices("cargo +").any(|(i, m)| {
            text[i + m.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
        });
        if plus_toolchain {
            problems.push(format!(
                "{name}: `cargo +<toolchain>` selects another toolchain"
            ));
        }
        // The RustSec / deny jobs run prebuilt binaries on `stable` (see that file).
        if text.contains("RUSTUP_TOOLCHAIN") && name != "ci-security.yml" {
            problems.push(format!("{name}: RUSTUP_TOOLCHAIN overrides the pin"));
        }
    }
    assert!(
        problems.is_empty(),
        "ADR 0023: the toolchain pins:\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn adr_0023_node_is_pinned_for_the_npm_projects() {
    let version = read("0023", ".node-version").trim().to_string();
    let parts: Vec<&str> = version.split('.').collect();
    assert!(
        parts.len() == 3 && all_digits(&parts),
        "ADR 0023: .node-version must pin an exact X.Y.Z, found {version:?}"
    );
    let mut problems = Vec::new();
    for dir in ["crates/soul-audio-server/admin-ui", "website"] {
        let pkg: serde_json::Value =
            serde_json::from_str(&read("0023", &format!("{dir}/package.json")))
                .expect("ADR 0023: package.json is JSON");
        let engines = pkg["engines"]["node"].as_str().unwrap_or("");
        if !engines.contains(&version) {
            problems.push(format!(
                "{dir}/package.json: engines.node {engines:?} does not name {version}"
            ));
        }
        let npmrc = std::fs::read_to_string(root().join(dir).join(".npmrc")).unwrap_or_default();
        if !npmrc.lines().any(|l| l.trim() == "engine-strict=true") {
            problems.push(format!("{dir}/.npmrc: engine-strict=true is missing"));
        }
    }
    let ci = read("0023", ".github/workflows/ci-main.yml");
    if !ci.contains("node-version-file: .node-version") {
        problems.push("ci-main.yml: the admin-ui job must use node-version-file".into());
    }
    assert!(
        problems.is_empty(),
        "ADR 0023: the Node pin:\n  {}",
        problems.join("\n  ")
    );
}
