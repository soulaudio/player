//! Library sources as resolvable references: a plain folder path (desktop) or an
//! opaque, persisted platform handle (Android SAF tree URI, MediaStore, iOS
//! bookmark) that a [`SourceResolver`] port turns into a local root path at scan
//! time. The scanner stays path-based; only the durable identity of a handle
//! source follows the handle ([`SourceRef::key`]) instead of the resolved path,
//! so a root path that changes between launches keeps the same `source_uid`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use soul_player_backend::{Identity, Metadata, ScanCache, ScanStatePersister};

/// One configured library source.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SourceRef {
    /// A local folder, scanned as is (desktop).
    Path(PathBuf),
    /// An opaque platform handle, resolved to a local root by a [`SourceResolver`].
    Handle {
        /// The handle kind, e.g. `saf`, `mediastore`, `bookmark`.
        scheme: String,
        /// Stable id minted once when the user picked the source. It never
        /// changes, even when `token` is refreshed, so it carries the identity.
        id: String,
        /// The opaque platform token (a tree URI, bookmark data, ...). May be
        /// replaced by a fresh one on resolve (a stale iOS bookmark).
        token: String,
        /// Display name.
        label: String,
    },
}

impl SourceRef {
    /// The stable key used for dedupe and durable identity. For a path it is
    /// the path itself (so every existing scan-state record keyed by root path
    /// is found unchanged); for a handle it is `soul-source:<scheme>:<id>`,
    /// independent of the token and of whatever root it resolves to.
    #[must_use]
    pub fn key(&self) -> PathBuf {
        match self {
            Self::Path(p) => p.clone(),
            Self::Handle { scheme, id, .. } => PathBuf::from(format!("soul-source:{scheme}:{id}")),
        }
    }

    /// Whether this is a platform handle (not a folder path).
    #[must_use]
    pub fn is_handle(&self) -> bool {
        matches!(self, Self::Handle { .. })
    }

    /// Whether `self` and `other` name the same source: paths compare like
    /// [`same_root`], handles by scheme and id.
    #[must_use]
    pub fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Path(a), Self::Path(b)) => same_root(a, b),
            (Self::Handle { .. }, Self::Handle { .. }) => self.key() == other.key(),
            _ => false,
        }
    }

    /// Whether `dir` addresses this source through the path-based host ops: a
    /// folder by [`same_root`], a handle by its [`key`](Self::key) (the path its
    /// `SourceStatus` lists).
    pub(crate) fn matches_path(&self, dir: &Path) -> bool {
        match self {
            Self::Path(p) => same_root(p, dir),
            Self::Handle { .. } => self.key() == dir,
        }
    }
}

/// A resolved source root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRoot {
    /// The local directory the scanner reads.
    pub root: PathBuf,
    /// A fresh token to persist in place of the old one (a stale iOS bookmark),
    /// or `None` when the token is still good.
    pub refreshed_token: Option<String>,
}

/// The platform port that turns a [`SourceRef`] into a local root. Called on the
/// scan thread (it may block: JNI, bookmark resolution), never from a view.
pub trait SourceResolver: Send + Sync {
    /// Resolve `source` to a readable local root.
    ///
    /// # Errors
    /// When the handle cannot be resolved now (revoked permission, missing
    /// volume). The source then lists as unavailable; other sources still scan.
    fn resolve(&self, source: &SourceRef) -> anyhow::Result<ResolvedRoot>;
    /// Stop using `source` (iOS stops security-scoped access). Default no-op.
    fn release(&self, _source: &SourceRef) {}
}

/// The desktop adapter: a path is its own root; a handle is an error.
#[derive(Debug, Default, Clone, Copy)]
pub struct PathResolver;

impl SourceResolver for PathResolver {
    fn resolve(&self, source: &SourceRef) -> anyhow::Result<ResolvedRoot> {
        match source {
            SourceRef::Path(p) => Ok(ResolvedRoot {
                root: p.clone(),
                refreshed_token: None,
            }),
            SourceRef::Handle { scheme, .. } => {
                anyhow::bail!("no resolver for `{scheme}` sources on this platform")
            }
        }
    }
}

/// One configured source plus whether the user has it enabled. Stored (deduped,
/// in order) so an enabled flag, like an unavailable root, survives re-scans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FolderConfig {
    pub(crate) source: SourceRef,
    pub(crate) enabled: bool,
}

/// `(source, enabled)` pairs deduped in order (the first occurrence wins).
pub(crate) fn dedup_configs<'a>(
    entries: impl IntoIterator<Item = (&'a SourceRef, bool)>,
) -> Vec<FolderConfig> {
    let mut set: Vec<FolderConfig> = Vec::new();
    for (s, enabled) in entries {
        if !set.iter().any(|f| f.source.same(s)) {
            set.push(FolderConfig {
                source: s.clone(),
                enabled,
            });
        }
    }
    set
}

/// Folder `(path, enabled)` pairs as [`SourceRef::Path`] pairs.
pub(crate) fn path_refs(entries: &[(PathBuf, bool)]) -> Vec<(SourceRef, bool)> {
    entries
        .iter()
        .map(|(p, en)| (SourceRef::Path(p.clone()), *en))
        .collect()
}

/// The roots handle sources resolved to. `current` maps a handle key to the root
/// it resolved to in the latest scan; `seen` maps every root a handle ever
/// resolved to (this session) back to its key, so scan state written for an old
/// root still lands on the handle's record.
#[derive(Debug, Default)]
pub(crate) struct HandleRoots {
    current: HashMap<PathBuf, PathBuf>,
    seen: HashMap<PathBuf, PathBuf>,
}

impl HandleRoots {
    /// The root `source` reads from: a path is its own root; a handle is its
    /// latest resolved root, `None` when it did not resolve.
    pub(crate) fn root_of(&self, source: &SourceRef) -> Option<PathBuf> {
        match source {
            SourceRef::Path(p) => Some(p.clone()),
            SourceRef::Handle { .. } => self.current.get(&source.key()).cloned(),
        }
    }

    /// [`root_of`](Self::root_of), only when it is a readable directory now.
    pub(crate) fn reachable(&self, source: &SourceRef) -> Option<PathBuf> {
        self.root_of(source).filter(|r| r.is_dir())
    }

    /// Resolve every handle in `cfg` through `resolver`, recording its root (or
    /// dropping it when it fails, so it lists as unavailable). Returns `cfg` with
    /// any refreshed token applied, and whether one was.
    pub(crate) fn resolve(
        &mut self,
        resolver: &dyn SourceResolver,
        mut cfg: Vec<FolderConfig>,
    ) -> (Vec<FolderConfig>, bool) {
        let mut refreshed = false;
        for f in &mut cfg {
            if matches!(f.source, SourceRef::Path(_)) {
                continue;
            }
            let key = f.source.key();
            match resolver.resolve(&f.source) {
                Ok(r) => {
                    if let (Some(fresh), SourceRef::Handle { token, .. }) =
                        (r.refreshed_token, &mut f.source)
                    {
                        *token = fresh;
                        refreshed = true;
                    }
                    self.seen.insert(r.root.clone(), key.clone());
                    self.current.insert(key, r.root);
                }
                Err(e) => {
                    tracing::warn!(source = ?key, error = %e, "source handle did not resolve");
                    self.current.remove(&key);
                }
            }
        }
        (cfg, refreshed)
    }

    /// A persister that writes each handle root's scan state under the handle's
    /// key (paths pass through unchanged). `cfg` is the configured set: a retired
    /// root whose handle is still configured only moved, so it is not retired.
    pub(crate) fn keyed(
        &self,
        inner: Arc<dyn ScanStatePersister>,
        cfg: &[FolderConfig],
    ) -> Arc<dyn ScanStatePersister> {
        if self.seen.is_empty() {
            return inner;
        }
        let live = cfg
            .iter()
            .filter(|f| matches!(f.source, SourceRef::Handle { .. }))
            .map(|f| f.source.key())
            .collect();
        Arc::new(KeyedPersister {
            inner,
            keys: self.seen.clone(),
            live,
        })
    }
}

/// Apply refreshed tokens from `resolved` to the live configured set.
pub(crate) fn apply_refreshed(folders: &mut [FolderConfig], resolved: &[FolderConfig]) {
    for f in folders {
        if let Some(n) = resolved.iter().find(|n| n.source.same(&f.source)) {
            f.source = n.source.clone();
        }
    }
}

/// See [`HandleRoots::keyed`].
struct KeyedPersister {
    inner: Arc<dyn ScanStatePersister>,
    keys: HashMap<PathBuf, PathBuf>,
    live: HashSet<PathBuf>,
}

impl KeyedPersister {
    fn key<'a>(&'a self, root: &'a Path) -> &'a Path {
        self.keys.get(root).map_or(root, PathBuf::as_path)
    }
}

impl ScanStatePersister for KeyedPersister {
    fn persist_identity(&self, root: &Path, identity: &Identity) -> std::io::Result<()> {
        self.inner.persist_identity(self.key(root), identity)
    }
    fn persist_metadata(&self, root: &Path, metadata: &Metadata) {
        self.inner.persist_metadata(self.key(root), metadata);
    }
    fn retire(&self, root: &Path) {
        let key = self.key(root);
        if !self.live.contains(key) {
            self.inner.retire(key);
        }
    }
    fn load_prior(&self, root: &Path) -> Option<ScanCache> {
        self.inner.load_prior(self.key(root))
    }
    fn recorded_source_uid(&self, root: &Path) -> Option<u64> {
        self.inner.recorded_source_uid(self.key(root))
    }
}

/// Whether two configured roots are the SAME path, compared the way the watcher
/// matches events (`path_under`): component-wise, and case-insensitively on
/// Windows (whose filesystem is). Source dedup / remove / enable must use this
/// rather than raw `PathBuf` equality, or they disagree with the watcher: on
/// Windows `C:\Music` and `C:\music` would otherwise be two sources (same files
/// scanned twice, two slots), and a differently-cased `remove_folder` /
/// `set_folder_enabled` would silently no-op.
fn same_root(a: &Path, b: &Path) -> bool {
    let mut ac = a.components();
    let mut bc = b.components();
    loop {
        match (ac.next(), bc.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) => {
                let same = if cfg!(windows) {
                    x.as_os_str().eq_ignore_ascii_case(y.as_os_str())
                } else {
                    x == y
                };
                if !same {
                    return false;
                }
            }
            _ => return false, // different length → different root
        }
    }
}

#[cfg(test)]
#[path = "source_ref_tests.rs"]
mod tests;
