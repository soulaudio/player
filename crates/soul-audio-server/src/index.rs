//! `CoreIndex`: the [`IndexPort`] adapter over the backend [`Library`] scanner.
//!
//! Reuses `soul-player-backend::Library`, which itself reuses the shared
//! `soul-audio-import`/`soul-audio-index` scan + bake pipeline, the SAME code
//! the desktop app's library scan runs, instead of reimplementing any file
//! walking or tag reading here. This module only adds: capturing the per-root
//! baked `.soulidx` bytes so they can be shipped to a remote client, and a
//! trivial framing format to bundle several of them into one blob.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use soul_player_backend::{
    AlbumEntry, CoverChoice, Identity, IncrementalBuild, IndexBlob, Library, Metadata,
    SCAN_CACHE_VERSION, ScanCache, ScanStatePersister, SideFileLocation, SideImage, SideLookup,
    TrackView, journal, load_covers,
};

use crate::domain::IndexVersion;
use crate::domain::ports::IndexPort;

/// [`IndexPort`] over the backend [`Library`]: scans a set of root folders
/// with the shared importer, keeps the aggregated library plus each root's
/// baked `.soulidx` bytes (so [`index_bytes`](IndexPort::index_bytes) can hand
/// a client the exact bytes it needs to rebuild the same catalog), and tracks
/// a version counter bumped on rescan.
pub struct CoreIndex {
    library: Library,
    /// Baked `.soulidx` bytes, one per root, parallel to `roots`, the
    /// payload framed by [`index_bytes`](IndexPort::index_bytes). Each is a
    /// shared [`IndexBlob`] carried straight out of the scan, never deep-copied.
    source_bytes: Vec<IndexBlob>,
    /// The watched roots, parallel to [`source_uids`](Self::source_uids).
    roots: Vec<PathBuf>,
    /// Each root's random `source_uid` (parallel to `roots`), the stable library
    /// id a client addresses side files + thumbnails by.
    source_uids: Vec<u64>,
    /// Per-source, per-local-album cover candidates (from `RootScan::covers`),
    /// indexed `[source][local_album]`: the source for a `cover`-slot thumbnail.
    covers: Vec<Vec<Vec<CoverChoice>>>,
    /// `(source_uid, album_uid)` → the album's location, built once per scan so a
    /// side/thumb request resolves a stable uid to the volatile `AlbumId` without
    /// rescanning the album space (user decision D7).
    albums: HashMap<(u64, u32), AlbumEntry>,
    /// The durable state directory this index persisted its identity under and
    /// keeps its thumbnail cache in; `None` for a stateless cold scan (the
    /// legacy [`scan`](Self::scan), kept for tests).
    state_dir: Option<PathBuf>,
    version: AtomicU64,
    /// Memoized materialized [`TrackView`]s. This index is immutable once
    /// assembled (a rescan builds a brand-new `CoreIndex` and swaps it in), so
    /// the full track list is built at most once and every query endpoint then
    /// borrows it instead of rebuilding (and re-interning) the whole catalog
    /// per request. Runtime-only; not part of the serialized index.
    views_cache: OnceLock<Vec<TrackView>>,
    /// Memoized reverse map (indexed track path -> id) for the folder browser's
    /// file cross-link. Same immutability argument as `views_cache`: built once
    /// (one `locate` per track) instead of per folder listing.
    path_ids_cache: OnceLock<HashMap<PathBuf, u32>>,
}

impl CoreIndex {
    /// Scan `roots` with the shared library scanner and capture the baked
    /// per-root bytes alongside it.
    ///
    /// Uses [`Library::scan_many_incremental`] with cold (empty) priors
    /// rather than [`Library::scan_many`]: functionally both perform a full
    /// scan, but only the incremental entry point hands back the baked bytes
    /// per root (`scan_many` keeps only a reader built from them, discarding
    /// the bytes), exactly the payload `index_bytes` needs to serve a
    /// client. Version starts at 1.
    ///
    /// This is the **stateless** entry point: it mints a fresh `source_uid` per
    /// root every call, so it is kept only for tests and callers that do not
    /// need identity to survive a restart. A real server uses
    /// [`scan_with_state`](Self::scan_with_state) so its library identity is
    /// durable (a client's remote playlist refs stay valid across restarts).
    pub fn scan(roots: Vec<PathBuf>) -> anyhow::Result<Self> {
        let priors = vec![ScanCache::default(); roots.len()];
        let build = run_scan(&roots, &priors)?;
        Ok(Self::assemble(build, roots, None))
    }

    /// Scan `roots`, persisting each root's library [`Identity`] durably under
    /// `state_dir` **before** keeping its bake, so the `source_uid` and uids are
    /// **stable across restarts** (the companion to the desktop app's durable
    /// identity): a prior identity under `state_dir` is loaded as the scan's
    /// prior, so core reuses the same `source_uid` instead of minting a new
    /// library namespace. The move journal is truncated only **after** the
    /// identity is on disk. The re-extractable metadata half is persisted
    /// best-effort (a lost write only re-reads files next boot).
    ///
    /// A persist failure at boot is fatal (returns `Err`): the server would
    /// otherwise serve uids that are not durable, which a crash could re-mint.
    pub fn scan_with_state(roots: Vec<PathBuf>, state_dir: &Path) -> anyhow::Result<Self> {
        let persister = ServerScanState::new(state_dir);
        let priors: Vec<ScanCache> = roots
            .iter()
            .map(|r| persister.load_prior(r).unwrap_or_default())
            .collect();
        let build = run_scan(&roots, &priors)?;
        // Persist each rescanned root's identity BEFORE keeping its bake; only
        // then truncate its move journal. A persist failure fails the boot.
        for rs in &build.roots {
            persister
                .persist_identity(&rs.root, rs.cache.identity())
                .with_context(|| {
                    format!("persisting library identity for {}", rs.root.display())
                })?;
            persister.persist_metadata(&rs.root, rs.cache.metadata());
            if let Err(e) = journal::truncate(&rs.root, &rs.journal_mark) {
                tracing::warn!(root = %rs.root.display(), "move-journal truncate failed: {e}");
            }
        }
        Ok(Self::assemble(build, roots, Some(state_dir.to_path_buf())))
    }

    /// Build a [`CoreIndex`] from a finished scan: capture the baked bytes, the
    /// per-source identities, the per-album cover candidates, and the
    /// `(source_uid, album_uid)` → album map. Version starts at 1.
    fn assemble(build: IncrementalBuild, roots: Vec<PathBuf>, state_dir: Option<PathBuf>) -> Self {
        let IncrementalBuild {
            library,
            bytes,
            roots: root_scans,
            ..
        } = build;
        let source_uids = library.source_uids().to_vec();
        let covers = root_scans.into_iter().map(|r| r.covers).collect();
        let albums = library
            .album_entries()
            .into_iter()
            .map(|e| ((e.source_uid, e.album_uid), e))
            .collect();
        Self {
            library,
            source_bytes: bytes,
            roots,
            source_uids,
            covers,
            albums,
            state_dir,
            version: AtomicU64::new(1),
            views_cache: OnceLock::new(),
            path_ids_cache: OnceLock::new(),
        }
    }

    /// The `source_uid` minted for library root `root` (matched case-insensitively
    /// on Windows, where the filesystem is), or `None` when `root` is not one of
    /// this index's roots.
    #[must_use]
    pub fn source_uid_of(&self, root: &Path) -> Option<u64> {
        let want = normalized_root(root);
        self.roots
            .iter()
            .position(|r| normalized_root(r) == want)
            .map(|i| self.source_uids[i])
    }

    /// Every album's `(source_uid, album_uid)` address, for a client (or a test)
    /// that wants to enumerate the side-file/thumbnail targets the index serves.
    #[must_use]
    pub fn album_refs(&self) -> Vec<(u64, u32)> {
        self.albums.keys().copied().collect()
    }

    /// Every track in the current catalog as a [`TrackView`], for the admin
    /// library browser's search/inspect/browse endpoints. Memoized: the full
    /// list is materialized once (one allocation per distinct interned string,
    /// not one per track) and every later call borrows the cached slice, since
    /// this index never changes after assembly. Read-only; no filesystem access.
    #[must_use]
    pub fn track_views(&self) -> &[TrackView] {
        self.views_cache.get_or_init(|| self.library.views())
    }

    /// Reverse map from each indexed track's on-disk path to its id, for the
    /// folder browser's file cross-link. Memoized (one `locate` per track, built
    /// once) rather than rebuilt on every folder listing; the map is keyed by the
    /// scanner's stored path so a root-derived listing path lines up without a
    /// per-file canonicalize. Read-only.
    #[must_use]
    pub fn path_ids(&self) -> &HashMap<PathBuf, u32> {
        self.path_ids_cache.get_or_init(|| {
            self.track_views()
                .iter()
                .filter_map(|t| self.locate(t.id).map(|p| (p, t.id)))
                .collect()
        })
    }

    /// Resolve side file `n` of album `(source_uid, album_uid)` for serving.
    #[must_use]
    pub fn side_file(&self, source_uid: u64, album_uid: u32, n: u32) -> SideServe {
        let Some(entry) = self.albums.get(&(source_uid, album_uid)) else {
            return SideServe::NotFound;
        };
        match self.library.side_file_at(entry.album_id, n) {
            SideLookup::Found(loc) => SideServe::Found {
                content_type: loc.content_type,
                etag: side_etag(&loc),
                path: loc.path,
            },
            SideLookup::Unknown => SideServe::NotFound,
            SideLookup::Escape => SideServe::PathEscape,
        }
    }

    /// Resolve the thumbnail source for `(source_uid, album_uid)` at `slot`: a
    /// side-file image to decode, or the album's chosen cover bytes.
    #[must_use]
    pub fn thumb(&self, source_uid: u64, album_uid: u32, slot: ThumbSlot) -> ThumbSource {
        let Some(entry) = self.albums.get(&(source_uid, album_uid)) else {
            return ThumbSource::NotFound;
        };
        match slot {
            ThumbSlot::Side(n) => match self.library.side_file_at(entry.album_id, n) {
                SideLookup::Found(loc) => match loc.image {
                    SideImage::Raster => ThumbSource::Image {
                        etag: side_etag(&loc),
                        path: loc.path,
                    },
                    SideImage::Unsupported => ThumbSource::Unsupported,
                    SideImage::NotImage => ThumbSource::NotFound,
                },
                _ => ThumbSource::NotFound,
            },
            ThumbSlot::Cover => {
                // Hand back the cover CANDIDATES without reading any bytes: the
                // bytes are loaded (bounded, off the async worker, under the decode
                // semaphore) only on a cache miss, so a cover file is never read
                // into memory on the request path unless it is actually decoded.
                // The cover changes only when the index is rebuilt, so the index
                // version keys its (disk-cached) thumbnail.
                match self
                    .covers
                    .get(entry.source)
                    .and_then(|per_album| per_album.get(entry.local_album))
                {
                    Some(cands) if !cands.is_empty() => ThumbSource::Cover {
                        etag: format!("\"cover-v{}\"", self.version.load(Ordering::SeqCst)),
                        candidates: cands.clone(),
                    },
                    _ => ThumbSource::NotFound,
                }
            }
        }
    }

    /// The thumbnail disk-cache directory (`<state_dir>/thumbs`), or `None` for a
    /// stateless index (thumbnails are then re-decoded each request).
    #[must_use]
    pub fn thumb_cache_dir(&self) -> Option<PathBuf> {
        self.state_dir.as_ref().map(|d| d.join("thumbs"))
    }

    /// Stamp this index's internal version (used in the cover-thumbnail ETag)
    /// so a rescanned snapshot's cached thumbnails invalidate. Called by
    /// `SwappableIndex` when it swaps a fresh scan in.
    pub fn stamp_version(&self, version: u64) {
        self.version.store(version, Ordering::SeqCst);
    }
}

/// Which thumbnail an album addresses: a side-file image by index, or the
/// album's chosen cover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbSlot {
    /// The album's chosen cover (from `ScanOutcome::covers`).
    Cover,
    /// Side file `n` (must be a raster image).
    Side(u32),
}

/// The outcome of resolving a side file for serving ([`CoreIndex::side_file`]).
pub enum SideServe {
    /// A readable side file under the source root.
    Found {
        /// Its absolute on-disk path.
        path: PathBuf,
        /// The wire `Content-Type`.
        content_type: &'static str,
        /// The `ETag` value (quoted): the content key, else `<size>-<mtime>`.
        etag: String,
    },
    /// Unknown source/album/n, or the file is gone → `404`.
    NotFound,
    /// The resolved path escaped the source root → `404` (warn-logged).
    PathEscape,
}

/// The outcome of resolving a thumbnail source ([`CoreIndex::thumb`]).
pub enum ThumbSource {
    /// A side-file image to decode from disk.
    Image {
        /// Its absolute on-disk path.
        path: PathBuf,
        /// The `ETag` value (quoted), from the side file's content key / stamp.
        etag: String,
    },
    /// The album's chosen cover, as its (unread) candidate list; the first
    /// readable candidate within the size bound is loaded + decoded on demand
    /// (see [`load_cover_bounded`]).
    Cover {
        /// The cover candidates, best first (image files and/or an embedded picture).
        candidates: Vec<CoverChoice>,
        /// The `ETag` value (quoted), keyed on the index version.
        etag: String,
    },
    /// An image whose container the thumbnailer does not decode → `415`.
    Unsupported,
    /// Unknown source/album/slot, a non-image side file, or no cover → `404`.
    NotFound,
}

/// Load the first readable cover candidate whose bytes fit within `max_bytes`,
/// or `None`. A file candidate is `stat`-ed before it is read (an over-size file
/// is skipped, never read into memory); an embedded-picture candidate is
/// extracted by the importer (which reads only the tag's picture block) and then
/// length-checked. Runs on the blocking pool (it does file I/O), bounded by the
/// decode semaphore at the call site.
#[must_use]
pub fn load_cover_bounded(candidates: &[CoverChoice], max_bytes: u64) -> Option<Vec<u8>> {
    for choice in candidates {
        match choice {
            CoverChoice::File(path) => {
                // stat-before-read: skip an over-size cover without reading it.
                if std::fs::metadata(path).is_ok_and(|m| m.len() <= max_bytes)
                    && let Ok(bytes) = read_bounded(path, max_bytes)
                {
                    return Some(bytes);
                }
            }
            // The importer extracts only the embedded PICTURE block, not the whole
            // audio file; cap the result defensively all the same.
            CoverChoice::Embedded(_) => {
                let one = vec![choice.clone()];
                if let Some(bytes) = load_covers(std::slice::from_ref(&one))
                    .into_iter()
                    .next()
                    .flatten()
                    && bytes.len() as u64 <= max_bytes
                {
                    return Some(bytes);
                }
            }
        }
    }
    None
}

/// Read at most `max_bytes` of `path` into memory; an `Err` if the file cannot
/// be opened or exceeds the cap (a TOCTOU grow after the `stat`). Never buffers
/// more than the cap.
fn read_bounded(path: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    // `take(max + 1)`: if the reader yields more than `max`, the file grew past
    // the cap since the `stat`, so reject it rather than buffer it.
    file.take(max_bytes + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds the thumbnail input size limit",
        ));
    }
    Ok(buf)
}

/// The `ETag` value (quoted) for a side file: its content key when computed,
/// else a `<size>-<mtime_s>` stamp.
fn side_etag(loc: &SideFileLocation) -> String {
    if loc.content_key != 0 {
        format!("\"{:016x}\"", loc.content_key)
    } else {
        format!("\"{}-{}\"", loc.size, loc.mtime_s)
    }
}

/// Run the shared library scan over `roots` with the given `priors` (one per
/// root, an empty [`ScanCache`] for a cold root). The server has no playback
/// actor, so it bakes without loudness.
fn run_scan(roots: &[PathBuf], priors: &[ScanCache]) -> anyhow::Result<IncrementalBuild> {
    let cores = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4);
    // Scan with at most three quarters of the cores (and always leave at least
    // one free) so the HTTP runtime stays responsive while a scan runs: the
    // initial scan is in the background and an admin rescan runs on a live server,
    // and a scan that pins every core starves request serving (health, ping,
    // streaming) until it finishes, which defeats binding before the scan.
    let threads = (cores * 3 / 4).max(1);
    let target = AtomicUsize::new(threads);
    let no_loudness = HashMap::new();
    Library::scan_many_incremental(roots, priors, threads, &target, &mut |_| {}, &no_loudness)
        .context("scanning configured roots")
}

// ---------------------------------------------------------------------------
// Durable per-root scan state (server side of the v9 identity persistence seam)
//
// Layout under `<state_dir>/scan/`:
//   roots.toml          { "<root path>" = { key, source_uid } }
//   <key>.identity      `Identity::encode()` bytes (durable: fsync'd)
//   <key>.metadata      postcard `{ version, Metadata }` (best-effort)
//
// This mirrors the desktop app's `config::FileScanState` (the two halves are
// versioned and persisted separately; identity durably and before the bake is
// kept, metadata best-effort), minus retirement: a rescan re-scans whatever
// root set is current in the managed roots store at the time, which can have
// changed (via roots-add/roots-remove) since the server started or since the
// prior rescan, not a fixed set frozen at boot.
// ---------------------------------------------------------------------------

/// The server's filesystem-backed [`ScanStatePersister`]: persists each library
/// root's durable [`Identity`] and disposable [`Metadata`] under `<state_dir>/scan/`.
struct ServerScanState {
    /// The `<state_dir>/scan` directory the side files live under.
    scan_dir: PathBuf,
    /// Serializes the `roots.toml` read-modify-write (defensive: scans are
    /// sequential at boot today, but keeps a future concurrent rescan safe).
    roots_lock: std::sync::Mutex<()>,
}

impl ServerScanState {
    fn new(state_dir: &Path) -> Self {
        Self {
            scan_dir: state_dir.join("scan"),
            roots_lock: std::sync::Mutex::new(()),
        }
    }

    fn roots_toml(&self) -> PathBuf {
        self.scan_dir.join("roots.toml")
    }
    fn identity_path(&self, key: &str) -> PathBuf {
        self.scan_dir.join(format!("{key}.identity"))
    }
    fn metadata_path(&self, key: &str) -> PathBuf {
        self.scan_dir.join(format!("{key}.metadata"))
    }

    /// Record (or refresh) `root`'s `roots.toml` entry, best-effort, serialized
    /// so a concurrent update is never lost.
    fn upsert_root(&self, root: &Path, key: &str, source_uid: u64) {
        let _guard = self.roots_lock.lock().expect("roots lock poisoned");
        let mut map = read_roots(&self.roots_toml());
        map.insert(
            root.to_string_lossy().into_owned(),
            RootEntry {
                key: key.to_owned(),
                source_uid: format!("{source_uid:016x}"),
            },
        );
        write_roots(&self.roots_toml(), &map);
    }
}

impl ScanStatePersister for ServerScanState {
    fn persist_identity(&self, root: &Path, identity: &Identity) -> std::io::Result<()> {
        let encoded = identity.encode();
        let key = root_key(root);
        let path = self.identity_path(&key);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        durable_write(&path, &encoded)?;
        self.upsert_root(root, &key, identity.source_uid());
        Ok(())
    }

    fn persist_metadata(&self, root: &Path, metadata: &Metadata) {
        let key = root_key(root);
        let path = self.metadata_path(&key);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let payload = PersistedMetadata {
            version: SCAN_CACHE_VERSION,
            metadata: metadata.clone(),
        };
        if let Ok(bytes) = postcard::to_allocvec(&payload) {
            let _ = atomic_write(&path, &bytes);
        }
    }

    fn load_prior(&self, root: &Path) -> Option<ScanCache> {
        let key = root_key(root);
        let identity = decode_identity_or_quarantine(&self.identity_path(&key))?;
        let metadata = load_metadata(&self.metadata_path(&key));
        Some(ScanCache::from_parts(identity, metadata))
    }

    fn recorded_source_uid(&self, root: &Path) -> Option<u64> {
        let entry = read_roots(&self.roots_toml()).remove(&root.to_string_lossy().into_owned())?;
        u64::from_str_radix(&entry.source_uid, 16).ok()
    }
}

/// One `roots.toml` entry: the per-root file `key` plus the library `source_uid`
/// (16-hex, because a random `u64` exceeds TOML's i64 integer range).
#[derive(Serialize, Deserialize, Clone)]
struct RootEntry {
    key: String,
    source_uid: String,
}

/// The on-disk metadata side file: the re-extractable [`Metadata`] half plus the
/// [`SCAN_CACHE_VERSION`] it was written with. A load whose stored version
/// differs discards just the metadata (a re-read), never the identity.
#[derive(Serialize, Deserialize)]
struct PersistedMetadata {
    version: u32,
    metadata: Metadata,
}

/// FNV-1a (64-bit) over bytes, the stable hash behind a per-root file `key`.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// A root's canonical string form for hashing/matching: components joined with
/// `/`, ASCII case-folded on Windows (whose filesystem is case-insensitive), so
/// `E:/Lib` and `e:/lib` resolve to the same `key` and the same `source_uid`.
/// Also the scanner's notion of "same root" in general (component-wise, not a
/// raw string compare), reused by [`crate::roots`] so its store dedupe/remove
/// agrees with this index.
pub(crate) fn normalized_root(root: &Path) -> String {
    let mut s = String::new();
    for (i, c) in root.components().enumerate() {
        if i > 0 {
            s.push('/');
        }
        let part = c.as_os_str().to_string_lossy();
        if cfg!(windows) {
            s.push_str(&part.to_ascii_lowercase());
        } else {
            s.push_str(&part);
        }
    }
    s
}

/// The per-root file stem: a 16-hex FNV-1a of the [`normalized_root`], short and
/// filesystem-safe (a raw path is not a legal file name).
fn root_key(root: &Path) -> String {
    format!("{:016x}", fnv1a64(normalized_root(root).as_bytes()))
}

/// Read `roots.toml` into its root-path → entry map (empty if missing/malformed).
fn read_roots(path: &Path) -> std::collections::BTreeMap<String, RootEntry> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

/// Write the `roots.toml` map (best-effort, atomic), creating `scan/` as needed.
fn write_roots(path: &Path, map: &std::collections::BTreeMap<String, RootEntry>) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(body) = toml::to_string(map) {
        let _ = atomic_write(path, body.as_bytes());
    }
}

/// Decode an identity file, or quarantine it and return `None`. A file that does
/// not decode (corrupt, or written by a newer build) is renamed aside
/// (`<name>.corrupt-<unix-seconds>`) and the root is treated as gone (a cold
/// scan that mints a fresh namespace), so stale bytes can never be read as live
/// uids.
fn decode_identity_or_quarantine(path: &Path) -> Option<Identity> {
    let bytes = std::fs::read(path).ok()?;
    match Identity::decode(&bytes) {
        Ok(id) => Some(id),
        Err(e) => {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let mut dest = path.as_os_str().to_owned();
            dest.push(format!(".corrupt-{ts}"));
            let _ = std::fs::rename(path, PathBuf::from(dest));
            tracing::warn!(
                ?path,
                "library identity could not be decoded ({e}); quarantined"
            );
            None
        }
    }
}

/// Load a root's metadata side file, version-checked. A missing/unreadable/
/// malformed file, or one written with a different [`SCAN_CACHE_VERSION`], yields
/// [`Metadata::default`] (a re-read): the metadata is disposable.
fn load_metadata(path: &Path) -> Metadata {
    let Ok(bytes) = std::fs::read(path) else {
        return Metadata::default();
    };
    match postcard::from_bytes::<PersistedMetadata>(&bytes) {
        Ok(p) if p.version == SCAN_CACHE_VERSION => p.metadata,
        _ => Metadata::default(),
    }
}

/// Best-effort atomic write: into a `<file>.tmp` sibling, then renamed over the
/// target, so a reader never sees a torn file. For the disposable metadata and
/// `roots.toml` (the identity uses the stronger [`durable_write`]).
fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Durable write of the one piece of state that must never be lost once a bake
/// depending on it is kept: the per-root library [`Identity`]. Writes + fsyncs a
/// `<file>.tmp`, renames it over the target, then re-fsyncs the target (and, on
/// unix, the parent directory) so the rename itself is durable. Every step's
/// error is propagated: a failed durability barrier fails the write, and the
/// caller then refuses to keep a bake whose uids might not survive a crash.
fn durable_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    {
        let mut f = std::fs::File::create(&tmp)?;
        if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    // Make the rename (and the bytes) durable. The file is reopened with write
    // access so `FlushFileBuffers` is permitted on Windows.
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .sync_all()?;
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

impl IndexPort for CoreIndex {
    fn version(&self) -> IndexVersion {
        IndexVersion(self.version.load(Ordering::SeqCst))
    }

    fn index_bytes(&self) -> anyhow::Result<Vec<u8>> {
        Ok(frame_index(&self.source_bytes))
    }

    fn locate(&self, track_id: u32) -> Option<PathBuf> {
        self.library.path_of(track_id)
    }

    fn lyrics_for(&self, track_id: u32) -> Option<soul_player_backend::lyrics_dto::LyricsDto> {
        self.library
            .lyrics_for(track_id)
            .as_ref()
            .map(soul_player_backend::lyrics_dto::LyricsDto::from)
    }
}

/// Frame baked `.soulidx` blobs into one bundle: `[u32 LE n][per blob: u32 LE
/// length, that many bytes]`, a trivial concat a client can re-split without
/// depending on this crate (see [`deframe_index`], the reference
/// implementation of the same six lines).
#[must_use]
pub fn frame_index<B: AsRef<[u8]>>(blobs: &[B]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(blobs.len() as u32).to_le_bytes());
    for blob in blobs {
        let blob = blob.as_ref();
        out.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        out.extend_from_slice(blob);
    }
    out
}

/// The inverse of [`frame_index`]: split a framed bundle back into its blobs.
pub fn deframe_index(bytes: &[u8]) -> anyhow::Result<Vec<Vec<u8>>> {
    fn read_u32(bytes: &[u8], pos: &mut usize) -> anyhow::Result<u32> {
        let slice = bytes
            .get(*pos..*pos + 4)
            .context("framed index truncated: expected a u32 length")?;
        *pos += 4;
        Ok(u32::from_le_bytes(
            slice.try_into().expect("slice is 4 bytes"),
        ))
    }

    let mut pos = 0usize;
    let n = read_u32(bytes, &mut pos)? as usize;
    // Reject a hostile or corrupt blob count BEFORE reserving for it: a frame holds
    // at most one blob per 4-byte length prefix, so a count the remaining bytes
    // cannot satisfy would otherwise drive `Vec::with_capacity` to request a
    // multi-gigabyte allocation (which aborts the process). Mirrors the identical
    // guard in `soul_player_host::remote::deframe` (the two share this wire format).
    if n > (bytes.len() - pos) / 4 {
        anyhow::bail!(
            "framed index claims {n} blobs, more than the remaining {} bytes can hold",
            bytes.len() - pos
        );
    }
    let mut blobs = Vec::with_capacity(n);
    for _ in 0..n {
        let len = read_u32(bytes, &mut pos)? as usize;
        let blob = bytes
            .get(pos..pos + len)
            .context("framed index truncated: expected a blob")?
            .to_vec();
        pos += len;
        blobs.push(blob);
    }
    Ok(blobs)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Path to the committed `testdata/` fixtures (relative to this crate's
    /// manifest dir, two levels up to the repo root).
    fn testdata_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata")
    }

    /// The Task 2 carry: the server's library identity must survive a restart.
    /// A second `scan_with_state` over the same `state_dir` reloads the persisted
    /// identity and reuses the SAME `source_uid` instead of minting a new library
    /// namespace (which would break every remote playlist ref against it).
    #[test]
    fn core_index_keeps_its_source_uid_across_a_restart() {
        let state = tempfile::tempdir().unwrap();
        let root0 = testdata_dir();
        let roots = vec![root0.clone()];

        let a = CoreIndex::scan_with_state(roots.clone(), state.path()).expect("first scan");
        let uid1 = a.source_uid_of(&root0).expect("a source_uid for root0");
        assert_ne!(uid1, 0, "a persisted root has a real source_uid");
        drop(a);

        let b = CoreIndex::scan_with_state(roots, state.path()).expect("restart scan");
        assert_eq!(
            b.source_uid_of(&root0),
            Some(uid1),
            "no new library per restart"
        );
    }

    /// `load_cover_bounded` stat-skips an over-size file cover (never reading it
    /// into memory) and returns the first candidate within the byte cap.
    #[test]
    fn load_cover_bounded_stat_skips_an_oversize_file_cover() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.png");
        std::fs::write(&big, vec![0u8; 500]).unwrap();
        let small = dir.path().join("small.png");
        std::fs::write(&small, vec![7u8; 10]).unwrap();
        let cands = vec![CoverChoice::File(big), CoverChoice::File(small)];

        // A 100-byte cap: the 500-byte cover is skipped, the 10-byte one loads.
        assert_eq!(load_cover_bounded(&cands, 100), Some(vec![7u8; 10]));
        // A cap below both: nothing loads.
        assert_eq!(load_cover_bounded(&cands, 5), None);
        // A generous cap loads the first candidate.
        assert_eq!(load_cover_bounded(&cands, 10_000), Some(vec![0u8; 500]));
    }

    #[test]
    fn frame_index_round_trips_on_its_own() {
        let blobs = vec![b"hello".to_vec(), Vec::new(), b"a bit longer blob".to_vec()];

        let framed = frame_index(&blobs);
        let back = deframe_index(&framed).unwrap();

        assert_eq!(back, blobs);
    }

    #[test]
    fn deframe_index_rejects_truncated_bytes() {
        // A length-4 count header claiming one blob, but no blob bytes follow.
        let truncated = 1u32.to_le_bytes().to_vec();
        assert!(deframe_index(&truncated).is_err());
    }

    /// A hostile or corrupt blob-count header must be rejected cleanly (an `Err`),
    /// never fed to `Vec::with_capacity`: a near-`u32::MAX` count would otherwise
    /// reserve ~100 GiB and abort the process.
    #[test]
    fn deframe_index_rejects_an_implausible_blob_count() {
        let hostile = u32::MAX.to_le_bytes().to_vec();
        assert!(deframe_index(&hostile).is_err());
    }

    #[test]
    fn scan_locates_tracks_and_round_trips_through_framed_index_bytes() {
        let root = testdata_dir();
        assert!(
            root.is_dir(),
            "expected testdata fixtures at {}",
            root.display()
        );

        let roots = vec![root.clone()];
        let idx = CoreIndex::scan(roots.clone()).expect("scan should succeed on testdata/");

        assert_ne!(
            idx.version().0,
            0,
            "a fresh index must report a non-zero version"
        );

        let located = idx.locate(0).expect("track 0 should resolve to a path");
        assert!(
            located.starts_with(&root),
            "{} should live under {}",
            located.display(),
            root.display()
        );

        // Reference: scanning the same root directly through the backend.
        let direct = Library::scan_many(&roots).expect("direct scan_many for comparison");
        assert_eq!(direct.len(), idx.library.len());

        // Round-trip: frame -> deframe -> rebuild from bytes -> compare.
        let framed = idx.index_bytes().expect("index_bytes should succeed");
        assert!(
            !framed.is_empty(),
            "a non-empty library bakes non-empty bytes"
        );

        let blobs = deframe_index(&framed).expect("deframe_index should parse what we framed");
        assert_eq!(blobs.len(), roots.len(), "one blob per root");

        let rebuilt =
            Library::from_source_bytes(&roots, blobs.into_iter().map(IndexBlob::from).collect());
        assert_eq!(rebuilt.len(), direct.len(), "len matches the direct scan");
        assert_eq!(
            rebuilt.source_counts(),
            direct.source_counts(),
            "source_counts match the direct scan"
        );
    }
}
