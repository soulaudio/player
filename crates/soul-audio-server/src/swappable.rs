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
    /// The durable state dir (if any), kept so a rescan stays durable.
    state_dir: Option<PathBuf>,
    /// Allocator for the next version number stamped into a rescanned
    /// snapshot. This is NOT what `IndexPort::version` reports; readers see
    /// the version stamped on the currently loaded snapshot instead, so the
    /// reported version and the served bytes always come from the same
    /// `Arc<CoreIndex>`.
    next_version: AtomicU64,
    /// Serializes `rescan` calls: without it, two concurrent rescans could
    /// complete out of order (regressing the served version), oversubscribe
    /// the scan thread pool, and race on the shared state-dir files. Held
    /// across the whole scan-and-swap, not just the version bump, so rescans
    /// are fully serialized, not merely version-ordered.
    rescan_lock: std::sync::Mutex<()>,
}

impl SwappableIndex {
    /// Stateless initial scan (tests): mints fresh source uids.
    pub fn scan(roots: Vec<PathBuf>) -> anyhow::Result<Self> {
        let core = CoreIndex::scan(roots)?;
        Ok(Self::from_core(core, None))
    }

    /// Durable initial scan (the real server): identities persist under `state_dir`.
    pub fn scan_with_state(roots: Vec<PathBuf>, state_dir: &Path) -> anyhow::Result<Self> {
        let core = CoreIndex::scan_with_state(roots, state_dir)?;
        Ok(Self::from_core(core, Some(state_dir.to_path_buf())))
    }

    /// An empty index that is ready to serve immediately (no tracks yet), to be
    /// filled by a background [`rescan`](Self::rescan). `state_dir` is retained so
    /// that the background rescan stays durable. This lets the server bind and
    /// answer health/ping/admin without blocking on a cold library scan, which on
    /// a large collection can take minutes.
    pub fn empty_with_state(state_dir: &Path) -> anyhow::Result<Self> {
        let core = CoreIndex::scan(Vec::new())?;
        Ok(Self::from_core(core, Some(state_dir.to_path_buf())))
    }

    fn from_core(core: CoreIndex, state_dir: Option<PathBuf>) -> Self {
        Self {
            current: ArcSwap::from_pointee(core),
            state_dir,
            next_version: AtomicU64::new(1),
            rescan_lock: std::sync::Mutex::new(()),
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

    /// The current catalog snapshot as an owned `Arc`, for the admin library
    /// query endpoints: they need `CoreIndex`'s richer read surface than
    /// `IndexPort` exposes and move it into a blocking task. A concurrent rescan
    /// swaps in a new snapshot; the one returned here stays valid until dropped.
    #[must_use]
    pub fn snapshot(&self) -> Arc<CoreIndex> {
        self.current.load_full()
    }

    /// Rebuild the catalog from the roots source `roots` and atomically swap
    /// it in, returning the new version. Durable when this index was created
    /// with a state dir. Readers in flight keep serving the prior snapshot
    /// until they drop it.
    ///
    /// Serialized by `rescan_lock`, acquired FIRST, before `roots` is read:
    /// two concurrent calls run one after the other rather than racing, so
    /// the version allocated and the snapshot stored always stay in the same
    /// (monotonic) order, AND each call reads the authoritative roots list
    /// only once it holds the lock, so a roots mutation that lands between
    /// two rescans is never lost to a stale, smaller list captured before the
    /// mutation. A poisoned lock (a prior rescan panicked mid-scan) is
    /// recovered via `into_inner`, the guarded unit means a panic just leaves
    /// the last good snapshot in place, there is no partial state to clean up.
    pub fn rescan(&self, roots: &dyn crate::roots::RootsPort) -> anyhow::Result<IndexVersion> {
        let _guard = self
            .rescan_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let roots = roots.list();
        let next = self.next_version.fetch_add(1, Ordering::SeqCst) + 1;
        let fresh = match &self.state_dir {
            Some(dir) => CoreIndex::scan_with_state(roots, dir)?,
            None => CoreIndex::scan(roots)?,
        };
        fresh.stamp_version(next);
        self.current.store(Arc::new(fresh));
        Ok(IndexVersion(next))
    }
}

impl Rescan for SwappableIndex {
    fn rescan(&self, roots: &dyn crate::roots::RootsPort) -> anyhow::Result<IndexVersion> {
        SwappableIndex::rescan(self, roots)
    }
}

impl IndexPort for SwappableIndex {
    fn version(&self) -> IndexVersion {
        // Each call loads its own snapshot: the version this returns is
        // always the one stamped on SOME snapshot that was current at some
        // point, but a caller that reads `version()` and `index_bytes()` as
        // two separate calls can still observe a rescan land in between and
        // get a mismatched pair. Callers that need the two to agree MUST use
        // `bytes_and_version`, which loads a single snapshot for both.
        self.current.load().version()
    }

    fn index_bytes(&self) -> anyhow::Result<Vec<u8>> {
        self.current.load().index_bytes()
    }

    fn locate(&self, track_id: u32) -> Option<PathBuf> {
        self.current.load().locate(track_id)
    }

    fn lyrics_for(&self, track_id: u32) -> Option<soul_player_backend::lyrics_dto::LyricsDto> {
        self.current.load().lyrics_for(track_id)
    }

    fn bytes_and_version(&self) -> anyhow::Result<(Vec<u8>, IndexVersion)> {
        // ONE load: the bytes and the version always come from the same
        // `Arc<CoreIndex>`, so they can never disagree even if a rescan
        // swaps `current` concurrently with this call.
        let snapshot = self.current.load();
        Ok((snapshot.index_bytes()?, snapshot.version()))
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

    /// A [`crate::roots::RootsPort`] over a fixed roots list, for rescan tests
    /// that only need `rescan` to read back a known set, not exercise a real
    /// mutation (unlike the library-layer `MutFakeRoots`).
    struct FixedRoots(Vec<PathBuf>);
    impl crate::roots::RootsPort for FixedRoots {
        fn list(&self) -> Vec<PathBuf> {
            self.0.clone()
        }
        fn add(&self, _root: PathBuf) -> anyhow::Result<bool> {
            unreachable!("these tests never add a root")
        }
        fn remove(&self, _root: &Path) -> anyhow::Result<bool> {
            unreachable!("these tests never remove a root")
        }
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

        let v1 = idx
            .rescan(&FixedRoots(vec![testdata_dir()]))
            .expect("first rescan");
        assert!(v1.0 > v0.0, "rescan must bump the version");
        assert_eq!(
            idx.version(),
            v1,
            "version() must match what the first rescan returned"
        );

        let v2 = idx
            .rescan(&FixedRoots(vec![testdata_dir()]))
            .expect("second rescan");
        assert!(v2.0 > v1.0, "a second rescan must bump the version again");
        assert_eq!(
            idx.version(),
            v2,
            "version() must match what the second rescan returned"
        );
    }

    /// Two sequential rescans must assign strictly increasing versions in
    /// order (2 then 3, versions start at 1), and `version()` must track
    /// each one. Also exercises `rescan_lock`: a sequential caller must see
    /// the exact same deterministic numbering it would without the lock,
    /// the lock only serializes concurrent callers, it must not perturb
    /// ordering for a caller that was never contending.
    #[test]
    fn sequential_rescans_yield_strictly_increasing_versions() {
        let idx = SwappableIndex::scan(vec![testdata_dir()]).expect("initial scan");

        let v1 = idx
            .rescan(&FixedRoots(vec![testdata_dir()]))
            .expect("first rescan");
        assert_eq!(v1, IndexVersion(2));
        assert_eq!(idx.version(), v1);

        let v2 = idx
            .rescan(&FixedRoots(vec![testdata_dir()]))
            .expect("second rescan");
        assert_eq!(v2, IndexVersion(3));
        assert_eq!(idx.version(), v2);
    }

    /// After a rescan, `bytes_and_version` must report the version the
    /// rescan itself returned, paired with that same snapshot's bytes, the
    /// override must actually be wired up and reading the post-swap
    /// snapshot, not some stale state left over from before the swap.
    #[test]
    fn bytes_and_version_after_rescan_matches_the_new_snapshot() {
        let idx = SwappableIndex::scan(vec![testdata_dir()]).expect("initial scan");

        let bumped = idx
            .rescan(&FixedRoots(vec![testdata_dir()]))
            .expect("rescan");
        let (bytes, version) = idx.bytes_and_version().expect("bytes_and_version");

        assert_eq!(
            version, bumped,
            "bytes_and_version must report the just-rescanned version"
        );
        assert_eq!(
            bytes,
            idx.index_bytes().expect("index_bytes"),
            "bytes_and_version's bytes must match the current snapshot's index_bytes"
        );
    }
}
