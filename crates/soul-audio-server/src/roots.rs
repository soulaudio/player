//! Managed, durable library-roots store: the authoritative list of root
//! directories the server scans. Seeded from `config.roots` on first run,
//! then mutated by the `roots-add`/`roots-remove` admin commands. A JSON file
//! with atomic temp+rename persistence, mirroring the user store.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The command-layer view of the managed roots list.
pub trait RootsPort: Send + Sync {
    /// The current authoritative roots, in order.
    fn list(&self) -> Vec<PathBuf>;
    /// Add `root`; `Ok(false)` if it was already present (case-insensitive on Windows).
    fn add(&self, root: PathBuf) -> Result<bool>;
    /// Remove `root`; `Ok(false)` if it was not present.
    fn remove(&self, root: &Path) -> Result<bool>;
}

#[derive(Default, Serialize, Deserialize)]
struct RootsState {
    roots: Vec<PathBuf>,
}

/// Flat-file authoritative roots store.
pub struct RootsStore {
    path: PathBuf,
    state: Mutex<RootsState>,
}

/// Whether two root paths denote the same root. Delegates to
/// [`crate::index::normalized_root`] (the scanner's own component-wise root
/// identity, case-folded on Windows), so the store's dedupe/remove always
/// agrees with which roots `source_uid_of` treats as one and the same, e.g.
/// `E:/Music` and `E:\Music` compare equal, not just a case-insensitive
/// string compare.
fn same_root(a: &Path, b: &Path) -> bool {
    crate::index::normalized_root(a) == crate::index::normalized_root(b)
}

impl RootsStore {
    /// Open the store at `path`. If the file is absent, seed it from `seed`
    /// (the config roots) and persist once, so the config list becomes the
    /// initial authoritative set exactly once and later edits are preserved.
    pub fn open(path: &Path, seed: &[PathBuf]) -> Result<Self> {
        let existed = path.exists();
        let state = if existed {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading roots store {}", path.display()))?;
            serde_json::from_str(&text)
                .with_context(|| format!("parsing roots store {}", path.display()))?
        } else {
            RootsState {
                roots: seed.to_vec(),
            }
        };
        let store = Self {
            path: path.to_path_buf(),
            state: Mutex::new(state),
        };
        if !existed {
            let guard = store.lock()?;
            store.persist(&guard)?;
        }
        Ok(store)
    }

    fn lock(&self) -> Result<MutexGuard<'_, RootsState>> {
        self.state
            .lock()
            .map_err(|_| anyhow::anyhow!("roots store lock poisoned"))
    }

    fn persist(&self, state: &RootsState) -> Result<()> {
        let json = serde_json::to_string_pretty(state).context("serializing roots store")?;
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, json).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("finalizing roots store {}", self.path.display()))?;
        Ok(())
    }
}

impl RootsPort for RootsStore {
    fn list(&self) -> Vec<PathBuf> {
        self.lock().map(|s| s.roots.clone()).unwrap_or_default()
    }

    fn add(&self, root: PathBuf) -> Result<bool> {
        let mut state = self.lock()?;
        if state.roots.iter().any(|r| same_root(r, &root)) {
            return Ok(false);
        }
        state.roots.push(root);
        self.persist(&state)?;
        Ok(true)
    }

    fn remove(&self, root: &Path) -> Result<bool> {
        let mut state = self.lock()?;
        let before = state.roots.len();
        state.roots.retain(|r| !same_root(r, root));
        let removed = state.roots.len() != before;
        if removed {
            self.persist(&state)?;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_from_config_only_on_first_open_then_persists_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roots.json");
        let seed = vec![PathBuf::from("/music/a")];

        let store = RootsStore::open(&path, &seed).unwrap();
        assert_eq!(store.list(), seed);
        assert!(store.add(PathBuf::from("/music/b")).unwrap());
        assert!(
            !store.add(PathBuf::from("/music/a")).unwrap(),
            "dup is a no-op"
        );

        // Reopen with a DIFFERENT seed: the persisted set wins, seed ignored.
        drop(store);
        let reopened = RootsStore::open(&path, &[PathBuf::from("/ignored")]).unwrap();
        assert_eq!(
            reopened.list(),
            vec![PathBuf::from("/music/a"), PathBuf::from("/music/b")]
        );
        assert!(reopened.remove(Path::new("/music/a")).unwrap());
        assert!(!reopened.remove(Path::new("/music/a")).unwrap());
        assert_eq!(reopened.list(), vec![PathBuf::from("/music/b")]);
    }
}
