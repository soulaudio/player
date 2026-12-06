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
    /// Allocator for the next version number stamped into a rescanned
    /// snapshot. This is NOT what `IndexPort::version` reports; readers see
    /// the version stamped on the currently loaded snapshot instead, so the
    /// reported version and the served bytes always come from the same
    /// `Arc<CoreIndex>`.
    next_version: AtomicU64,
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
            next_version: AtomicU64::new(1),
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
        let next = self.next_version.fetch_add(1, Ordering::SeqCst) + 1;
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
        // Read the version stamped on the SAME loaded snapshot that
        // `index_bytes` would serve, so a reader's ETag and body can never
        // disagree (no separate post-store version write).
        self.current.load().version()
    }

    fn index_bytes(&self) -> anyhow::Result<Vec<u8>> {
        self.current.load().index_bytes()
    }

    fn locate(&self, track_id: u32) -> Option<PathBuf> {
        self.current.load().locate(track_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Path to the committed `testdata/` fixtures (relative to this crate's
    /// manifest dir, two levels up to the repo root).
    fn testdata_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata")
    }

    /// `version()` must always report the version stamped on the snapshot it
    /// is actually serving: strictly increasing across rescans, and equal to
    /// the value `rescan` itself returned. This is the regression guard for
    /// the ETag/body skew window: version and bytes now come from the same
    /// loaded `Arc<CoreIndex>`, so they can never disagree.
    #[test]
    fn version_tracks_the_served_snapshot_across_rescans() {
        let idx = SwappableIndex::scan(vec![testdata_dir()]).expect("initial scan");
        let v0 = idx.version();

        let v1 = idx.rescan().expect("first rescan");
        assert!(v1.0 > v0.0, "rescan must bump the version");
        assert_eq!(
            idx.version(),
            v1,
            "version() must match what the first rescan returned"
        );

        let v2 = idx.rescan().expect("second rescan");
        assert!(v2.0 > v1.0, "a second rescan must bump the version again");
        assert_eq!(
            idx.version(),
            v2,
            "version() must match what the second rescan returned"
        );
    }
}
