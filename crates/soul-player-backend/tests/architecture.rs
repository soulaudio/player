//! Architecture boundary tests.
//!
//! The project rules (docs/ARCHITECTURE.md, with the decision records under
//! docs/adr): **the UI is just visualization; all logic lives outside it** (ADR
//! 0002), and **the layers depend downward only** (ADR 0017). `soul-player-backend`
//! is the headless logic layer: it must never pull in a GUI/windowing stack, and
//! nothing above it may sit below it in the dependency graph, so it stays reusable
//! off the desktop (and, long-term, on firmware).
//!
//! The GUI ban is also enforced CI-side by the `[bans]` list in the root
//! `deny.toml` (`cargo deny check bans`); keep the two GUI lists in sync.
//!
//! Both tests resolve the dependency graph with `cargo metadata`. If that can't
//! run (offline with un-fetched git deps, missing `cargo`), they skip rather than
//! failing spuriously; CI always has the graph, so the gates still hold there.

use std::process::Command;

/// The workspace dependency graph via `cargo metadata`, or `None` when cargo
/// cannot run (the caller then skips rather than failing spuriously).
fn workspace_metadata() -> Option<serde_json::Value> {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()?;
    if !output.status.success() {
        eprintln!(
            "architecture test skipped: `cargo metadata` unavailable; the deny.toml [bans] gate \
             still enforces the GUI ban in CI"
        );
        return None;
    }
    Some(serde_json::from_slice(&output.stdout).expect("cargo metadata emits valid JSON"))
}

/// The names of `package`'s normal (non-dev, non-build) dependencies. A dev or
/// build dependency is not a runtime layering edge, so only `kind: null` deps
/// count (see ADR 0017).
fn normal_deps<'a>(meta: &'a serde_json::Value, package: &str) -> Vec<&'a str> {
    meta["packages"]
        .as_array()
        .expect("metadata has a packages array")
        .iter()
        .find(|p| p["name"].as_str() == Some(package))
        .and_then(|p| p["dependencies"].as_array())
        .map(|deps| {
            deps.iter()
                .filter(|d| d["kind"].is_null())
                .filter_map(|d| d["name"].as_str())
                .collect()
        })
        .unwrap_or_default()
}

/// GUI / windowing crates that must never appear in the headless service's
/// dependency closure. Mirrors `deny.toml`'s `[bans].deny`.
const FORBIDDEN: &[&str] = &[
    "tauri",
    "wry",
    "tao",
    "webkit2gtk",
    "gtk",
    "gtk3",
    "rune",
    "wgpu",
    "winit",
];

#[test]
fn headless_service_has_no_gui_dependencies() {
    let Some(meta) = workspace_metadata() else {
        return;
    };

    let offenders: Vec<String> = meta["packages"]
        .as_array()
        .expect("metadata has a packages array")
        .iter()
        .filter_map(|p| p["name"].as_str())
        .filter(|name| FORBIDDEN.contains(name))
        .map(str::to_owned)
        .collect();

    assert!(
        offenders.is_empty(),
        "ARCHITECTURE VIOLATION: the headless `soul-player-backend` workspace pulled in \
         GUI/windowing crate(s) {offenders:?}. The UI head is just visualization, all \
         logic must stay outside it (in this service or soul-audio-core). Move the \
         offending code into the Rune app (`app`) instead. See ADR 0002 \
         (docs/adr/0002-ui-head-is-visualization-only.md) and docs/ARCHITECTURE.md."
    );
}

#[test]
fn layers_depend_downward_only() {
    let Some(meta) = workspace_metadata() else {
        return;
    };

    // Downward-only: a lower layer must not take a normal dependency on a layer above it.
    // `soul-player-backend` sits below host and server; `soul-audio-server` skips the host (a server
    // owns no audio sink). The `app -> host` edge lives in a separate workspace and is enforced
    // by compilation there.
    let mut offenders: Vec<String> = Vec::new();
    for upper in ["soul-player-host", "soul-audio-server"] {
        if normal_deps(&meta, "soul-player-backend").contains(&upper) {
            offenders.push(format!("soul-player-backend -> {upper}"));
        }
    }
    if normal_deps(&meta, "soul-audio-server").contains(&"soul-player-host") {
        offenders.push("soul-audio-server -> soul-player-host".to_owned());
    }

    assert!(
        offenders.is_empty(),
        "[ADR 0017: docs/adr/0017-layers-depend-downward-only.md] a reverse (upward) dependency \
         edge was found: {offenders:?}. Layers depend downward only (app -> host -> backend -> \
         core; server -> backend -> core). Move shared logic down into a lower layer instead of \
         reaching up."
    );
}
