//! `SwappableIndex`: an [`IndexPort`](crate::domain::ports::IndexPort) whose
//! backing [`CoreIndex`] can be atomically replaced at runtime (rescan/upload),
//! lock-free for readers. Each read loads an `Arc` snapshot; a swap stores a
//! freshly scanned `CoreIndex` and bumps the version.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwap;

use crate::command::Rescan;
use crate::domain::IndexVersion;
use crate::domain::ports::IndexPort;
use crate::index::{CoreIndex, SideServe, ThumbSlot, ThumbSource};

/// An [`IndexPort`] over a runtime-swappable [`CoreIndex`].
pub struct SwappableIndex {
    current: ArcSwap<CoreIndex>,
    /// The library roots, kept so a rescan can re-scan them.
    roots: Vec<PathBuf>,
    /// The durable state dir (if any), kept so a rescan stays durable.
    state_dir: Option<PathBuf>,
    /// Monotonic swap counter; the catalog version clients key caches on.
    version: AtomicU64,
}

impl SwappableIndex {
    /// Stateless initial scan (tests): mints fresh source uids.
    pub fn scan(roots: Vec<PathBuf>) -> anyhow::Result<Self> {
        let core = CoreIndex::scan(roots.clone())?;
        Ok(Self::from_core(core, roots, None))
    }

    /// Durable initial scan (the real server): identities persist under `state_dir`.
    pub fn scan_with_state(roots: Vec<PathBuf>, state_dir: &Path) -> anyhow::Result<Self> {
        let core = CoreIndex::scan_with_state(roots.clone(), state_dir)?;
        Ok(Self::from_core(core, roots, Some(state_dir.to_path_buf())))
    }

    fn from_core(core: CoreIndex, roots: Vec<PathBuf>, state_dir: Option<PathBuf>) -> Self {
        Self {
            current: ArcSwap::from_pointee(core),
            roots,
            state_dir,
            version: AtomicU64::new(1),
        }
    }

    /// Resolve side file `n` of `(source_uid, album_uid)` in the current snapshot.
    #[must_use]
    pub fn side_file(&self, source_uid: u64, album_uid: u32, n: u32) -> SideServe {
        self.current.load().side_file(source_uid, album_uid, n)
    }

    /// Resolve the thumbnail source for `(source_uid, album_uid)` at `slot`.
    #[must_use]
    pub fn thumb(&self, source_uid: u64, album_uid: u32, slot: ThumbSlot) -> ThumbSource {
        self.current.load().thumb(source_uid, album_uid, slot)
    }

    /// The thumbnail disk-cache directory of the current snapshot, if durable.
    #[must_use]
    pub fn thumb_cache_dir(&self) -> Option<PathBuf> {
        self.current.load().thumb_cache_dir()
    }

    /// The `source_uid` minted for library root `root` in the current snapshot,
    /// or `None` when `root` is not one of this index's roots.
    #[must_use]
    pub fn source_uid_of(&self, root: &Path) -> Option<u64> {
        self.current.load().source_uid_of(root)
    }

    /// Every album's `(source_uid, album_uid)` address in the current snapshot.
    #[must_use]
    pub fn album_refs(&self) -> Vec<(u64, u32)> {
        self.current.load().album_refs()
    }

    /// Rebuild the catalog from the configured roots and atomically swap it in,
    /// returning the new version. Durable when this index was created with a
    /// state dir. Readers in flight keep serving the prior snapshot until they
    /// drop it.
    pub fn rescan(&self) -> anyhow::Result<IndexVersion> {
        let fresh = match &self.state_dir {
            Some(dir) => CoreIndex::scan_with_state(self.roots.clone(), dir)?,
            None => CoreIndex::scan(self.roots.clone())?,
        };
        let next = self.version.fetch_add(1, Ordering::SeqCst) + 1;
        fresh.stamp_version(next);
        self.current.store(Arc::new(fresh));
        Ok(IndexVersion(next))
    }
}

impl Rescan for SwappableIndex {
    fn rescan(&self) -> anyhow::Result<IndexVersion> {
        SwappableIndex::rescan(self)
    }
}

impl IndexPort for SwappableIndex {
    fn version(&self) -> IndexVersion {
        IndexVersion(self.version.load(Ordering::SeqCst))
    }

    fn index_bytes(&self) -> anyhow::Result<Vec<u8>> {
        self.current.load().index_bytes()
    }

    fn locate(&self, track_id: u32) -> Option<PathBuf> {
        self.current.load().locate(track_id)
    }
}
