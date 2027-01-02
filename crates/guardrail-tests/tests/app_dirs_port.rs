//! The app's base directories come from one port (`crates/soul-player-host/src/app_dirs.rs`).
//!
//! Only the port's desktop adapter and the two desktop-only modules (uninstall, the macOS
//! move to Applications) may call the `dirs` crate. Anything else would bypass the sandbox
//! dirs a phone installs at startup.

mod common;

use common::{root, rust_sources};

/// Files allowed to name the `dirs` crate directly, by file name.
const ALLOWED: &[&str] = &["app_dirs.rs", "uninstall.rs", "app_location.rs"];

/// True when `line` calls into the `dirs` crate (`dirs::`, not `app_dirs::` or `xdg_dirs::`).
fn names_dirs_crate(line: &str) -> bool {
    line.match_indices("dirs::").any(|(i, _)| {
        line[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
    })
}

#[test]
fn only_the_app_dirs_port_calls_the_dirs_crate() {
    let mut sources = Vec::new();
    rust_sources(&root().join("app").join("src"), &mut sources);
    rust_sources(
        &root().join("crates/soul-player-host").join("src"),
        &mut sources,
    );
    assert!(!sources.is_empty(), "found no sources under app/src");
    let mut offenders = Vec::new();
    for (path, text) in &sources {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if ALLOWED.contains(&name) {
            continue;
        }
        for (n, line) in text.lines().enumerate() {
            if names_dirs_crate(line) {
                let rel = path.strip_prefix(root()).unwrap_or(path);
                offenders.push(format!("{}:{}: {}", rel.display(), n + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "base dirs must come from the app dirs port (soul_player_host::app_dirs::get()), \
         not from the `dirs` crate; only {ALLOWED:?} may call it:\n  {}",
        offenders.join("\n  ")
    );
}

#[test]
fn the_dirs_matcher_ignores_longer_names() {
    assert!(names_dirs_crate("dirs::cache_dir()"));
    assert!(names_dirs_crate("let x = dirs::home_dir();"));
    assert!(!names_dirs_crate("app_dirs::get()"));
    assert!(!names_dirs_crate("xdg_dirs::find()"));
}
