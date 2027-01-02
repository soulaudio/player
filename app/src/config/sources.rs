//! The persisted library source list: watched folders (with their enabled
//! flags) and, for the mobile heads, platform source handles.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use soul_player_host::SourceRef;

use super::{load, save};

/// Persist the watched folders. Only UTF-8-representable paths are saved, the
/// rare non-UTF-8 path is skipped rather than corrupting the file. This plain
/// source-list save carries no per-source enabled info, so it clears any stored
/// disabled subset (everything becomes enabled) rather than stranding a stale
/// flag; `save_sources_enabled` is the enabled-aware counterpart. Retained for
/// back-compat (and exercised by the config tests).
#[allow(dead_code)]
pub fn save_sources(folders: &[PathBuf]) {
    let mut cfg = load();
    cfg.sources = folders
        .iter()
        .filter_map(|p| p.to_str().map(String::from))
        .collect();
    cfg.sources_disabled.clear();
    save(&cfg);
}

/// The saved sources paired with their enabled flag. A path absent from
/// `sources_disabled` (which includes every path in an old config written before
/// the field existed) loads as enabled.
///
/// Remote server URLs are ignored: `sources` is the LOCAL watched-folder list, but
/// an earlier bug persisted a remote's URL here too (its `SourceStatus.path` is the
/// URL). Such an entry, restored as a local "folder", would never be a directory and
/// would show as an offline, 0-track duplicate of the remote. Skipping anything that
/// carries a URL scheme (`://`, which a filesystem path never does) heals an already-
/// corrupted config on the next launch; remotes still reconnect from `config.remotes`.
pub fn load_sources_with_enabled() -> Vec<(PathBuf, bool)> {
    let cfg = load();
    let disabled: std::collections::HashSet<&str> =
        cfg.sources_disabled.iter().map(String::as_str).collect();
    cfg.sources
        .iter()
        .filter(|s| !s.contains("://"))
        .map(|s| (PathBuf::from(s), !disabled.contains(s.as_str())))
        .collect()
}

/// Persist the sources together with their enabled flags: the full set goes to
/// `sources`, and the disabled subset to `sources_disabled`. Only UTF-8 paths are
/// saved (a non-UTF-8 path is skipped rather than corrupting the file).
pub fn save_sources_enabled(entries: &[(PathBuf, bool)]) {
    let mut cfg = load();
    cfg.sources = entries
        .iter()
        .filter_map(|(p, _)| p.to_str().map(String::from))
        .collect();
    cfg.sources_disabled = entries
        .iter()
        .filter(|(_, en)| !en)
        .filter_map(|(p, _)| p.to_str().map(String::from))
        .collect();
    save(&cfg);
}

/// One persisted platform source handle (`[[source_handles]]`), the config
/// form of a [`SourceRef::Handle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SourceHandle {
    scheme: String,
    id: String,
    token: String,
    label: String,
    #[serde(default = "enabled_by_default")]
    enabled: bool,
}

fn enabled_by_default() -> bool {
    true
}

/// The saved platform source handles with their enabled flags. Always empty on
/// desktop. The mobile heads restore them at startup next to
/// [`load_sources_with_enabled`].
#[allow(dead_code)] // the call site comes with the mobile heads
pub fn load_source_handles() -> Vec<(SourceRef, bool)> {
    load()
        .source_handles
        .into_iter()
        .map(|h| {
            let source = SourceRef::Handle {
                scheme: h.scheme,
                id: h.id,
                token: h.token,
                label: h.label,
            };
            (source, h.enabled)
        })
        .collect()
}

/// Persist the platform source handles in `entries` (folder entries are
/// skipped: they persist through [`save_sources_enabled`]), replacing the saved
/// set. A refreshed token is saved the same way.
#[allow(dead_code)] // the call site comes with the mobile heads
pub fn save_source_handles(entries: &[(SourceRef, bool)]) {
    let mut cfg = load();
    cfg.source_handles = entries
        .iter()
        .filter_map(|(s, enabled)| match s {
            SourceRef::Handle {
                scheme,
                id,
                token,
                label,
            } => Some(SourceHandle {
                scheme: scheme.clone(),
                id: id.clone(),
                token: token.clone(),
                label: label.clone(),
                enabled: *enabled,
            }),
            SourceRef::Path(_) => None,
        })
        .collect();
    save(&cfg);
}

#[cfg(test)]
#[path = "sources_tests.rs"]
mod tests;
