//! The OS media session sits behind the `MediaSessionPort` trait
//! (`app/src/media_session/mod.rs`). `souvlaki` is the desktop adapter only: no other
//! app source names it, so a platform without it (Android, iOS) compiles the adapter
//! out with one `cfg` and plugs in its own port.

mod common;

use common::{root, rust_sources};

/// The adapter and its tests: the only app sources allowed to name `souvlaki`.
const ADAPTER: &str = "app/src/media_session/souvlaki_adapter";

#[test]
fn souvlaki_is_named_only_in_the_media_session_adapter() {
    let repo = root();
    let mut sources = Vec::new();
    rust_sources(&repo.join("app/src"), &mut sources);
    assert!(!sources.is_empty(), "no Rust sources found under app/src");
    let mut offenders = Vec::new();
    for (path, text) in sources {
        let rel = path
            .strip_prefix(&repo)
            .expect("source under the repo")
            .to_string_lossy()
            .replace('\\', "/");
        if rel.starts_with(ADAPTER) {
            continue;
        }
        for (i, line) in text.lines().enumerate() {
            // The crate, not the adapter module's name (`mod souvlaki_adapter;` in mod.rs).
            if line.replace("souvlaki_adapter", "").contains("souvlaki") {
                offenders.push(format!("{rel}:{}", i + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "`souvlaki` is the desktop adapter of the media session port (`MediaSessionPort`); \
         name it only in {ADAPTER}.rs and reach the OS session through the port. Found in:\n{}",
        offenders.join("\n")
    );
}
