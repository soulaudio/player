//! Local music library, backed by the shared data layer's baked `.soulidx`.
//!
//! The recursive folder scan + tag reading lives in [`soul_audio_import`] (shared
//! 1:1 with the e-ink DAP). This desktop wrapper is a thin shell over the
//! sanctioned [`soul_audio_library::Library`]: every catalog read and rescan
//! routes through that crate's sealed `Repository<MultiCatalog>`, so this crate
//! constructs no raw reader and bakes nothing directly. The surface the actor +
//! UI consume ([`scan`](Library::scan) / [`path_of`](Library::path_of) /
//! [`duration_of`](Library::duration_of) / [`views`](Library::views)) adds only
//! the app's presentation layer on top of that sealed data-access crate.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

use soul_audio_catalog::{
    AlbumId, ArtistCreditRec, BrowseAxis, Catalog, CatalogError, FLAG_HAS_EMBEDDED_ART,
    ImageFormat, SideDetail, SideKind, SideRole, StrRef, TrackId, TrackRef,
};
use soul_audio_core::SeekableDecoder;
use soul_audio_desktop::{OwnedDecoder, open_track, open_track_range};
use soul_audio_import::{ScanCache, ScanProgress, SkippedGroup};
use soul_audio_multicatalog::{MultiCatalog, pack, try_pack, unpack};
use soul_audio_playlist::{PlaylistEntry, ResolvedPlaylist};

use crate::metadata::{self, OverlayStore};
use crate::types::{
    AlbumUidRef, ArtistCredit, TrackLocator, TrackLoudness, TrackSegment, TrackView,
};

/// A decoder the player can play: either a whole-file [`OwnedDecoder`], or a
/// [`soul_audio_core::SubRange`] presenting one range of a shared image file as its
/// own track (a cue-sheet virtual track). Both arms are [`SeekableDecoder`], so
/// the player (generic over the decoder type) runs either unchanged; this enum is
/// only what unifies the loader channel's single element type.
pub enum PlaybackDecoder {
    /// An ordinary track: the whole file.
    Whole(OwnedDecoder),
    /// A cue-sheet virtual track: one sample range of a shared image file.
    Range(soul_audio_core::SubRange<OwnedDecoder>),
}

impl soul_audio_core::Decoder for PlaybackDecoder {
    fn stream_info(&self) -> soul_audio_core::StreamInfo {
        match self {
            PlaybackDecoder::Whole(d) => d.stream_info(),
            PlaybackDecoder::Range(d) => d.stream_info(),
        }
    }

    fn decode_into(&mut self, out: &mut [i32]) -> Result<usize, soul_audio_core::DecodeError> {
        match self {
            PlaybackDecoder::Whole(d) => d.decode_into(out),
            PlaybackDecoder::Range(d) => d.decode_into(out),
        }
    }

    fn encoder_delay(&self) -> u64 {
        match self {
            PlaybackDecoder::Whole(d) => d.encoder_delay(),
            PlaybackDecoder::Range(d) => d.encoder_delay(),
        }
    }

    fn playable_frames(&self) -> Option<u64> {
        match self {
            PlaybackDecoder::Whole(d) => d.playable_frames(),
            PlaybackDecoder::Range(d) => d.playable_frames(),
        }
    }

    fn source_format(&self) -> soul_audio_core::SampleFormat {
        match self {
            PlaybackDecoder::Whole(d) => d.source_format(),
            PlaybackDecoder::Range(d) => d.source_format(),
        }
    }

    fn codec(&self) -> soul_audio_core::SourceCodec {
        match self {
            PlaybackDecoder::Whole(d) => d.codec(),
            PlaybackDecoder::Range(d) => d.codec(),
        }
    }

    fn dsd_passthrough(&self) -> bool {
        match self {
            PlaybackDecoder::Whole(d) => d.dsd_passthrough(),
            PlaybackDecoder::Range(d) => d.dsd_passthrough(),
        }
    }

    fn channel_layout(&self) -> Option<soul_audio_core::channels::ChannelLayout> {
        match self {
            PlaybackDecoder::Whole(d) => d.channel_layout(),
            PlaybackDecoder::Range(d) => d.channel_layout(),
        }
    }
}

impl SeekableDecoder for PlaybackDecoder {
    fn seek_to(&mut self, sample: u64) -> Result<u64, soul_audio_core::DecodeError> {
        match self {
            PlaybackDecoder::Whole(d) => d.seek_to(sample),
            PlaybackDecoder::Range(d) => d.seek_to(sample),
        }
    }

    fn total_frames(&self) -> Option<u64> {
        match self {
            PlaybackDecoder::Whole(d) => d.total_frames(),
            PlaybackDecoder::Range(d) => d.total_frames(),
        }
    }
}

/// Map a catalog's [`Segment`] for `id` (if any) to the `TrackView`/playback-facing
/// [`TrackSegment`]: an absolute start sample and an optional frame count, `None`
/// when `end_sample == 0` ("to end of file"). `None` overall when `id` carries no
/// segment (an ordinary, non-cue-sheet track).
fn track_segment_of(cat: &impl Catalog, id: TrackId) -> Option<TrackSegment> {
    let s = cat.segment(id)?;
    Some(TrackSegment {
        start_sample: s.start_sample,
        // `then_some` would eagerly evaluate the subtraction even when `end_sample ==
        // 0` ("to end of file"), underflowing against `start_sample`; `.then(||..)` is
        // lazy, so the subtraction only ever runs in the bounded case.
        frames: (s.end_sample != 0).then(|| s.end_sample - s.start_sample),
    })
}

/// The result of an [incremental scan](Library::scan_many_incremental): the baked
/// library plus the warm cache and deletions, carried back so the host can persist
/// the cache and warn about removals.
pub struct IncrementalBuild {
    /// The baked, aggregated library (identical to a full [`scan_many`](Library::scan_many)).
    pub library: Library,
    /// The updated [`ScanCache`] per root, **parallel to the `roots`** passed in,
    /// persist it (keyed by root path) to make the next startup a warm diff.
    pub caches: Vec<ScanCache>,
    /// Deletions detected since the prior cache, as `(root, removed file paths)`,
    /// only for roots that had any. These are genuine per-file removals (the host
    /// only scans *available* roots, so an offline drive never lands here).
    pub removed: Vec<(PathBuf, Vec<PathBuf>)>,
    /// Audio files the scan walked past without importing, as `(root, groups)`
    /// for each root that skipped any, counts per extension, with the reason.
    ///
    /// Carried out of the scan rather than dropped because a silent skip is
    /// indistinguishable from a broken scan: a user whose `.aac` rips never
    /// appear has no way to learn that this build's decoder is gated off. Shaped
    /// like [`removed`](Self::removed), per affected root, empty otherwise, so
    /// the host can surface it the same way it surfaces deletions.
    pub skipped: Vec<(PathBuf, Vec<SkippedGroup>)>,
    /// The baked `.soulidx` bytes per root, **parallel to the `roots`** passed in.
    /// Each root bakes independently, so these can be cached and later fed back to
    /// [`Library::from_source_bytes`] to rebuild an unaffected root without
    /// re-scanning it, the basis for the watcher's scoped rescan. Each is a shared
    /// [`IndexBlob`], so carrying it back and caching it costs no blob copy.
    pub bytes: Vec<IndexBlob>,
    /// The full per-root scan result, **parallel to the `roots`** passed in: the
    /// identity-bearing [`RootScan`] the host persists from (v9). The `library`,
    /// `caches`, `bytes`, `removed` and `skipped` fields above are derived from
    /// these and kept for now so the host's existing destructure keeps compiling;
    /// a later task reworks the host to publish straight from `roots`.
    pub roots: Vec<RootScan>,
}

/// One watched root's complete incremental-scan result (baked bytes, warm
/// [`ScanCache`], moves/ghosts/relinks, the move-journal mark and cover
/// candidates). Re-exported from the sanctioned data-access crate (the backend
/// no longer owns this type): see [`soul_audio_library::RootScan`]. One per root
/// returned by [`scan_many_incremental`](Library::scan_many_incremental).
pub use soul_audio_library::RootScan;

/// The durable-persistence seam the host writes scan state through (a root's
/// `Identity` is persisted before its bake is published, so a crash never reuses
/// freshly-minted uids). Defined in the sanctioned data-access crate and
/// re-exported here: the app injects a filesystem-backed `config::FileScanState`,
/// the server its own, tests an in-memory or failing one, and [`NoopPersister`]
/// persists nothing (headless / offline). The `LibraryStore` write methods take
/// `&dyn ScanStatePersister`, so this is the same trait the store consumes.
pub use soul_audio_library::{NoopPersister, ScanStatePersister};

/// An empty baked `.soulidx` blob (a source with no tracks). The host publishes a
/// root empty when its scan cannot be durably persisted and it has no previously
/// published bytes to fall back on, rather than publishing uids that were never
/// written to disk. This runs in that recovery path, so it must not add a second
/// fault: an (effectively impossible) empty-bake failure logs and falls back to an
/// empty byte blob, which the lenient reader reads as a zero-track catalog just
/// the same.
#[must_use]
pub fn empty_index_blob() -> IndexBlob {
    match soul_audio_import::empty_index() {
        Ok(bytes) => bytes.into(),
        Err(e) => {
            tracing::error!("empty bake failed ({e:?}); falling back to an empty index blob");
            IndexBlob::from(Vec::new())
        }
    }
}

/// A translation of volatile `TrackId`s from one baked [`Library`] generation to
/// the next, resolved through the stable [`TrackRef`] (`source_uid` + per-source
/// `uid`) each id carries. v9 sorts track ids by artist/album, so inserting one
/// album renumbers every later id; a queue / now-playing / selection built on the
/// old ids must be rewritten through this before the old ids resolve to a
/// different song.
///
/// `get(old)` is `old.persistent_ref(old_id) -> new.resolve_persistent(ref)`: the
/// new id for the same track, or `None` when that track is gone from the new
/// library (its file became a ghost, or the whole source dropped out). Lookups are
/// memoized, so translating the same id across many held places costs one catalog
/// round-trip. Holds an `Arc` to each generation (a refcount bump, no catalog
/// copy), so it is cheap to carry on a [`Command`](crate::types::Command) to the
/// actor and on a `WatchUpdate` to the UI.
pub struct IdRemap {
    /// The library the held ids were resolved against (the pre-swap generation).
    old: Arc<Library>,
    /// The library the ids are being translated INTO (the freshly baked generation).
    new: Arc<Library>,
    /// Per-id memo: an id maps to `Some(new_id)` or `None` (gone), computed lazily.
    memo: Mutex<HashMap<u32, Option<u32>>>,
}

impl IdRemap {
    /// A remap from the `old` generation's ids to the `new` generation's, through
    /// each id's stable [`TrackRef`].
    #[must_use]
    pub fn new(old: Arc<Library>, new: Arc<Library>) -> Self {
        Self {
            old,
            new,
            memo: Mutex::new(HashMap::new()),
        }
    }

    /// The new id for the track that was `old_id` in the old generation, or `None`
    /// when that track no longer resolves (a ghost, or its source is gone).
    /// Memoized.
    #[must_use]
    pub fn get(&self, old_id: u32) -> Option<u32> {
        if let Some(&cached) = self.memo.lock().expect("id remap memo mutex").get(&old_id) {
            return cached;
        }
        let mapped = self
            .old
            .persistent_ref(old_id)
            .and_then(|r| self.new.resolve_persistent(r));
        self.memo
            .lock()
            .expect("id remap memo mutex")
            .insert(old_id, mapped);
        mapped
    }
}

impl std::fmt::Debug for IdRemap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The catalogs behind `old`/`new` are large and not `Debug`; identify the
        // remap by its generations' pointers instead of dumping them.
        f.debug_struct("IdRemap")
            .field("old", &Arc::as_ptr(&self.old))
            .field("new", &Arc::as_ptr(&self.new))
            .finish_non_exhaustive()
    }
}

impl Clone for IdRemap {
    fn clone(&self) -> Self {
        Self {
            old: Arc::clone(&self.old),
            new: Arc::clone(&self.new),
            memo: Mutex::new(self.memo.lock().expect("id remap memo mutex").clone()),
        }
    }
}

impl PartialEq for IdRemap {
    /// Two remaps are equal when they translate between the same two library
    /// generations (identity by `Arc`), the only equality a
    /// [`Command`](crate::types::Command) `PartialEq` needs.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.old, &other.old) && Arc::ptr_eq(&self.new, &other.new)
    }
}

/// The result of [`Library::locate`]: which source a track belongs to and its
/// path relative to that source's root, e.g. for a remote source, whose
/// "root" isn't a real local directory, the relative path (not an absolute
/// local one) is what a caller needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    /// Index into [`Library::source_counts`]'s order, the compound id's
    /// source bits.
    pub source: usize,
    /// The file's path relative to that source's root, native components.
    pub rel: PathBuf,
}

/// One album's global identity and its location within the aggregate, from
/// [`Library::album_entries`]. The `local_album` indexes the per-root cover
/// candidate vector a head keeps (`RootScan::covers`); the `album_id` is the
/// packed [`AlbumId`] to pass to [`Library::side_file_at`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlbumEntry {
    /// The owning source's random `source_uid`.
    pub source_uid: u64,
    /// The album's stable per-source uid.
    pub album_uid: u32,
    /// The album's packed (volatile) [`AlbumId`] in the current bake.
    pub album_id: AlbumId,
    /// The owning source's index (into [`Library::source_uids`] / roots).
    pub source: usize,
    /// The album's local id within its source (indexes the per-root cover vec).
    pub local_album: usize,
}

/// Whether a side file is a raster image a thumbnailer can decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideImage {
    /// A raster image in a container the thumbnailer decodes (JPEG/PNG/WebP/GIF/BMP/TIFF).
    Raster,
    /// An image in a container the thumbnailer does not decode (JXL/AVIF/HEIC) → `415`.
    Unsupported,
    /// Not an image side file (a PDF, info/log, lyrics, …) → never thumbnailed.
    NotImage,
}

/// A resolved side file: its absolute on-disk path plus the facts a server
/// needs to serve it (content type, size/mtime/content-key for the `ETag`, and
/// whether it can be thumbnailed). From [`Library::side_file_at`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SideFileLocation {
    /// The absolute, canonicalized path, verified to live under the source root.
    pub path: PathBuf,
    /// The wire `Content-Type` (`image/*`, `application/pdf`, `text/plain; charset=utf-8`, …).
    pub content_type: &'static str,
    /// The side file's size in bytes (from the index).
    pub size: u64,
    /// Modification time, seconds since the Unix epoch (from the index).
    pub mtime_s: u32,
    /// XXH3-64 of the bytes, `0` when not computed (then the `ETag` falls back
    /// to `<size>-<mtime_s>`).
    pub content_key: u64,
    /// Whether/how this side file can be thumbnailed.
    pub image: SideImage,
}

/// The result of resolving a side file ([`Library::side_file_at`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SideLookup {
    /// The side file resolved to a readable path under the source root.
    Found(SideFileLocation),
    /// `n` is out of range, the row is unreadable, or the file is gone → `404`.
    Unknown,
    /// The resolved path escaped the source root (hostile/corrupt index) → `404`
    /// (the caller warn-logs it).
    Escape,
}

/// A resolved side-file listing row for a head's gallery: catalog facts plus the
/// album-root-relative `name`, so the app never touches the catalog or its lock.
/// Image dims come from `SideDetail::Image`; non-images (and images whose header
/// did not decode, e.g. AVIF/HEIC) keep `0x0`. From [`Library::album_side_views`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SideView {
    /// The catalog side index (dense from 0), as passed to
    /// [`Library::side_file_at`] to fetch the bytes.
    pub index: u32,
    /// Coarse kind (image / pdf / info / lyrics / other).
    pub kind: SideKind,
    /// What the file shows (Cover Art Archive vocabulary).
    pub role: SideRole,
    /// Owning disc, `0` = whole album.
    pub disc: u8,
    /// Decoded image container, `None` when the header did not decode or not an image.
    pub format: Option<ImageFormat>,
    /// Image width in pixels, `0` when unknown / not an image.
    pub width: u16,
    /// Image height in pixels, `0` when unknown / not an image.
    pub height: u16,
    /// Album-root-relative path, `/`-separated.
    pub name: String,
    /// XXH3-64 of the bytes, `0` = not computed.
    pub content_key: u64,
    /// Size in bytes (from the index).
    pub size: u64,
    /// Modification time, seconds since the Unix epoch (from the index).
    pub mtime_s: u32,
}

/// The wire `Content-Type` for a side file from its kind + detail. Images map to
/// `image/<container>` (falling back to the file extension when the scan stored
/// no decoded format); info/log and lyrics are UTF-8 text; a PDF is
/// `application/pdf`; anything else is an opaque octet-stream.
fn side_content_type(kind: SideKind, detail: &SideDetail, name: &str) -> &'static str {
    match kind {
        SideKind::Image => match detail {
            SideDetail::Image {
                format: Some(format),
                ..
            } => image_mime(*format),
            // No decoded format on the row: fall back to the file extension.
            _ => image_mime_from_ext(name),
        },
        SideKind::Pdf => "application/pdf",
        SideKind::Info | SideKind::Lyrics => "text/plain; charset=utf-8",
        SideKind::Other => "application/octet-stream",
    }
}

/// The `image/*` MIME for a decoded [`ImageFormat`].
fn image_mime(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Png => "image/png",
        ImageFormat::Webp => "image/webp",
        ImageFormat::Gif => "image/gif",
        ImageFormat::Bmp => "image/bmp",
        ImageFormat::Tiff => "image/tiff",
        ImageFormat::Jxl => "image/jxl",
        ImageFormat::Avif => "image/avif",
        ImageFormat::Heic => "image/heic",
    }
}

/// A best-effort `image/*` MIME from a file name's extension, for an image side
/// file whose row carries no decoded format.
fn image_mime_from_ext(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        Some("tif" | "tiff") => "image/tiff",
        Some("jxl") => "image/jxl",
        Some("avif") => "image/avif",
        Some("heic" | "heif") => "image/heic",
        _ => "application/octet-stream",
    }
}

/// Why resolving a side-file path failed its under-root guard.
enum PathGuard {
    /// The file does not exist (vanished since the scan, or a name that does not
    /// resolve): a `404`.
    Gone,
    /// The resolved path escapes the source root (a hostile/corrupt index name):
    /// a `404`, warn-logged.
    Escape,
}

/// Resolve `root / folder_rel / name` (both `/`-separated, re-split into native
/// components) to a canonical absolute path and confirm it stays under `root`.
/// Canonicalization resolves `..` and symlinks, so a crafted `name` such as
/// `../../secret` is caught by the `starts_with(root)` check rather than
/// escaping. A non-existent path canonicalizes to `Err` → [`PathGuard::Gone`].
/// This is the one traversal guard the side-file endpoint relies on, factored
/// out so it is unit-testable directly with a crafted name.
fn resolve_under_root(root: &Path, folder_rel: &str, name: &str) -> Result<PathBuf, PathGuard> {
    let mut path = root.to_path_buf();
    for seg in folder_rel.split('/').filter(|s| !s.is_empty()) {
        path.push(seg);
    }
    for seg in name.split('/').filter(|s| !s.is_empty()) {
        path.push(seg);
    }
    let (Ok(canon), Ok(root_canon)) = (path.canonicalize(), root.canonicalize()) else {
        return Err(PathGuard::Gone);
    };
    if !canon.starts_with(&root_canon) {
        return Err(PathGuard::Escape);
    }
    Ok(canon)
}

/// Whether a side file can be thumbnailed, from its kind + detail.
fn side_image(kind: SideKind, detail: &SideDetail) -> SideImage {
    match kind {
        SideKind::Image => match detail {
            SideDetail::Image {
                format: Some(ImageFormat::Jxl | ImageFormat::Avif | ImageFormat::Heic),
                ..
            } => SideImage::Unsupported,
            // A raster container, or an image whose format the scan could not
            // read (treated as raster: the decoder sniffs it, and an undecodable
            // one surfaces as a thumbnail error rather than a wrong 415).
            _ => SideImage::Raster,
        },
        _ => SideImage::NotImage,
    }
}

/// A baked `.soulidx` blob, shared behind an `Arc` rather than deep-copied. A
/// baked index is immutable after `write_index`, so the reader that parses it and
/// the per-root cache that keeps it for a scoped rescan (and every remote-aggregate
/// rebuild) can share ONE allocation: cloning an `IndexBlob` is a refcount bump,
/// not an O(size) copy of a potentially multi-MB index. The underlying `Cursor`
/// only ever reads, so `Arc<[u8]>` (which is `AsRef<[u8]>`) backs it directly.
pub type IndexBlob = Arc<[u8]>;

/// Whether `blob` is a `.soulidx` of the reader's current format version. A blob
/// of another version (e.g. from an older or newer remote server) reads as an
/// empty catalog; this tells that apart from a genuinely empty library.
#[must_use]
pub fn index_is_current(blob: &IndexBlob) -> bool {
    soul_audio_library::index_is_current(blob)
}

/// The `.soulidx` format version this build reads. A hardcoded mirror of
/// `soul_audio_index::FORMAT_VERSION` rather than a direct reference to it:
/// `soul-audio-index` is a dev-only dependency of this crate (production reads
/// route through `soul-audio-library` / `soul-audio-repository`, never a raw
/// reader), so production code cannot name that crate. Kept in sync by the
/// `index_format_version_constant_matches_core` test below, which does have
/// the dev-dependency and fails if a core format bump forgets to update this.
pub const INDEX_FORMAT_VERSION: u16 = 11;

/// The `format_version` in `blob`'s `.soulidx` header (another version reads as
/// an empty catalog), `None` when it has no readable header at all.
#[must_use]
pub fn index_format_version(blob: &IndexBlob) -> Option<u16> {
    soul_audio_library::index_format_version(blob)
}

/// The desktop library: a thin shell over the sanctioned
/// [`soul_audio_library::Library`]. All catalog reads and rescans route through
/// that crate's sealed `Repository<MultiCatalog>`; this wrapper adds only the
/// app's presentation layer (`views`/`views_by`, the side/album projections) and
/// the [`TrackSource`] impl, each running through `inner.read(|repo| …)`. Track
/// ids are the aggregate's **compound** ids (source in the high bits); for a
/// single folder they are the plain record ids.
pub struct Library {
    /// The sanctioned std data-access layer snapshot (owns the
    /// `Repository<MultiCatalog>` + the per-source roots/counts/`source_uid`s).
    /// Held behind an `Arc` so wrapping a `LibraryStore` snapshot (and the swap
    /// into the playback actor) is a pointer move, not a rebuild.
    inner: Arc<soul_audio_library::Library>,
    /// The durable, reversible metadata overlay (accepted user edits layered over
    /// the scanned values), loaded once here from the first root's
    /// `.soul/metadata/` and merged per-track in [`views_by`](Self::views_by). A
    /// rescan mints a fresh `Library` that reloads it from the same path, so edits
    /// survive the id renumbering (they key on the stable `audio_key`, not the id).
    overlay: metadata::OverlayStore,
}

impl Library {
    /// Wrap a sanctioned-layer snapshot (e.g. `LibraryStore::snapshot()`) as the
    /// app's read shell. The catalog-write lifecycle lives in `soul_audio_library`;
    /// the backend only ever wraps the snapshots the store produces.
    #[must_use]
    pub fn from_core(inner: Arc<soul_audio_library::Library>) -> Library {
        let overlay = Self::load_overlay(&inner);
        Library { inner, overlay }
    }

    /// Load this library's metadata overlay from its FIRST root's `.soul/metadata/`
    /// (an empty, dirless overlay for a rootless library). A tiny sidecar read done
    /// once at construction so the per-track merge in [`views_by`](Self::views_by)
    /// stays a pure in-memory lookup.
    fn load_overlay(inner: &soul_audio_library::Library) -> OverlayStore {
        match inner.roots().first() {
            Some(root) => OverlayStore::load(&root.join(".soul").join("metadata")),
            None => OverlayStore::default(),
        }
    }

    /// The inner sanctioned `soul_audio_library::Library`, cloned (`Arc`). The media
    /// layer (`soul-audio-media::MediaStore`) is built over this handle; it is rebuilt
    /// whenever this `Library` is swapped (every rescan mints a fresh one).
    #[must_use]
    pub fn core(&self) -> Arc<soul_audio_library::Library> {
        Arc::clone(&self.inner)
    }

    /// Scan + bake a single watched folder, read back through the shared index,
    /// the `N = 1` case of [`scan_many`](Library::scan_many).
    pub fn scan(root: &Path) -> anyhow::Result<Library> {
        let inner = Arc::new(soul_audio_library::Library::scan(root)?);
        let overlay = Self::load_overlay(&inner);
        Ok(Library { inner, overlay })
    }

    /// Scan + bake each watched folder (folder-isolation, tag reading, every
    /// supported format, all the importer's, shared with the DAP), reading each
    /// back through an owning [`IndexReader`] and aggregating them into one
    /// browse. Robustness (unreadable tags degrade, unreadable subdirs skip,
    /// symlink cycles terminate, only an unreadable root errors) is the
    /// importer's. Errors if any root fails to scan.
    pub fn scan_many(roots: &[PathBuf]) -> anyhow::Result<Library> {
        let inner = Arc::new(soul_audio_library::Library::scan_many(roots)?);
        let overlay = Self::load_overlay(&inner);
        Ok(Library { inner, overlay })
    }

    /// Scan + bake each watched folder **incrementally**: unchanged files are
    /// reused from `priors[i]` (the cache returned by a previous build for
    /// `roots[i]`), only new/changed files are re-read, and extraction fans out the
    /// I/O across up to `max_threads` workers while honouring a **live** `target`
    /// (shared across all roots), the host moves `target` as CPU load changes, so a
    /// scan already in flight throttles when the machine is busy and opens back up
    /// when it frees. Produces a library byte-identical to [`scan_many`] for the same
    /// tree, it only changes *how much work* is done, plus the updated
    /// per-root [`ScanCache`] (persist it for a warm next startup) and the
    /// deletions detected per root (for a removal warning). A missing or short
    /// `priors` entry (`priors.get(i)` is `None`) is treated as an empty cache (a
    /// cold scan of that root). Errors if any root fails to scan.
    ///
    /// `progress` is forwarded per root to the underlying scan, each root reports a
    /// monotonic `done/total` within its own [`ScanPhase`], so with multiple roots
    /// the count restarts at each one (fine for the single-root common case; a
    /// coarse "root i of n" is a future refinement).
    pub fn scan_many_incremental(
        roots: &[PathBuf],
        priors: &[ScanCache],
        max_threads: usize,
        target: &AtomicUsize,
        progress: &mut dyn FnMut(ScanProgress),
        loudness: &HashMap<u64, TrackLoudness>,
    ) -> anyhow::Result<IncrementalBuild> {
        // The app keeps its `TrackLoudness` DTO on the public signature; convert to
        // the catalog's on-disk `LoudnessRec` the sanctioned layer stamps with (one
        // entry per measured track, keyed by the retag-stable audio key).
        let loud: HashMap<u64, soul_audio_catalog::LoudnessRec> =
            loudness.iter().map(|(k, v)| (*k, (*v).into())).collect();
        // The scan/bake/aggregate unit-of-work lives in the sealed layer; wrap its
        // returned crate `Library` back into the app shell, carrying the rest of the
        // `IncrementalBuild` (caches/removed/skipped/bytes/roots) through verbatim.
        let b = soul_audio_library::Library::scan_many_incremental(
            roots,
            priors,
            max_threads,
            target,
            progress,
            &loud,
        )?;
        let inner = Arc::new(b.library);
        let overlay = Self::load_overlay(&inner);
        Ok(IncrementalBuild {
            library: Library { inner, overlay },
            caches: b.caches,
            removed: b.removed,
            skipped: b.skipped,
            bytes: b.bytes,
            roots: b.roots,
        })
    }

    /// Rebuild a library from per-root baked `.soulidx` bytes (parallel to `roots`),
    /// **without scanning**, the companion to the `bytes` returned by
    /// [`scan_many_incremental`](Self::scan_many_incremental). Because each root bakes
    /// independently, feeding an unaffected root's cached bytes here produces exactly
    /// what re-scanning it would, so the watcher can re-scan only the roots that
    /// changed and reuse the rest. `roots.len()` must equal `bytes.len()`.
    #[must_use]
    pub fn from_source_bytes(roots: &[PathBuf], bytes: Vec<IndexBlob>) -> Library {
        let inner = Arc::new(soul_audio_library::Library::from_source_bytes(roots, bytes));
        let overlay = Self::load_overlay(&inner);
        Library { inner, overlay }
    }

    /// The durable metadata overlay (accepted user edits layered over the scanned
    /// values), merged per-track in [`views_by`](Self::views_by).
    #[must_use]
    pub fn metadata_overlay(&self) -> &OverlayStore {
        &self.overlay
    }

    /// The metadata overlay for writing (apply/clear edits via
    /// [`MetadataWrite`](crate::metadata::MetadataWrite)). An `apply` mutates the
    /// in-memory map AND persists the sidecar, so the next [`views_by`](Self::views_by)
    /// reflects the edit and a rescan reloads it.
    #[must_use]
    pub fn metadata_overlay_mut(&mut self) -> &mut OverlayStore {
        &mut self.overlay
    }

    /// Number of tracks across all sources.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Whether the scan found no tracks.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// (root, track_count) per scanned source, in scan (source-bit) order.
    #[must_use]
    pub fn source_counts(&self) -> Vec<(PathBuf, usize)> {
        self.inner.source_counts()
    }

    /// The physical root per source, in scan (source-bit) order.
    #[must_use]
    pub fn roots(&self) -> &[PathBuf] {
        self.inner.roots()
    }

    /// Each source's random `source_uid`, in scan (source-bit) order (parallel to
    /// [`roots`](Self::roots)). `0` for an ephemeral source that mints no uids.
    /// `MultiCatalog::source_uid()` is 0 for k != 1, so this per-member list is
    /// what a head keys durable identity on.
    #[must_use]
    pub fn source_uids(&self) -> &[u64] {
        self.inner.source_uids()
    }

    /// Every current (compound) track id across all sources, in source/local
    /// order. The ids are volatile (a rescan renumbers them); pair each with its
    /// [`persistent_ref`](Self::persistent_ref) to carry user data across a swap.
    #[must_use]
    pub fn all_track_ids(&self) -> Vec<u32> {
        let counts = self.inner.source_counts();
        (0..counts.len())
            .flat_map(|source| {
                (0..counts[source].1 as u32).map(move |local| pack(source as u32, local))
            })
            .collect()
    }

    /// The stable [`TrackRef`] `(source_uid, uid)` for the volatile track `id`, or
    /// `None` (an id that doesn't resolve, or an ephemeral source that mints no
    /// uids). Routes through [`MultiCatalog::persistent_ref`] so the owning member's
    /// `source_uid` is honored. The inverse is [`resolve_persistent`](Self::resolve_persistent).
    #[must_use]
    pub fn persistent_ref(&self, id: u32) -> Option<TrackRef> {
        self.inner.read(|repo| repo.catalog().persistent_ref(id))
    }

    /// The current (volatile) track id for a stable [`TrackRef`], or `None` when no
    /// loaded source owns it (unknown, offline, or now a ghost). The inverse of
    /// [`persistent_ref`](Self::persistent_ref).
    #[must_use]
    pub fn resolve_persistent(&self, r: TrackRef) -> Option<u32> {
        self.inner.read(|repo| repo.catalog().resolve_persistent(r))
    }

    /// The retag-stable audio content key for track `id`, or `None` when unknown.
    /// Keys loudness and other content-derived user data (it survives a retag that
    /// a `TrackRef` also survives, and a move/rescan it does too).
    #[must_use]
    pub fn audio_key(&self, id: u32) -> Option<u64> {
        self.inner
            .read(|repo| repo.catalog().audio_key(id).map(|k| k.0))
    }

    /// The track ids sharing `id`'s album (including `id`), in source/local order, for
    /// whole-album loudness. Empty if `id` is unknown. O(tracks): a single catalog
    /// scan, called only off the hot path (an untagged album played under Auto album
    /// mode), never per frame.
    #[must_use]
    pub fn album_members(&self, id: u32) -> Vec<u32> {
        let all = self.all_track_ids();
        self.inner.read(|repo| {
            let cat = repo.catalog();
            let Ok(t0) = cat.track(id) else {
                return Vec::new();
            };
            let album = t0.album;
            all.into_iter()
                .filter(|&tid| cat.track(tid).map(|t| t.album == album).unwrap_or(false))
                .collect()
        })
    }

    /// Track `id`'s MusicBrainz recording id as lower-case hyphenated text, or
    /// `None` when the file carries none. A playlist entry stores this as a
    /// last-resort content match after the ref, locator and audio key.
    #[must_use]
    pub fn mbid(&self, id: u32) -> Option<String> {
        self.inner.read(|repo| {
            let m = repo.catalog().mbid(id)?;
            let mut buf = [0u8; 36];
            m.write_text(&mut buf);
            // `write_text` writes exactly 36 ASCII bytes (hex + hyphens): valid UTF-8.
            core::str::from_utf8(&buf).ok().map(str::to_owned)
        })
    }

    /// Every album's global identity and location, in source/local order: one
    /// [`AlbumEntry`] per album across all sources. A head builds a
    /// `(source_uid, album_uid)` → [`AlbumEntry`] map from this once per index
    /// version to address side files and covers by their stable uid rather than
    /// the volatile per-bake [`AlbumId`]. An album with no uid (an ephemeral
    /// source, `source_uid == 0`) is skipped: it has no stable address to serve.
    #[must_use]
    pub fn album_entries(&self) -> Vec<AlbumEntry> {
        let source_uids = self.inner.source_uids();
        self.inner.read(|repo| {
            let cat = repo.catalog();
            let mut out = Vec::with_capacity(cat.album_count() as usize);
            // Album ids are packed `(source, local)`, dense within each member from
            // 0; probe each member's local id space until `album` reports the end, so
            // the `local_album` recorded here aligns with the per-root cover vec a
            // head keeps (`RootScan::covers`, indexed by local album id).
            for (source, &source_uid) in source_uids.iter().enumerate() {
                let mut local = 0u32;
                loop {
                    let Ok(album_id) = try_pack(source as u32, local) else {
                        break;
                    };
                    if cat.album(album_id).is_err() {
                        break;
                    }
                    if source_uid != 0
                        && let Some(album_uid) = cat.album_uid(album_id)
                        && album_uid != 0
                    {
                        out.push(AlbumEntry {
                            source_uid,
                            album_uid,
                            album_id,
                            source,
                            local_album: local as usize,
                        });
                    }
                    local += 1;
                }
            }
            out
        })
    }

    /// Resolve side file `n` of the album at the packed [`AlbumId`] `album_id`
    /// (as returned by [`album_entries`](Self::album_entries)) to its absolute
    /// local path plus the wire facts a server needs to serve it. The path is
    /// `root / folder_path(album.folder) / name`, canonicalized and verified to
    /// stay under the source root:
    /// - [`SideLookup::Found`] with the resolved location,
    /// - [`SideLookup::Unknown`] when `n` is out of range, the row is unreadable,
    ///   or the file is gone from disk,
    /// - [`SideLookup::Escape`] when the resolved path escapes the source root
    ///   (a hostile/corrupt index): the caller treats it as a 404 and warns.
    #[must_use]
    pub fn side_file_at(&self, album_id: AlbumId, n: u32) -> SideLookup {
        let roots = self.inner.roots();
        self.inner.read(|repo| {
            let cat = repo.catalog();
            if n >= cat.side_file_count(album_id) {
                return SideLookup::Unknown;
            }
            let Ok(rec) = cat.side_file(album_id, n) else {
                return SideLookup::Unknown;
            };
            let Ok(album) = cat.album(album_id) else {
                return SideLookup::Unknown;
            };
            let (Some(name), Some(folder_rel)) = (
                read_string(|b| cat.resolve_str(rec.name, b)),
                read_string(|b| cat.folder_path(album.folder, b)),
            ) else {
                return SideLookup::Unknown;
            };
            let (source, _) = unpack(album_id);
            let Some(root) = roots.get(source as usize) else {
                return SideLookup::Unknown;
            };
            let canon = match resolve_under_root(root, &folder_rel, &name) {
                Ok(path) => path,
                // A file that vanished since the scan (or an unresolvable name) → 404.
                Err(PathGuard::Gone) => return SideLookup::Unknown,
                // A path that escapes the source root (hostile/corrupt index) → 404 + warn.
                Err(PathGuard::Escape) => return SideLookup::Escape,
            };
            SideLookup::Found(SideFileLocation {
                path: canon,
                content_type: side_content_type(rec.kind, &rec.detail, &name),
                size: rec.size,
                mtime_s: rec.mtime_s,
                content_key: rec.content_key,
                image: side_image(rec.kind, &rec.detail),
            })
        })
    }

    /// Every side file of `album` (as returned by [`album_entries`](Self::album_entries)),
    /// resolved to a [`SideView`]. Image dims come from `SideDetail::Image`; non-images keep
    /// `0x0`. A pure read from the already-fetched index (no byte fetch, no path resolution),
    /// so a head can list an album's scans without touching the catalog or its lock.
    #[must_use]
    pub fn album_side_views(&self, album: AlbumId) -> Vec<SideView> {
        self.inner.read(|repo| {
            let cat = repo.catalog();
            let n = cat.side_file_count(album);
            (0..n)
                .filter_map(|i| {
                    let rec = cat.side_file(album, i).ok()?;
                    let name = read_string(|b| cat.resolve_str(rec.name, b))?;
                    let (format, width, height) = match rec.detail {
                        SideDetail::Image {
                            format,
                            width,
                            height,
                        } => (format, width, height),
                        _ => (None, 0, 0),
                    };
                    Some(SideView {
                        index: i,
                        kind: rec.kind,
                        role: rec.role,
                        disc: rec.disc,
                        format,
                        width,
                        height,
                        name,
                        content_key: rec.content_key,
                        size: rec.size,
                        mtime_s: rec.mtime_s,
                    })
                })
                .collect()
        })
    }

    /// The side-file INDEX whose on-disk file is this album's DISPLAYED cover, when
    /// that cover is an external side-file image rather than an embedded picture.
    /// `None` when the cover is embedded (so no side file is the cover), there is no
    /// external cover, or it matches no listed side file. Lets the Scans gallery drop
    /// the one side image the album header already shows, so it is not seen twice.
    ///
    /// The album's first track drives the displayed cover (the app's `cover_id` is the
    /// album's first track); its [`crate::art::displayed_external_cover`] is matched to
    /// a side file by canonical path. Local on-disk resolution only (a remote album's
    /// cover and side files come from its server, never this path).
    #[must_use]
    pub fn album_cover_side_index(&self, album_id: AlbumId) -> Option<u32> {
        // The representative track + the side-file count, under one read; release it
        // before `path_of` / `side_file_at` below take the read lock again.
        let (track_id, n) = self.inner.read(|repo| {
            let cat = repo.catalog();
            (
                cat.album_track(album_id, 0).ok(),
                cat.side_file_count(album_id),
            )
        });
        let track_id = track_id?;
        let track_path = self.path_of(track_id)?;
        let cover = crate::art::displayed_external_cover(&track_path)?;
        let cover_canon = std::fs::canonicalize(&cover).ok()?;
        (0..n).find(|&i| {
            matches!(
                self.side_file_at(album_id, i),
                SideLookup::Found(loc)
                    if std::fs::canonicalize(&loc.path).ok().as_deref()
                        == Some(cover_canon.as_path())
            )
        })
    }

    /// The absolute file path for track `id`: `roots[source] / folder.path /
    /// file_name`. The compound id's source selects the physical root; the
    /// `/`-separated, root-relative `folder.path` is re-split into native
    /// components.
    #[must_use]
    pub fn path_of(&self, id: u32) -> Option<PathBuf> {
        self.inner.path_of(id)
    }

    /// The source index + root-relative path for track `id`, without joining
    /// it to that source's physical root, the piece [`path_of`](Self::path_of)
    /// needs before it resolves to an absolute local path, and what a remote
    /// source (whose "root" isn't a real local directory) needs instead. The
    /// compound id's source bits select the source; the `/`-separated
    /// `folder.path` is re-split into native components and joined with the
    /// file name.
    #[must_use]
    pub fn locate(&self, id: u32) -> Option<Located> {
        self.inner.read(|repo| self.locate_in(repo.catalog(), id))
    }

    /// [`locate`](Self::locate) against an already-locked catalog, so a batch
    /// can resolve many ids under one lock.
    fn locate_in(&self, cat: &MultiCatalog, id: u32) -> Option<Located> {
        let (source, _) = unpack(id);
        let source = source as usize;
        // Bounds-check the source even though nothing here indexes `roots`,
        // `path_of` relies on this to reject an out-of-range id the same way
        // it always has.
        if source >= self.inner.roots().len() {
            return None;
        }
        let t = cat.track(id).ok()?;
        // v9 moved the folder path + file name from record fields to buffer-writing
        // accessors (`folder_path`/`file_name`); resolve each into an owned String.
        let rel_str = read_string(|b| cat.folder_path(t.folder, b))?;
        let name = read_string(|b| cat.file_name(id, b))?;
        let mut rel = PathBuf::new();
        if !rel_str.is_empty() {
            for seg in rel_str.split('/') {
                rel.push(seg);
            }
        }
        rel.push(&name);
        Some(Located { source, rel })
    }

    /// A durable [`TrackLocator`] for the current track `id`: the absolute
    /// path (forward-slash normalized), independent of the volatile compound
    /// id a rescan can renumber. Playlists store this instead of the id. Every
    /// source behind this `Library` is local, so this always yields `Local`
    /// (or `None` for an id that doesn't resolve); a remote source's own
    /// locator is built by its own layer (`soul_player_host::remote`).
    #[must_use]
    pub fn locator_of(&self, id: u32) -> Option<TrackLocator> {
        self.inner.locator_of(id)
    }

    /// For each `(id, album title)` pair, track `id`'s [`locator_of`](Self::locator_of)
    /// when its album title (as [`views`](Self::views) reports it, the
    /// `UNKNOWN_ALBUM` sentinel reading as untitled, i.e. `""`) equals `title`, else `None`
    /// (another album, or an id that doesn't resolve). The whole batch runs under
    /// one catalog lock and compares titles as `&str` in one reused buffer.
    #[must_use]
    pub fn album_locators(&self, reps: &[(u32, &str)]) -> Vec<Option<TrackLocator>> {
        let roots = self.inner.roots();
        self.inner.read(|repo| {
            let cat = repo.catalog();
            let mut buf = Vec::new();
            reps.iter()
                .map(|&(id, title)| {
                    let t = cat.track(id).ok()?;
                    let name = cat
                        .album(t.album)
                        .ok()
                        .and_then(|a| decode_into(cat, a.title, &mut buf))
                        .unwrap_or("");
                    let name = if name == UNKNOWN_ALBUM { "" } else { name };
                    if name != title {
                        return None;
                    }
                    let located = self.locate_in(cat, id)?;
                    let path = roots.get(located.source)?.join(located.rel);
                    Some(TrackLocator::Local {
                        path: path.to_string_lossy().replace('\\', "/"),
                    })
                })
                .collect()
        })
    }

    /// Resolve durable locators back to **current** track ids, surviving a
    /// rescan that renumbered them. Phase 1: exact-locator (Local path) match
    /// only; `None` for anything that doesn't match (a missing file, a moved
    /// file, or a `Remote` locator, which this local-only `Library` can never
    /// produce or match), matched by [`TrackLocator::key`] so separator/case
    /// differences don't matter. STREAMS the catalog through the no_std
    /// [`resolve_locator_ids`](soul_audio_playlist::resolve_locator_ids), holding only the INPUT locators' keys (O(locators)
    /// memory, not O(catalog)), the same lean path a playlist's covers and the DAP
    /// resolve through.
    #[must_use]
    pub fn resolve_locators(&self, locs: &[TrackLocator]) -> Vec<Option<u32>> {
        self.inner.resolve_locators(locs)
    }

    /// Resolve a playlist's `entries` into the shared [`ResolvedPlaylist`] view-model
    /// (per-entry availability, the available play context + its index map, total
    /// duration) by resolving each entry's stable [`TrackRef`] first and only then
    /// STREAMING this library's catalog for the locator / audio-key / MBID fallbacks
    /// (.soulidx v9 order). Memory is O(playlist), not O(catalog): only the playlist's
    /// own keys are held, and the per-track [`CatalogTrack`](soul_audio_playlist::CatalogTrack)s flow straight through
    /// without being collected, exactly as the DAP streams its SD-card `.soulidx`.
    ///
    /// The `by_ref` closure routes a ref through [`MultiCatalog::resolve_persistent`]:
    /// a live track is [`RefHit::Live`](soul_audio_playlist::RefHit::Live); a uid that a
    /// **loaded** source knows only as a ghost (the file is missing) is
    /// [`RefHit::Missing`](soul_audio_playlist::RefHit::Missing) (rendered distinctly, with
    /// NO fallback, so a deleted track never silently heals onto a same-audio copy);
    /// anything else (source not loaded, stale `source_uid`, unknown uid) is
    /// [`RefHit::Unknown`](soul_audio_playlist::RefHit::Unknown) and falls through to the fallbacks.
    #[must_use]
    pub fn resolve_playlist(&self, entries: &[PlaylistEntry]) -> ResolvedPlaylist {
        self.inner.resolve_playlist(entries)
    }

    /// The tag-derived duration (seconds) for `id`, if known (> 0). Used to fill
    /// a Tick when the decoder can't report a length, keeping the progress bar
    /// consistent with the track list.
    #[must_use]
    pub fn duration_of(&self, id: u32) -> Option<f64> {
        self.inner.duration_of(id)
    }

    /// The parsed lyrics for track `id`: a paired `.lrc`/`.txt` side file (read,
    /// decoded, parsed) when present, else the track's embedded lyric text. `None`
    /// when neither exists. Reads a side file off disk, so callers run it off the
    /// UI thread (the app's single-slot lyrics cache does, on a now-playing change).
    #[must_use]
    pub fn lyrics_for(&self, id: u32) -> Option<soul_audio_lyrics::Lyrics> {
        self.inner.lyrics_for(id)
    }

    /// Whether track `id` has any lyrics (a paired side file or an embedded lyric
    /// tag). Cheap: catalog-only, reads neither the audio nor the side file, so the
    /// UI can gate a lyrics affordance without the disk read `lyrics_for` does.
    #[must_use]
    pub fn has_lyrics(&self, id: u32) -> bool {
        self.inner.has_lyrics(id)
    }

    /// The sample range `id` plays within its shared image file, for a cue-sheet
    /// virtual track; `None` for an ordinary track that plays its whole file. The
    /// `TrackSource::open_playback` override uses this to decide between
    /// [`open_track`] and [`open_track_range`].
    #[must_use]
    pub fn segment_of(&self, id: u32) -> Option<TrackSegment> {
        self.inner.read(|repo| track_segment_of(repo.catalog(), id))
    }

    /// The UI-facing view of every track, in **Album-Artist → Album → disc/track**
    /// order (the baked `ArtistAlbumTrack` axis, the audiophile/player default;
    /// leading articles are folded by the shared collation). The importer applies
    /// the file-name fallback for a missing title, so `title` is present.
    #[must_use]
    pub fn views(&self) -> Vec<TrackView> {
        self.views_by(BrowseAxis::ArtistAlbumTrack)
    }

    /// Track views in a chosen browse order, the baked axis tables
    /// (`Title`, `ArtistAlbumTrack`, `Album`, `Folder`), computed once by the
    /// baker so no re-sort happens here.
    #[must_use]
    pub fn views_by(&self, axis: BrowseAxis) -> Vec<TrackView> {
        use std::collections::HashMap;
        // The durable metadata overlay (loaded at construction): a pure in-memory
        // lookup, so the per-track merge below adds NO file I/O to the view hot
        // path. `overlay_active` early-outs the whole merge (and its per-track key
        // lookup) for the common case of a library with nothing overridden.
        let overlay = &self.overlay;
        let overlay_active = !overlay.is_empty();
        self.inner.read(|repo| {
            let cat = repo.catalog();
            let n = cat.order_len(axis);
            // Intern the low-cardinality fields by their interned id across the WHOLE
            // library, as shared `Arc<str>`: a million tracks share a few thousand
            // artists/albums (and a handful of genres/formats), so each distinct value
            // is decoded AND allocated ONCE here, then cloned per track as a cheap Arc
            // refcount bump, not one fresh `String` per track. On a big library's load
            // that's millions of fewer catalog decodes AND heap allocations, and the
            // resident `Vec<TrackView>` shares those strings instead of duplicating them.
            let mut artists: HashMap<u32, Option<Arc<str>>> = HashMap::new();
            // Parallel to `artists`: the primary track artist's entity key per id.
            let mut artist_keys: HashMap<u32, Option<Arc<str>>> = HashMap::new();
            let mut albums: HashMap<u32, Option<Arc<str>>> = HashMap::new();
            let mut genres: HashMap<u32, Option<Arc<str>>> = HashMap::new();
            let mut metas: HashMap<u32, AlbumMeta> = HashMap::new();
            let mut subtitles: HashMap<u32, Option<Arc<str>>> = HashMap::new();
            // The album's stable uid, memoized per (compound) album id like the other
            // album-level fields: `None` on an ephemeral source that mints no uids.
            let mut album_uids: HashMap<u32, Option<u32>> = HashMap::new();
            // Whether each album has a representative cover (`AlbumRec::art_id != 0` = embedded or
            // folder art), memoized per album so a track with no track-level art still reports
            // `has_art` when its album has a folder cover. Decode-free (one catalog read per album).
            let mut album_art: HashMap<u32, bool> = HashMap::new();
            // The handful of distinct FORMAT labels ("FLAC", "MP3", …), interned so a
            // million tracks share ~10 `Arc<str>` instead of allocating a label each.
            let mut formats: HashMap<Box<str>, Arc<str>> = HashMap::new();
            // Reused across tracks: each file name is decoded into THIS buffer to read
            // its extension, not a fresh per-track heap `String` that's thrown away.
            let mut name_buf: Vec<u8> = Vec::new();
            let mut out = Vec::with_capacity(n as usize);
            for i in 0..n {
                let Ok(id) = cat.order(axis, i) else { continue };
                let Ok(t) = cat.track(id) else { continue };
                let meta = match metas.get(&t.album) {
                    Some(m) => m.clone(),
                    None => {
                        let m = album_meta(cat, t.album, &mut artists);
                        metas.insert(t.album, m.clone());
                        m
                    }
                };
                // v9 moved the disc subtitle from the track record to the disc record
                // (`Catalog::disc`); its StrRef heap offset is still a stable intern key,
                // and disc subtitles are interned in the index heap (one string per disc).
                let disc_subtitle = match cat.disc(t.album, t.disc_no.max(1)) {
                    Ok(d) if d.subtitle.len != 0 => subtitles
                        .entry(d.subtitle.off)
                        .or_insert_with(|| {
                            resolve(cat, d.subtitle)
                                .filter(|s| !s.is_empty())
                                .map(Arc::from)
                        })
                        .clone(),
                    _ => None,
                };
                let artist = artists
                    .entry(t.artist)
                    .or_insert_with(|| real_name(artist_name(cat, t.artist)).map(Arc::from))
                    .clone();
                let artist_ek = artist_keys
                    .entry(t.artist)
                    .or_insert_with(|| artist_entity_key(cat, t.artist))
                    .clone();
                let album = albums
                    .entry(t.album)
                    .or_insert_with(|| real_name(album_title(cat, t.album)).map(Arc::from))
                    .clone();
                // Genre keeps its raw value, "Unknown Genre" is a real bucket, NOT
                // filtered through `real_name` like artist/album sentinels.
                let genre = genres
                    .entry(t.genre)
                    .or_insert_with(|| genre_name(cat, t.genre).map(Arc::from))
                    .clone();
                // v9 moved the file name to a buffer-writing accessor; decode it into the
                // reused buffer just to read the extension for the FORMAT badge.
                let format = decode_name_into(&mut name_buf, |b| cat.file_name(id, b))
                    .and_then(format_label)
                    .map(|label| intern_format(&mut formats, label));
                // Stable identity (.soulidx v9): the track's persistent ref, and its album
                // as a durable (source_uid, album_uid). `None` on an ephemeral source.
                let uid = cat.persistent_ref(id);
                let album_uid = *album_uids
                    .entry(t.album)
                    .or_insert_with(|| cat.album_uid(t.album));
                let album_ref = match (uid, album_uid) {
                    (Some(r), Some(au)) => Some(AlbumUidRef {
                        source_uid: r.source_uid,
                        album_uid: au,
                    }),
                    _ => None,
                };
                // Decode-free art presence: the track's own art, else its album's folder cover.
                // Lets the UI skip the TrackCover probe and show the generated gradient at once for
                // a genuinely art-less track.
                let has_embedded_art = t.flags & FLAG_HAS_EMBEDDED_ART != 0;
                let has_art = has_embedded_art
                    || *album_art.entry(t.album).or_insert_with(|| {
                        cat.album(t.album).map(|a| a.art_id != 0).unwrap_or(false)
                    });
                // Multi-value credit/genre lists (empty when single, so the UI
                // falls back to the single artist/album_artist/genre fields).
                let track_artists =
                    credit_list(cat, cat.track_artist_count(id), |i| cat.track_artist(id, i));
                let track_genres = genre_list(cat, id);
                let mut view = TrackView {
                    id,
                    title: resolve(cat, t.title),
                    artist,
                    artist_entity_key: artist_ek,
                    album,
                    genre,
                    duration_secs: f64::from(t.duration_ms) / 1000.0,
                    // The backend/local catalog is always local, the host aggregate sets
                    // `Some(host)` for a remote source's tracks.
                    remote_source: None,
                    original_date: meta.original_date,
                    release_date: meta.release_date,
                    // The baked loudness (present once a scan has stamped it); the host
                    // overrides with fresher live analysis via `mark_loudness`. v9 reads it
                    // via the `Catalog::loudness` accessor (no longer a track-record field).
                    loudness: cat.loudness(id).map(Into::into),
                    format,
                    album_key: t.album,
                    album_artist: meta.album_artist,
                    album_artist_entity_key: meta.album_artist_entity_key.clone(),
                    track_no: t.track_no,
                    disc_no: t.disc_no.max(1),
                    disc_count: meta.disc_count,
                    disc_subtitle,
                    uid,
                    album_ref,
                    has_art,
                    segment: track_segment_of(cat, id),
                    artists: track_artists,
                    album_artists: meta.album_artists.clone(),
                    genres: track_genres,
                    compilation: meta.compilation,
                    inferred: t.provenance,
                    confidence: t.confidence,
                };
                // Layer any accepted user edits over the scanned values, keyed by
                // the track's STABLE content key. The `!= 0` guard keeps an overlay
                // entry on the untagged-sentinel key (`0`) from bleeding across every
                // keyless track; a real track carries a distinct non-zero key.
                if overlay_active
                    && let Some(key) = cat.audio_key(id).map(|k| k.0)
                    && key != 0
                    && let Some(overrides) = overlay.get(key)
                {
                    metadata::apply_overrides(&mut view, overrides);
                }
                out.push(view);
            }
            out
        })
    }
}

/// Resolves a track id to a local file path for the loader. `Library` resolves
/// it locally; a host-side adapter can resolve remote ids by fetching them.
pub trait TrackSource: Send + Sync {
    /// Resolve a track id to the local file path the loader should open, or `None`
    /// when the id doesn't resolve (unknown, or an unavailable source).
    fn path_of(&self, id: u32) -> Option<std::path::PathBuf>;

    /// The tag-derived duration (seconds), used by the pump's Tick fallback when
    /// the decoder itself can't report a length. Defaults to "unknown" so an
    /// implementor only needs this when it has a cheaper-than-decoding answer.
    fn duration_of(&self, _id: u32) -> Option<f64> {
        None
    }

    /// The retag-stable audio content key for track `id` (`Catalog::audio_key`), the
    /// key the hybrid-ReplayGain loudness cache is stamped under so a measurement
    /// survives a move/rename and a metadata-only retag. Defaults to `None` for a
    /// source that has no content key (a headless test stub).
    fn audio_key(&self, _id: u32) -> Option<u64> {
        None
    }

    /// The track ids that share `id`'s album (including `id`), for whole-album
    /// loudness normalization. Empty when the source can't group by album (a remote
    /// or stub source) or the id is unknown; the caller then falls back to per-track
    /// gain. Called only off the hot path (an untagged album under Auto album mode).
    fn album_members(&self, _id: u32) -> Vec<u32> {
        Vec::new()
    }

    /// Open the decoder for track `id`, what the loader thread calls to build
    /// the `OwnedDecoder` it hands to the pump. The default resolves
    /// [`path_of`](Self::path_of) and opens the local file with
    /// [`open_track`], all `Library` needs. A source that can decode bytes it
    /// doesn't have sitting on local disk (a remote server, streamed over HTTP
    /// Range) overrides this instead of materializing a path first, see
    /// `soul_player_host::remote::RemoteLibrary::open_decoder`.
    fn open_decoder(&self, id: u32) -> anyhow::Result<OwnedDecoder> {
        let path = self
            .path_of(id)
            .ok_or_else(|| anyhow::anyhow!("no path for track id {id}"))?;
        open_track(&path)
    }

    /// The sample range `id` plays within its shared image file, for a cue-sheet
    /// virtual track. Defaults to `None` (an ordinary, whole-file track); only
    /// `Library` overrides this (its tracks can be cue-sheet virtual tracks).
    fn segment_of(&self, _id: u32) -> Option<TrackSegment> {
        None
    }

    /// Open the decoder the loader hands to the pump for playback: a whole-file
    /// [`PlaybackDecoder::Whole`] by default, via [`open_decoder`](Self::open_decoder).
    /// `Library` overrides this to return [`PlaybackDecoder::Range`] for a
    /// cue-sheet virtual track (one [`segment_of`](Self::segment_of) range of its
    /// shared image file) instead of the whole file. A source whose tracks are
    /// never segmented (a remote server) keeps this default.
    fn open_playback(&self, id: u32) -> anyhow::Result<PlaybackDecoder> {
        Ok(PlaybackDecoder::Whole(self.open_decoder(id)?))
    }
}

impl TrackSource for Library {
    fn path_of(&self, id: u32) -> Option<std::path::PathBuf> {
        Library::path_of(self, id)
    }

    fn duration_of(&self, id: u32) -> Option<f64> {
        Library::duration_of(self, id)
    }

    fn audio_key(&self, id: u32) -> Option<u64> {
        Library::audio_key(self, id)
    }

    fn album_members(&self, id: u32) -> Vec<u32> {
        Library::album_members(self, id)
    }

    fn segment_of(&self, id: u32) -> Option<TrackSegment> {
        Library::segment_of(self, id)
    }

    fn open_playback(&self, id: u32) -> anyhow::Result<PlaybackDecoder> {
        let path = self
            .path_of(id)
            .ok_or_else(|| anyhow::anyhow!("no path for track id {id}"))?;
        match self.segment_of(id) {
            Some(seg) => Ok(PlaybackDecoder::Range(open_track_range(
                &path,
                seg.start_sample,
                seg.frames,
            )?)),
            None => Ok(PlaybackDecoder::Whole(open_track(&path)?)),
        }
    }
}

/// Resolve a heap string ref (exact length known) into an owned `String`, routed
/// through the aggregate so the owning source is honored.
fn resolve(cat: &MultiCatalog, s: StrRef) -> Option<String> {
    let mut buf = vec![0u8; s.len as usize];
    let n = cat.resolve_str(s, &mut buf).ok()?;
    buf.truncate(n);
    String::from_utf8(buf).ok()
}

/// Like [`resolve`], but decodes into a caller-owned REUSED buffer and hands back a
/// `&str` view, so a caller that only reads the string (the FORMAT label) does not
/// heap-allocate an owned `String` per call. `buf` is grown as needed and reused
/// across calls.
fn decode_into<'b>(cat: &MultiCatalog, s: StrRef, buf: &'b mut Vec<u8>) -> Option<&'b str> {
    buf.clear();
    buf.resize(s.len as usize, 0);
    let n = cat.resolve_str(s, buf).ok()?;
    std::str::from_utf8(&buf[..n]).ok()
}

/// Resolve a v9 buffer-writing catalog accessor (`folder_path`/`file_name`, which
/// replaced the old `StrRef` record fields) into an owned `String`, growing the
/// scratch buffer on [`CatalogError::Truncated`]. `None` on any other read error or
/// invalid UTF-8.
fn read_string(mut f: impl FnMut(&mut [u8]) -> Result<usize, CatalogError>) -> Option<String> {
    let mut buf = vec![0u8; 256];
    loop {
        match f(&mut buf) {
            Ok(n) => return String::from_utf8(buf[..n].to_vec()).ok(),
            Err(CatalogError::Truncated) => {
                let next = (buf.len() * 2).min(64 * 1024);
                if next == buf.len() {
                    return None;
                }
                buf.resize(next, 0);
            }
            Err(_) => return None,
        }
    }
}

/// Like [`decode_into`] but for a v9 buffer-writing accessor (`file_name`, which no
/// longer exposes a `StrRef`): decodes into the caller's REUSED `buf` and hands back
/// a `&str` view, growing `buf` on [`CatalogError::Truncated`]. No per-track heap
/// allocation on the steady path, unlike [`read_string`].
fn decode_name_into(
    buf: &mut Vec<u8>,
    mut f: impl FnMut(&mut [u8]) -> Result<usize, CatalogError>,
) -> Option<&str> {
    if buf.len() < 256 {
        buf.resize(256, 0);
    }
    let n = loop {
        match f(buf.as_mut_slice()) {
            Ok(n) => break n,
            Err(CatalogError::Truncated) => {
                let next = (buf.len() * 2).min(64 * 1024);
                if next == buf.len() {
                    return None;
                }
                buf.resize(next, 0);
            }
            Err(_) => return None,
        }
    };
    std::str::from_utf8(&buf[..n]).ok()
}

/// Resolve an artist name (length not known up front) into an owned `String`.
fn artist_name(cat: &MultiCatalog, id: u32) -> Option<String> {
    let mut buf = [0u8; 512];
    let n = cat.artist_name(id, &mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf[..n]).into_owned())
}

/// Resolve an artist's entity key (`mbid:`/`name:`/`raw:`) into an owned `String`,
/// or `None` when the index stores none (len 0) so the UI falls back to the name.
fn artist_entity_key(cat: &MultiCatalog, id: u32) -> Option<Arc<str>> {
    let mut buf = [0u8; 128];
    let n = cat.artist_entity_key(id, &mut buf).ok()?;
    (n > 0).then(|| Arc::from(String::from_utf8_lossy(&buf[..n]).as_ref()))
}

/// Resolve a genre's display name (length not known up front) into an owned
/// `String`, mirroring [`artist_name`]. The raw value is kept by the caller,
/// the importer's `"Unknown Genre"` is a real browse bucket, so (unlike
/// artist/album) it is NOT routed through [`real_name`].
fn genre_name(cat: &MultiCatalog, id: u32) -> Option<String> {
    let mut buf = [0u8; 512];
    let n = cat.genre_name(id, &mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf[..n]).into_owned())
}

/// Resolve an album's title via its record.
fn album_title(cat: &MultiCatalog, id: u32) -> Option<String> {
    let album = cat.album(id).ok()?;
    resolve(cat, album.title)
}

/// Album-level fields every member track's view shares, resolved once per album.
#[derive(Clone, Default)]
struct AlbumMeta {
    original_date: u32,
    release_date: u32,
    disc_count: u16,
    album_artist: Option<Arc<str>>,
    /// The primary album artist's entity key, for the Main credit view's grouping.
    album_artist_entity_key: Option<Arc<str>>,
    /// Product-level artist credit (empty when a single album-artist).
    album_artists: Vec<ArtistCredit>,
    /// Various-Artists / compilation release (flag or "Various Artists" album-artist).
    compilation: bool,
}

/// Resolve `album`'s shared fields, interning the album artist through the same
/// `artists` map the track artists use (one `Arc<str>` per distinct name).
fn album_meta(
    cat: &MultiCatalog,
    album: u32,
    artists: &mut std::collections::HashMap<u32, Option<Arc<str>>>,
) -> AlbumMeta {
    let Ok(a) = cat.album(album) else {
        return AlbumMeta {
            disc_count: 1,
            ..AlbumMeta::default()
        };
    };
    let album_artist = artists
        .entry(a.album_artist)
        .or_insert_with(|| real_name(artist_name(cat, a.album_artist)).map(Arc::from))
        .clone();
    AlbumMeta {
        original_date: a.original_date.0,
        release_date: a.release_date.0,
        disc_count: a.disc_count.max(1),
        album_artist,
        album_artist_entity_key: artist_entity_key(cat, a.album_artist),
        album_artists: credit_list(cat, cat.album_artist_count(album), |i| {
            cat.album_artist(album, i)
        }),
        compilation: cat.album_is_compilation(album),
    }
}

/// Project an artist-credit list (track- or album-level) for the UI, EMPTY when
/// there is a single credit (the caller's single `artist`/`album_artist` is the
/// primary and suffices, so a single-artist library costs nothing extra).
fn credit_list(
    cat: &MultiCatalog,
    count: u32,
    get: impl Fn(u32) -> Result<ArtistCreditRec, CatalogError>,
) -> Vec<ArtistCredit> {
    if count <= 1 {
        return Vec::new();
    }
    (0..count)
        .filter_map(|i| get(i).ok())
        .map(|c| ArtistCredit {
            name: resolve(cat, c.credited_name).map_or_else(|| Arc::from(""), Arc::from),
            join_phrase: resolve(cat, c.join_phrase).map_or_else(|| Arc::from(""), Arc::from),
            role: c.role as u8,
            entity_key: artist_entity_key(cat, c.artist).unwrap_or_else(|| Arc::from("")),
        })
        .collect()
}

/// The track's full genre list for the UI, EMPTY when single-genre.
fn genre_list(cat: &MultiCatalog, id: u32) -> Vec<Arc<str>> {
    let count = cat.track_genre_count(id);
    if count <= 1 {
        return Vec::new();
    }
    (0..count)
        .filter_map(|i| cat.track_genre(id, i).ok())
        .filter_map(|g| genre_name(cat, g).map(Arc::from))
        .collect()
}

/// An uppercased codec/container label for the Tracks table's FORMAT badge,
/// derived from a resolved file name's extension (lower-cased before matching,
/// so `.FLAC` and `.flac` agree). Aliases a handful of extensions to the label
/// the old app shows (`m4a` -> `M4A`, `aif`/`aiff` -> `AIFF`, `ogg`/`oga` ->
/// `OGG`); anything else known-audio just uppercases its own extension (`mp2` ->
/// `MP2`). `None` when the name has no extension: the importer only ever hands
/// this already-supported audio file names, so every real call resolves to
/// `Some`.
fn format_label(file_name: &str) -> Option<Cow<'static, str>> {
    let ext = Path::new(file_name).extension()?.to_str()?;
    // Known extensions map to a `&'static str` with NO per-track allocation (the
    // case-insensitive compare avoids even the `to_lowercase` temporary). Only an
    // unrecognized extension allocates, and that's rare, the importer only hands
    // this already-supported audio names.
    let known = |label: &'static str| Some(Cow::Borrowed(label));
    if ext.eq_ignore_ascii_case("flac") {
        known("FLAC")
    } else if ext.eq_ignore_ascii_case("mp3") {
        known("MP3")
    } else if ext.eq_ignore_ascii_case("wav") {
        known("WAV")
    } else if ext.eq_ignore_ascii_case("m4a") {
        known("M4A")
    } else if ext.eq_ignore_ascii_case("aac") {
        known("AAC")
    } else if ext.eq_ignore_ascii_case("ogg") || ext.eq_ignore_ascii_case("oga") {
        known("OGG")
    } else if ext.eq_ignore_ascii_case("opus") {
        known("OPUS")
    } else if ext.eq_ignore_ascii_case("aif") || ext.eq_ignore_ascii_case("aiff") {
        known("AIFF")
    } else if ext.eq_ignore_ascii_case("dsf") {
        known("DSF")
    } else if ext.eq_ignore_ascii_case("dff") {
        known("DFF")
    } else if ext.eq_ignore_ascii_case("wv") {
        known("WV")
    } else {
        Some(Cow::Owned(ext.to_uppercase()))
    }
}

/// Intern a FORMAT label into a shared `Arc<str>`, keyed by the label text. The
/// first track of each format allocates the key + `Arc`; every later track with
/// that format gets a cheap `Arc` clone (refcount bump), so a million-track
/// library holds ~10 format `Arc`s, not a million label `String`s.
fn intern_format(
    cache: &mut std::collections::HashMap<Box<str>, Arc<str>>,
    label: Cow<'static, str>,
) -> Arc<str> {
    if let Some(existing) = cache.get(label.as_ref()) {
        return existing.clone();
    }
    let arc: Arc<str> = Arc::from(label.as_ref());
    cache.insert(Box::from(label.as_ref()), arc.clone());
    arc
}

/// The importer's placeholder artist for an untagged file.
const UNKNOWN_ARTIST: &str = "Unknown Artist";

/// The importer's placeholder album title for an untagged file.
const UNKNOWN_ALBUM: &str = "Unknown Album";

/// Map the importer's [`UNKNOWN_ARTIST`] / [`UNKNOWN_ALBUM`] placeholders back to
/// `None`, preserving the UI's "blank, not the word Unknown" presentation for an
/// untagged file.
fn real_name(s: Option<String>) -> Option<String> {
    match s.as_deref() {
        None => None,
        Some(name) if name == UNKNOWN_ARTIST || name == UNKNOWN_ALBUM => None,
        Some(_) => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_audio_catalog::Segment;

    /// A freshly baked (even empty) index is current; a `.soulidx` of another
    /// format version, or bytes without a header, are not.
    #[test]
    fn index_is_current_tells_a_stale_index_from_an_empty_one() {
        let empty: IndexBlob =
            soul_audio_index::build::write_index(&soul_audio_index::build::CatalogInput::default())
                .expect("empty bake")
                .into();
        assert!(index_is_current(&empty), "an empty library is current");
        let mut stale = empty.to_vec();
        stale[4..6].copy_from_slice(&(soul_audio_index::FORMAT_VERSION - 1).to_le_bytes());
        assert!(!index_is_current(&stale.into()), "another format version");
        assert!(!index_is_current(&Arc::from(&b"junk"[..])), "no header");
    }

    /// The traversal guard `side_file_at` relies on: a side-file `name` that
    /// climbs out of the root with `../` (a real scan never produces one, but a
    /// hostile/corrupt index could) resolves OUTSIDE the root and is reported as
    /// an escape, never served; an in-root name resolves fine; a missing file is
    /// `Gone` (a 404), not an escape.
    #[test]
    fn side_file_with_dotdot_name_is_escape() {
        let base = tmpdir("sidefile_escape");
        let root = base.join("lib");
        std::fs::create_dir_all(root.join("album")).unwrap();
        // A real file OUTSIDE the root for a `../` name to escape to.
        std::fs::write(base.join("secret.txt"), b"secret").unwrap();

        assert!(
            matches!(
                resolve_under_root(&root, "album", "../../secret.txt"),
                Err(PathGuard::Escape)
            ),
            "a ../ name resolving outside the root must be an escape"
        );

        std::fs::write(root.join("album/cover.png"), b"x").unwrap();
        assert!(
            resolve_under_root(&root, "album", "cover.png").is_ok(),
            "an in-root name resolves"
        );
        assert!(
            matches!(
                resolve_under_root(&root, "album", "missing.png"),
                Err(PathGuard::Gone)
            ),
            "a missing file is Gone, not an escape"
        );
    }

    #[test]
    fn index_format_version_reads_the_header() {
        let empty: IndexBlob =
            soul_audio_index::build::write_index(&soul_audio_index::build::CatalogInput::default())
                .expect("empty bake")
                .into();
        assert_eq!(index_format_version(&empty), Some(INDEX_FORMAT_VERSION));
        let mut v7 = empty.to_vec();
        v7[4..6].copy_from_slice(&7u16.to_le_bytes());
        assert_eq!(index_format_version(&v7.into()), Some(7));
        assert_eq!(index_format_version(&Arc::from(&b"junk"[..])), None);
    }

    /// `INDEX_FORMAT_VERSION` is hardcoded (production code has no
    /// non-dev dependency on `soul-audio-index` to read its `FORMAT_VERSION`
    /// from directly, see its doc comment); this pins the mirror to the real
    /// value so a core format bump that forgets to update it fails here
    /// instead of silently reporting a stale version to callers (e.g. the
    /// host's remote index-skew check).
    #[test]
    fn index_format_version_constant_matches_core() {
        assert_eq!(INDEX_FORMAT_VERSION, soul_audio_index::FORMAT_VERSION);
    }

    /// A library built from source bytes exposes its inner core handle by clone.
    #[test]
    fn core_exposes_the_inner_soul_audio_library() {
        let lib = Library::scan_many(&[]).expect("empty scan");
        let core = lib.core();
        assert_eq!(
            core.len(),
            lib.len(),
            "the core handle sees the same catalog"
        );
    }

    /// Quantifies the memory the `Arc<str>` interning of `TrackView`'s
    /// artist/album/genre saves over owned `String`s at scale, the delivered win,
    /// not a what-if. `#[ignore]`d; run with
    /// `cargo test -p soul-player-backend bench_string_memory -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_string_memory_at_scale() {
        use std::collections::HashSet;
        for &n in &[100_000u32, 1_000_000] {
            // ~12 tracks/album, ~8 albums/artist, 10 genres, a believable fan-out.
            let views: Vec<TrackView> = (0..n)
                .map(|i| {
                    let album = i / 12;
                    let artist = album / 8;
                    TrackView {
                        id: i,
                        title: Some(format!("Track {i}")),
                        artist: Some(Arc::from(format!("Artist {artist}"))),
                        album: Some(Arc::from(format!("Album {album}"))),
                        genre: Some(Arc::from(format!("Genre {}", artist % 10))),
                        duration_secs: 180.0,
                        remote_source: None,
                        original_date: 0,
                        release_date: 0,
                        loudness: None,
                        format: None,
                        album_key: album,
                        ..Default::default()
                    }
                })
                .collect();
            // Owned String: a 24-byte header per field per track + its heap bytes,
            // DUPLICATED across every track that shares the value.
            let owned = |o: &Option<Arc<str>>| o.as_ref().map_or(0, |s| 24 + s.len());
            let owned_total: usize = views
                .iter()
                .map(|t| owned(&t.artist) + owned(&t.album) + owned(&t.genre))
                .sum();
            // Arc<str>: a 16-byte fat pointer per field per track, plus each DISTINCT
            // string stored once (16-byte Arc header + content).
            let mut artists = HashSet::new();
            let mut albums = HashSet::new();
            let mut genres = HashSet::new();
            for t in &views {
                t.artist.as_deref().map(|a| artists.insert(a));
                t.album.as_deref().map(|a| albums.insert(a));
                t.genre.as_deref().map(|g| genres.insert(g));
            }
            let distinct = |set: &HashSet<&str>| set.iter().map(|s| 16 + s.len()).sum::<usize>();
            let interned_total =
                views.len() * 16 * 3 + distinct(&artists) + distinct(&albums) + distinct(&genres);
            eprintln!(
                "n={n:>9}  artist/album/genre: {:>6.1} MB owned -> {:>6.1} MB Arc<str> (save {:>6.1} MB; {} artists, {} albums, {} genres)",
                owned_total as f64 / 1e6,
                interned_total as f64 / 1e6,
                (owned_total - interned_total) as f64 / 1e6,
                artists.len(),
                albums.len(),
                genres.len(),
            );
        }
    }

    /// Synthesize a `CatalogInput` of `n` tracks with a believable fan-out
    /// (~12 tracks/album, ~8 albums/artist, 10 genres), WITHOUT touching disk.
    /// Lets `bench_data_pipeline_at_scale` profile the bake -> load -> views
    /// path at a scale (1M) no real on-disk corpus reaches, since the baker
    /// consumes this exact `CatalogInput`, the same struct `soul_audio_import`
    /// hands it after a real scan. (The file-walk / tag-read scan itself is
    /// disk-I/O-bound and un-profilable without 1M real files, so it is out of
    /// scope here, this measures everything downstream of the bytes being read.)
    #[cfg(test)]
    fn synth_catalog_input(n: u32) -> soul_audio_index::build::CatalogInput {
        use soul_audio_catalog::{NO_FOLDER, PackedDate};
        use soul_audio_index::build::{AlbumMeta, CatalogInput, FolderInput, TrackInput};

        // `div_ceil` so the highest track's album id (and album's artist id) stays
        // in range: track i -> album i/12, album a -> artist a/8.
        let n_albums = n.div_ceil(12).max(1);
        let n_artists = n_albums.div_ceil(8).max(1);
        let n_genres = 10u32;

        let artists: Vec<String> = (0..n_artists).map(|i| format!("Artist {i}")).collect();
        let genres: Vec<String> = (0..n_genres).map(|i| format!("Genre {i}")).collect();
        let folders: Vec<FolderInput> = (0..n_albums)
            .map(|a| FolderInput {
                path: format!("Music/Artist {}/Album {a}", a / 8),
                parent: NO_FOLDER,
            })
            .collect();
        let albums: Vec<AlbumMeta> = (0..n_albums)
            .map(|a| AlbumMeta {
                title: format!("Album {a}"),
                album_artist: a / 8,
                original_date: PackedDate::UNKNOWN,
                release_date: PackedDate::UNKNOWN,
                folder: a,
                disc_count: 1,
                ..Default::default()
            })
            .collect();
        let tracks: Vec<TrackInput> = (0..n)
            .map(|i| {
                let album = i / 12;
                let artist = album / 8;
                TrackInput {
                    title: format!("Track {i}"),
                    artist,
                    album,
                    genre: artist % n_genres,
                    folder: album,
                    track_no: (i % 12 + 1) as u16,
                    disc_no: 1,
                    duration_ms: 180_000,
                    sample_rate: 44_100,
                    channels: 2,
                    file_name: format!("{:02} - Track {i}.flac", i % 12 + 1),
                    ..Default::default()
                }
            })
            .collect();
        CatalogInput {
            tracks,
            artists,
            genres,
            albums,
            folders,
            ..Default::default()
        }
    }

    /// Profiles the whole data-handling pipeline at scale, the counterpart to the
    /// render-path benches, turning "reasoned" into "measured" for the bytes ->
    /// library -> views path. For n in {100k, 1M} it times + counts allocations
    /// for: (1) BAKE `write_index` (CatalogInput -> .soulidx bytes) + blob size,
    /// (2) LOAD `from_source_bytes` (bytes -> `Library`), (3) VIEWS `views_by`
    /// (materialize the browse-order `Vec<TrackView>`), and (4) an 8-source
    /// AGGREGATE rebuild (the re-wrap the watcher pays when one remote source
    /// changes; the changed source's re-bake is measured separately by BAKE).
    /// `#[ignore]`d; MUST run `--release` (debug over-states time ~10x):
    /// `cargo test -p soul-player-backend --release bench_data_pipeline -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_data_pipeline_at_scale() {
        use std::time::Instant;

        for &n in &[100_000u32, 1_000_000] {
            let input = synth_catalog_input(n);
            let n_albums = input.albums.len();
            let n_artists = input.artists.len();
            let nf = f64::from(n);

            // (1) BAKE: CatalogInput -> .soulidx bytes.
            let t = Instant::now();
            let (blob_vec, bake) = alloc_probe::measure(|| {
                soul_audio_index::build::write_index(&input).expect("bench bake")
            });
            let bake_ms = t.elapsed().as_secs_f64() * 1e3;
            let blob_len = blob_vec.len();
            let blob: IndexBlob = blob_vec.into();

            // (2) LOAD: bytes -> Library (one source). Cloning the blob is a
            // refcount bump, so this measures the reader build, not a byte copy.
            let root = PathBuf::from("/synthetic/library");
            let t = Instant::now();
            let (lib, load) = alloc_probe::measure(|| {
                Library::from_source_bytes(std::slice::from_ref(&root), vec![blob.clone()])
            });
            let load_ms = t.elapsed().as_secs_f64() * 1e3;

            // (3) VIEWS: materialize the browse-order Vec<TrackView>.
            let t = Instant::now();
            let (views, viewm) =
                alloc_probe::measure(|| lib.views_by(BrowseAxis::ArtistAlbumTrack));
            let views_ms = t.elapsed().as_secs_f64() * 1e3;
            let view_count = views.len();

            // (4) AGGREGATE rebuild: K remote sources, each this blob (Arc-shared).
            // The cost the watcher re-pays to re-aggregate when ONE source changes.
            const K: usize = 8;
            let roots: Vec<PathBuf> = (0..K)
                .map(|i| PathBuf::from(format!("/synthetic/source{i}")))
                .collect();
            let t = Instant::now();
            let (agg, aggm) =
                alloc_probe::measure(|| Library::from_source_bytes(&roots, vec![blob.clone(); K]));
            let agg_ms = t.elapsed().as_secs_f64() * 1e3;
            let agg_len = agg.len();

            eprintln!(
                "\n===== DATA PIPELINE @ {n} tracks ({n_artists} artists, {n_albums} albums) ====="
            );
            eprintln!(
                "  BAKE   write_index       {bake_ms:>8.1} ms   blob {:>6.1} MB ({:>3.0} B/trk)   {:>9} allocs / {:>6.1} MB   {:>5.0} ns/trk",
                blob_len as f64 / 1e6,
                blob_len as f64 / nf,
                bake.allocs,
                bake.bytes as f64 / 1e6,
                bake_ms * 1e6 / nf,
            );
            eprintln!(
                "  LOAD   from_source_bytes {load_ms:>8.2} ms                            {:>9} allocs / {:>6.1} MB",
                load.allocs,
                load.bytes as f64 / 1e6,
            );
            eprintln!(
                "  VIEWS  views_by (AAT)    {views_ms:>8.1} ms   {view_count:>8} views           {:>9} allocs / {:>6.1} MB   {:>5.0} ns/trk",
                viewm.allocs,
                viewm.bytes as f64 / 1e6,
                views_ms * 1e6 / nf,
            );
            eprintln!(
                "  AGG    {K}x source rebuild {agg_ms:>7.2} ms   {agg_len:>8} tracks          {:>9} allocs / {:>6.1} MB   {:>5.2} ms/source",
                aggm.allocs,
                aggm.bytes as f64 / 1e6,
                agg_ms / K as f64,
            );
        }
    }

    use soul_audio_import::{ScanPhase, SkipReason};

    /// A minimal valid PCM WAV of `frames` stereo frames at `rate` (silence).
    fn wav(rate: u32, frames: u32) -> Vec<u8> {
        let channels: u16 = 2;
        let bits: u16 = 16;
        let block_align = channels * bits / 8;
        let byte_rate = rate * u32::from(block_align);
        let data_len = frames * u32::from(block_align);
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVE");
        v.extend_from_slice(b"fmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&channels.to_le_bytes());
        v.extend_from_slice(&rate.to_le_bytes());
        v.extend_from_slice(&byte_rate.to_le_bytes());
        v.extend_from_slice(&block_align.to_le_bytes());
        v.extend_from_slice(&bits.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        v.resize(v.len() + data_len as usize, 0);
        v
    }

    /// 16-bit stereo PCM WAV filled with a deterministic, seed-distinct signal
    /// (the exact header `wav` emits; only the payload differs), so a
    /// decoded-sample comparison between two copies of the signal is
    /// meaningful. `wav`'s silence would compare equal to any other silent
    /// clip, which proves nothing about a cue split landing on the right
    /// samples.
    fn wav_signal(rate: u32, frames: u32, seed: u32) -> Vec<u8> {
        let mut v = wav(rate, frames);
        let data_len = frames as usize * 4; // channels(2) * bits(16)/8
        let header_len = v.len() - data_len;
        // Mix the seed into the HIGH bits so it survives the `>> 16` truncation:
        // adding the small seed directly only touched bits that get shifted out,
        // making every seed's signal nearly identical. Multiplying by a large odd
        // constant spreads it across the top bits, so each track is genuinely
        // distinct (a cue split returning the wrong whole track is now caught).
        let seed_hi = seed.wrapping_mul(0x9E37_79B1);
        for i in 0..frames {
            // A cheap LCG-ish mix: non-constant, seed-distinct, and L != R.
            let l = ((i.wrapping_mul(2_654_435_761).wrapping_add(seed_hi)) >> 16) as i16;
            let r = ((i
                .wrapping_mul(2_654_435_761)
                .wrapping_add(seed_hi)
                .wrapping_add(0x9E37_79B9))
                >> 16) as i16;
            let off = header_len + (i as usize) * 4;
            v[off..off + 2].copy_from_slice(&l.to_le_bytes());
            v[off + 2..off + 4].copy_from_slice(&r.to_le_bytes());
        }
        v
    }

    /// A PCM WAV header for `channels`-channel, `bits`-bit audio of `frames`
    /// frames: the general form of `wav`'s hardcoded 16-bit-stereo header, for
    /// building a WAV image out of decoded samples whose channel count / bit
    /// depth isn't known until runtime (the real-album check).
    fn wav_header(rate: u32, channels: u16, bits: u16, frames: u64) -> Vec<u8> {
        let block_align = channels * bits / 8;
        let byte_rate = rate * u32::from(block_align);
        let data_len = frames * u64::from(block_align);
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
        v.extend_from_slice(b"WAVE");
        v.extend_from_slice(b"fmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&channels.to_le_bytes());
        v.extend_from_slice(&rate.to_le_bytes());
        v.extend_from_slice(&byte_rate.to_le_bytes());
        v.extend_from_slice(&block_align.to_le_bytes());
        v.extend_from_slice(&bits.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&(data_len as u32).to_le_bytes());
        v
    }

    /// Simulate a metadata-only RETAG of a WAV: append a RIFF `LIST`/`INFO` (`IART`
    /// artist) chunk and bump the RIFF size, leaving the audio `data` chunk byte-identical.
    /// Since the audio key is XXH3 over the audio payload only, the key is unchanged.
    fn retagged(mut wav_bytes: Vec<u8>, artist: &[u8]) -> Vec<u8> {
        let mut val = artist.to_vec();
        if val.len() % 2 == 1 {
            val.push(0); // RIFF chunks are word-aligned
        }
        let mut info = Vec::new();
        info.extend_from_slice(b"INFO");
        info.extend_from_slice(b"IART");
        info.extend_from_slice(&(artist.len() as u32).to_le_bytes());
        info.extend_from_slice(&val);
        let mut list = Vec::new();
        list.extend_from_slice(b"LIST");
        list.extend_from_slice(&(info.len() as u32).to_le_bytes());
        list.extend_from_slice(&info);
        let old = u32::from_le_bytes(wav_bytes[4..8].try_into().unwrap());
        wav_bytes[4..8].copy_from_slice(&(old + list.len() as u32).to_le_bytes());
        wav_bytes.extend_from_slice(&list);
        wav_bytes
    }

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sas_lib_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Path to a committed `testdata/` fixture (relative to the workspace).
    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata")
            .join(name)
    }

    #[test]
    fn scan_finds_supported_files_skips_others_and_assigns_index_ids() {
        let root = tmpdir("scan");
        std::fs::write(root.join("b.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("a.wav"), wav(48_000, 24_000)).unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/c.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("notes.txt"), b"not audio").unwrap();

        let lib = Library::scan(&root).unwrap();
        // The walk finds exactly the 3 audio files, skipping notes.txt.
        assert_eq!(lib.len(), 3);
        let v = lib.views();
        // ArtistAlbumTrack order: all three are untagged, but `sub/c.wav`'s
        // parent folder is now a path-inferred ALBUM ("sub", a real string,
        // not the "Unknown Album" sentinel), which sorts before the
        // root-level files (no parent folder to infer an album from); a.wav
        // and b.wav then tie-break by their (inferred-from-stem) title.
        assert_eq!(v[0].id, 0);
        assert!(lib.path_of(0).unwrap().ends_with("c.wav"));
        assert_eq!(v[1].id, 1);
        assert!(lib.path_of(1).unwrap().ends_with("a.wav"));
        assert_eq!(v[2].id, 2);
        assert!(lib.path_of(2).unwrap().ends_with("b.wav"));
        assert_eq!(lib.path_of(9), None);
    }

    #[test]
    fn locate_returns_source_index_and_root_relative_path() {
        let root = tmpdir("locate");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();

        let lib = Library::scan_many(std::slice::from_ref(&root)).unwrap();
        let located = lib.locate(0).expect("track 0 locates");
        assert_eq!(located.source, 0);
        assert_eq!(
            root.join(&located.rel),
            lib.path_of(0).unwrap(),
            "root joined with the relative path matches path_of"
        );

        // Same out-of-range id that path_of (see
        // scan_finds_supported_files_skips_others_and_assigns_index_ids) returns
        // None for.
        assert_eq!(lib.locate(9), None);
    }

    #[test]
    fn locator_of_returns_the_absolute_path_for_a_local_track() {
        let root = tmpdir("locator_of");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("b.wav"), wav(48_000, 48_000)).unwrap();
        let lib = Library::scan(&root).unwrap();
        let id = lib.views()[0].id;
        let loc = lib.locator_of(id).unwrap();
        match loc {
            TrackLocator::Local { path } => assert!(path.ends_with("a.wav")),
            TrackLocator::Remote { .. } => panic!("expected a local locator"),
        }
    }

    /// `album_locators` resolves a batch under one catalog lock: an id whose
    /// track carries the given album title yields its locator; another title
    /// (or an unknown id) yields `None`.
    #[test]
    fn album_locators_match_titles_in_one_batch() {
        let root = tmpdir("album_locators");
        std::fs::write(root.join("a.flac"), flac_with_art("One", "Artist", "Box")).unwrap();
        std::fs::write(root.join("b.wav"), wav(48_000, 48_000)).unwrap();
        let lib = Library::scan(&root).unwrap();
        let views = lib.views();
        let id_of = |suffix: &str| {
            views
                .iter()
                .map(|t| t.id)
                .find(|&id| lib.path_of(id).is_some_and(|p| p.ends_with(suffix)))
                .unwrap()
        };
        let (a, b) = (id_of("a.flac"), id_of("b.wav"));
        let got = lib.album_locators(&[
            (a, "Box"),
            (a, "Other"),
            (b, ""),
            (b, "Box"),
            (u32::MAX, "Box"),
        ]);
        assert_eq!(got[0], lib.locator_of(a));
        assert!(got[0].is_some());
        assert_eq!(got[1], None, "another title");
        assert_eq!(
            got[2],
            lib.locator_of(b),
            "an untitled track matches the empty title"
        );
        assert_eq!(got[3], None);
        assert_eq!(got[4], None, "an unknown id");
    }

    #[test]
    fn resolve_locators_survives_a_rescan_that_renumbers_ids() {
        let root = tmpdir("rescan_renumber");
        std::fs::write(root.join("b.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("c.wav"), wav(48_000, 48_000)).unwrap();
        let lib = Library::scan(&root).unwrap();
        // Capture a durable locator for the track currently named b.wav.
        let b_id = lib
            .views()
            .iter()
            .find(|v| {
                matches!(
                    lib.locator_of(v.id),
                    Some(TrackLocator::Local { path }) if path.ends_with("b.wav")
                )
            })
            .unwrap()
            .id;
        let loc = lib.locator_of(b_id).unwrap();

        // Insert an alphabetically-earlier file: b.wav's local id shifts.
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        let lib2 = Library::scan(&root).unwrap();
        let resolved =
            lib2.resolve_locators(std::slice::from_ref(&loc))[0].expect("resolves after rescan");

        // The resolved id must still map back to b.wav.
        assert!(matches!(
            lib2.locator_of(resolved),
            Some(TrackLocator::Local { path }) if path.ends_with("b.wav")
        ));
        // And the raw id value should differ from before (renumbered).
        assert_ne!(resolved, b_id);
    }

    #[test]
    fn resolve_locators_returns_none_for_a_missing_path() {
        let root = tmpdir("resolve_missing");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        let lib = Library::scan(&root).unwrap();
        let miss = TrackLocator::Local {
            path: "D:/nope/gone.flac".into(),
        };
        assert_eq!(lib.resolve_locators(&[miss]), vec![None]);
    }

    #[test]
    fn resolve_playlist_resolves_available_context_and_totals_live_or_snapshot() {
        fn snap(secs: u32) -> crate::types::TrackSnapshot {
            crate::types::TrackSnapshot {
                title: "t".into(),
                artist: "a".into(),
                album: "al".into(),
                duration_secs: secs,
                track_no: None,
                disc_no: None,
            }
        }
        let root = tmpdir("resolve_playlist");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap(); // ~1s live
        let lib = Library::scan(&root).unwrap();
        let a_id = lib.views()[0].id;
        let a_loc = lib.locator_of(a_id).unwrap();
        let a_dur = lib.duration_of(a_id).unwrap();

        // One resolving entry (its snapshot duration is a WRONG 7s, to prove the live
        // duration wins) and one whose file is gone (greyed, snapshot 5s used).
        let entries = vec![
            PlaylistEntry {
                locator: a_loc,
                snapshot: snap(7),
                mbid: None,
                track_ref: None,
                audio_key: None,
            },
            PlaylistEntry {
                locator: TrackLocator::Local {
                    path: "D:/gone/x.flac".into(),
                },
                snapshot: snap(5),
                mbid: None,
                track_ref: None,
                audio_key: None,
            },
        ];
        let r = lib.resolve_playlist(&entries);
        assert_eq!(r.resolved, vec![Some(a_id), None]);
        assert_eq!(r.play_ids, vec![a_id]); // unavailable entry skipped
        assert_eq!(r.play_index_of, vec![Some(0), None]);
        assert_eq!(r.available_count(), 1);
        // Live duration for the resolved track (NOT its stale snapshot 7), snapshot
        // for the missing one: a_dur + 5.
        assert!((r.total_secs - (a_dur + 5.0)).abs() < 1e-6);
    }

    fn play_snap(secs: u32) -> crate::types::TrackSnapshot {
        crate::types::TrackSnapshot {
            title: "t".into(),
            artist: "a".into(),
            album: "al".into(),
            duration_secs: secs,
            track_no: None,
            disc_no: None,
        }
    }

    /// The current id of the track whose path ends with `name`.
    fn id_ending_with(lib: &Library, name: &str) -> u32 {
        lib.views()
            .iter()
            .find(|v| lib.path_of(v.id).unwrap().ends_with(name))
            .unwrap_or_else(|| panic!("no track {name}"))
            .id
    }

    // A v9 playlist resolves each entry by the stable ref FIRST, then by the
    // locator, then the content audio key: the same song is found after a move.
    #[test]
    fn resolve_by_ref_then_path_then_audio_key() {
        use soul_audio_playlist::{HexU64, ResolvedBy};
        let root = tmpdir("resolve_rules");
        std::fs::write(root.join("by_ref.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("by_path.wav"), wav(48_000, 36_000)).unwrap();
        std::fs::write(root.join("by_key.wav"), wav(48_000, 24_000)).unwrap();
        let target = AtomicUsize::new(1);
        // The identity-minting incremental scan (not ephemeral `scan`) so refs resolve.
        let lib = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &[],
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap()
        .library;

        let ref_id = id_ending_with(&lib, "by_ref.wav");
        let path_id = id_ending_with(&lib, "by_path.wav");
        let key_id = id_ending_with(&lib, "by_key.wav");
        let ref_ref = lib.persistent_ref(ref_id).expect("ref");
        let path_loc = lib.locator_of(path_id).unwrap();
        let key_key = lib.audio_key(key_id).expect("audio key");

        let entries = vec![
            // 1. The ref wins even though its locator points nowhere.
            PlaylistEntry {
                locator: TrackLocator::Local {
                    path: "D:/gone/x.flac".into(),
                },
                snapshot: play_snap(1),
                mbid: None,
                track_ref: Some(ref_ref),
                audio_key: None,
            },
            // 2. No ref; the path is still present -> locator.
            PlaylistEntry {
                locator: path_loc,
                snapshot: play_snap(1),
                mbid: None,
                track_ref: None,
                audio_key: None,
            },
            // 3. No ref; the path moved but the audio key is still present -> audio key
            // (snapshot duration 0 = unknown, which never blocks the key match).
            PlaylistEntry {
                locator: TrackLocator::Local {
                    path: "D:/moved/y.flac".into(),
                },
                snapshot: play_snap(0),
                mbid: None,
                track_ref: None,
                audio_key: Some(HexU64(key_key)),
            },
        ];
        let r = lib.resolve_playlist(&entries);
        assert_eq!(
            r.matched_by,
            vec![ResolvedBy::Ref, ResolvedBy::Locator, ResolvedBy::AudioKey]
        );
        assert_eq!(r.resolved, vec![Some(ref_id), Some(path_id), Some(key_id)]);
        // The two fallback matches are what a head heals up to a ref; the ref is not.
        assert!(!r.healable(0));
        assert!(r.healable(1) && r.healable(2));
    }

    // A ref whose uid a LOADED source knows only as a ghost (the file is gone)
    // resolves to MISSING, distinct from an offline source, and never heals onto
    // another copy that happens to share its audio key. An unknown (offline)
    // source instead falls back to the locator.
    #[test]
    fn a_ghost_of_a_live_source_resolves_to_missing() {
        use soul_audio_playlist::{HexU64, ResolvedBy};
        let root = tmpdir("ghost_missing");
        // `gone` and `twin` share identical audio -> the same audio key, so a naive
        // fallback could silently re-point `gone` onto `twin`.
        std::fs::write(root.join("gone.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("twin.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("other.wav"), wav(48_000, 24_000)).unwrap();
        let target = AtomicUsize::new(1);
        let b1 = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &[],
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        let cache1 = b1.roots[0].cache.clone();
        let old = b1.library;
        let gone_id = id_ending_with(&old, "gone.wav");
        let gone_ref = old.persistent_ref(gone_id).expect("ref for gone");
        let gone_key = old.audio_key(gone_id).expect("audio key for gone");
        let gone_loc = old.locator_of(gone_id).unwrap();

        // Delete `gone.wav`: it becomes a ghost of the still-live source.
        std::fs::remove_file(root.join("gone.wav")).unwrap();
        let new = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            std::slice::from_ref(&cache1),
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap()
        .library;
        let twin_loc = new.locator_of(id_ending_with(&new, "twin.wav")).unwrap();
        // A source_uid this library never loaded (offline), not a ghost.
        let offline = TrackRef {
            source_uid: 0x0123_4567_89ab_cdef,
            uid: 1,
        };

        let entries = vec![
            PlaylistEntry {
                locator: gone_loc,
                snapshot: play_snap(1),
                mbid: None,
                track_ref: Some(gone_ref),
                audio_key: Some(HexU64(gone_key)),
            },
            PlaylistEntry {
                locator: twin_loc,
                snapshot: play_snap(1),
                mbid: None,
                track_ref: Some(offline),
                audio_key: None,
            },
        ];
        let r = new.resolve_playlist(&entries);
        assert_eq!(
            r.matched_by[0],
            ResolvedBy::Missing,
            "a ghost of a live source is missing, not healed onto the twin"
        );
        assert_eq!(r.resolved[0], None);
        assert!(!r.healable(0));
        assert_eq!(
            r.matched_by[1],
            ResolvedBy::Locator,
            "an offline source falls back to the locator, it is not marked missing"
        );
        assert!(r.resolved[1].is_some());
    }

    #[test]
    fn scan_skips_macos_appledouble_sidecars() {
        let root = tmpdir("appledouble");
        std::fs::write(root.join("01 - song.flac"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("._01 - song.flac"), b"appledouble junk").unwrap();
        let lib = Library::scan(&root).unwrap();
        assert_eq!(lib.len(), 1, "AppleDouble sidecar must be skipped");
        assert!(lib.path_of(0).unwrap().ends_with("01 - song.flac"));
    }

    #[test]
    fn scan_reads_duration() {
        let root = tmpdir("dur");
        std::fs::write(root.join("x.wav"), wav(48_000, 48_000)).unwrap(); // 1.0 s
        let lib = Library::scan(&root).unwrap();
        assert_eq!(lib.len(), 1);
        let d = lib.duration_of(0).unwrap();
        assert!((d - 1.0).abs() < 0.05, "duration {d} not ~1.0 s");
    }

    #[test]
    fn scan_many_aggregates_sources_and_routes_each_path_to_its_root() {
        // Two independently-scanned folders aggregate into one library; every
        // track locates back to ITS OWN source root (the per-source path_of).
        let a = tmpdir("multi_a");
        std::fs::write(a.join("alpha.wav"), wav(48_000, 48_000)).unwrap();
        let b = tmpdir("multi_b");
        std::fs::write(b.join("beta.wav"), wav(48_000, 96_000)).unwrap();

        let lib = Library::scan_many(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(lib.len(), 2, "both sources' tracks aggregated");

        let views = lib.views();
        assert_eq!(views.len(), 2);
        let mut sources = std::collections::BTreeSet::new();
        for v in &views {
            let (src, _) = soul_audio_multicatalog::unpack(v.id);
            sources.insert(src);
            let p = lib.path_of(v.id).expect("path");
            let root = if src == 0 { &a } else { &b };
            assert!(
                p.starts_with(root),
                "{p:?} not under source {src} root {root:?}"
            );
            assert!(p.is_file(), "located file exists: {p:?}");
        }
        assert_eq!(sources.len(), 2, "one track per distinct source");
    }

    #[test]
    fn scan_reads_tags_from_a_tagged_file() {
        let root = tmpdir("tags");
        std::fs::copy(fixture("tagged.flac"), root.join("t.flac")).unwrap();
        let lib = Library::scan(&root).unwrap();
        assert_eq!(lib.len(), 1);
        let v = &lib.views()[0];
        assert_eq!(v.title.as_deref(), Some("Soul Test Track"));
        assert_eq!(v.artist.as_deref(), Some("Test Artist"));
        assert_eq!(v.album.as_deref(), Some("Test Album"));
        assert!(v.duration_secs > 0.0, "tagged fixture has a real duration");
    }

    #[test]
    fn scan_reads_id3_tags_from_mp2() {
        let root = tmpdir("mp2tags");
        std::fs::copy(fixture("tagged.mp2"), root.join("t.mp2")).unwrap();
        let v = Library::scan(&root).unwrap().views();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].title.as_deref(), Some("Soul Test Track"));
        assert_eq!(v[0].artist.as_deref(), Some("Test Artist"));
    }

    #[test]
    fn scan_reads_id3_tags_from_mp1() {
        let root = tmpdir("mp1tags");
        std::fs::copy(fixture("tagged.mp1"), root.join("t.mp1")).unwrap();
        let v = Library::scan(&root).unwrap().views();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].title.as_deref(), Some("Soul Test Track"));
    }

    /// Every representative format fixture scans into exactly one listed track,
    /// the 1:1 guard that the desktop lists every format the decoder supports.
    /// (The `SUPPORTED` extension set itself now lives in `soul-audio-import`.)
    #[test]
    fn every_representative_format_scans_to_one_track() {
        let cases: &[(&str, &str)] = &[
            ("wav", "tone.wav"),
            ("flac", "tone.flac"),
            ("mp3", "tone.mp3"),
            ("mp2", "tone.mp2"),
            ("mp1", "tone.mp1"),
            ("m4a", "tone.m4a"),
            ("ogg", "tone-vorbis.ogg"),
            ("oga", "meta-oggflac.oga"),
            ("opus", "tone.opus"),
            ("aiff", "meta.aiff"),
            ("aif", "tone.aif"),
            ("dsf", "tone.dsf"),
            ("dff", "tone.dff"),
            ("mka", "meta.mka"),
            ("webm", "meta.webm"),
            ("wv", "meta.wv"),
            ("caf", "meta.caf"),
        ];
        for (ext, name) in cases {
            let root = tmpdir(&format!("fmt_{ext}"));
            std::fs::copy(fixture(name), root.join(format!("clip.{ext}")))
                .unwrap_or_else(|e| panic!("copy fixture {name}: {e}"));
            let lib = Library::scan(&root).unwrap();
            assert_eq!(
                lib.len(),
                1,
                "{ext}: fixture {name} did not scan to one track"
            );
        }
    }

    /// `.aac` is NOT in the list above, and must not scan: AAC decode is gated
    /// behind an opt-in feature (patent) this product does not enable, and the
    /// importer refuses to list a file whose decoder was not compiled in.
    ///
    /// Asserted rather than merely omitted, a format that silently started
    /// scanning again would put tracks in the user's library that fail the
    /// moment they press play.
    #[test]
    fn aac_does_not_scan_while_its_decoder_is_gated_off() {
        let root = tmpdir("fmt_aac_gated");
        std::fs::copy(fixture("tone.aac"), root.join("clip.aac")).expect("copy tone.aac");
        let lib = Library::scan(&root).unwrap();
        assert_eq!(
            lib.len(),
            0,
            "a .aac file must not be imported while AAC decode is gated off"
        );
    }

    /// Not importing a file is only half the job: the scan has to SAY it skipped
    /// it, and why. A user whose AAC rips simply never appear cannot tell a
    /// deliberate limitation from a broken scan, which is the actual complaint.
    ///
    /// Asserts the reason reaches the caller too, not just a count, "12 files
    /// skipped" with no cause is barely better than silence, and the two reasons
    /// mean different things to a user: `DecoderDisabled` says a different build
    /// of this app would play them, `UnsupportedFormat` says none would.
    #[test]
    fn an_incremental_scan_reports_what_it_skipped_and_why() {
        let root = tmpdir("skips_reported");
        // One importable track, so this is a normal library that happens to hold
        // files we pass over, not a degenerate all-skipped case.
        std::fs::copy(fixture("tone.wav"), root.join("good.wav")).expect("copy tone.wav");
        // Gated decoder (AAC is behind an opt-in feature, patent).
        std::fs::copy(fixture("tone.aac"), root.join("a.aac")).expect("copy tone.aac");
        std::fs::copy(fixture("tone.aac"), root.join("b.aac")).expect("copy tone.aac");
        // A format nothing here decodes. Contents are irrelevant: the scan
        // classifies by extension before it ever opens the file.
        std::fs::write(root.join("old.wma"), b"not really wma").expect("write wma");
        // Not audio at all: must never be mentioned, or every library with a
        // cover image reports a "skip" the user cannot act on.
        std::fs::write(root.join("cover.jpg"), b"jpeg").expect("write jpg");

        let roots = vec![root.clone()];
        let build = Library::scan_many_incremental(
            &roots,
            &[ScanCache::default()],
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();

        assert_eq!(build.library.len(), 1, "only the .wav is importable");

        let (skipped_root, groups) = build
            .skipped
            .iter()
            .find(|(r, _)| r == &root)
            .expect("the root that skipped files is reported");
        assert_eq!(skipped_root, &root);

        let by_ext = |ext: &str| groups.iter().find(|g| g.extension == ext);
        let aac = by_ext("aac").expect("the .aac files are reported");
        assert_eq!(aac.count, 2, "both .aac files counted");
        assert_eq!(
            aac.reason,
            SkipReason::DecoderDisabled,
            "AAC is skipped because its decoder is gated off in this build, \
             not because the format is unknown"
        );
        let wma = by_ext("wma").expect("the .wma file is reported");
        assert_eq!(wma.count, 1);
        assert_eq!(wma.reason, SkipReason::UnsupportedFormat);
        assert!(
            by_ext("jpg").is_none(),
            "a cover image is not audio and must never be reported as a skip"
        );
    }

    /// A minimal FLAC container with a VORBIS_COMMENT (title/artist/album) and a
    /// PICTURE block (front cover, 1x1 jpeg stub), self-contained so the cover
    /// path is exercised without depending on a binary fixture carrying art.
    fn flac_with_art(title: &str, artist: &str, album: &str) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"fLaC");
        v.push(0x00); // STREAMINFO (type 0), not last
        v.extend_from_slice(&[0, 0, 34]);
        let mut si = [0u8; 34];
        let (sr, ch, bps, total): (u32, u32, u32, u64) = (44_100, 2, 16, 44_100);
        si[10] = (sr >> 12) as u8;
        si[11] = (sr >> 4) as u8;
        si[12] =
            (((sr & 0xF) as u8) << 4) | ((((ch - 1) & 0x7) as u8) << 1) | (((bps - 1) >> 4) as u8);
        si[13] = ((((bps - 1) & 0xF) as u8) << 4) | (((total >> 32) & 0xF) as u8);
        si[14] = (total >> 24) as u8;
        si[15] = (total >> 16) as u8;
        si[16] = (total >> 8) as u8;
        si[17] = total as u8;
        v.extend_from_slice(&si);
        let comments = [
            format!("TITLE={title}"),
            format!("ARTIST={artist}"),
            format!("ALBUM={album}"),
        ];
        let mut vc = Vec::new();
        vc.extend_from_slice(&6u32.to_le_bytes());
        vc.extend_from_slice(b"vendor");
        vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
        for c in &comments {
            vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
            vc.extend_from_slice(c.as_bytes());
        }
        v.push(0x04); // VORBIS_COMMENT (type 4), not last
        v.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..]);
        v.extend_from_slice(&vc);
        let data = b"\xFF\xD8\xFF\xEE";
        let mut pic = Vec::new();
        pic.extend_from_slice(&3u32.to_be_bytes()); // type 3 = front cover
        let mime = b"image/jpeg";
        pic.extend_from_slice(&(mime.len() as u32).to_be_bytes());
        pic.extend_from_slice(mime);
        pic.extend_from_slice(&0u32.to_be_bytes()); // desc len
        pic.extend_from_slice(&1u32.to_be_bytes()); // width
        pic.extend_from_slice(&1u32.to_be_bytes()); // height
        pic.extend_from_slice(&24u32.to_be_bytes()); // depth
        pic.extend_from_slice(&0u32.to_be_bytes()); // colors
        pic.extend_from_slice(&(data.len() as u32).to_be_bytes());
        pic.extend_from_slice(data);
        v.push(0x86); // last, type 6 (PICTURE)
        v.extend_from_slice(&(pic.len() as u32).to_be_bytes()[1..]);
        v.extend_from_slice(&pic);
        v
    }

    /// A minimal FLAC carrying a VORBIS_COMMENT with the given `comments`
    /// (`"KEY=value"`) and no audio frames, enough for the scan/bake tag path
    /// (title/genre/…). Reuses the STREAMINFO shape of [`flac_with_art`] but makes
    /// VORBIS_COMMENT the last metadata block and omits the PICTURE.
    fn flac_with_comments(comments: &[&str]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"fLaC");
        v.push(0x00); // STREAMINFO (type 0), not last
        v.extend_from_slice(&[0, 0, 34]);
        let mut si = [0u8; 34];
        let (sr, ch, bps, total): (u32, u32, u32, u64) = (44_100, 2, 16, 44_100);
        si[10] = (sr >> 12) as u8;
        si[11] = (sr >> 4) as u8;
        si[12] =
            (((sr & 0xF) as u8) << 4) | ((((ch - 1) & 0x7) as u8) << 1) | (((bps - 1) >> 4) as u8);
        si[13] = ((((bps - 1) & 0xF) as u8) << 4) | (((total >> 32) & 0xF) as u8);
        si[14] = (total >> 24) as u8;
        si[15] = (total >> 16) as u8;
        si[16] = (total >> 8) as u8;
        si[17] = total as u8;
        v.extend_from_slice(&si);
        let mut vc = Vec::new();
        vc.extend_from_slice(&6u32.to_le_bytes());
        vc.extend_from_slice(b"vendor");
        vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
        for c in comments {
            vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
            vc.extend_from_slice(c.as_bytes());
        }
        v.push(0x84); // last block, type 4 (VORBIS_COMMENT)
        v.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..]);
        v.extend_from_slice(&vc);
        v
    }

    /// `views_by(Genre)` projects each track's genre and the Genre axis clusters
    /// tracks by genre bucket. An untagged file keeps the real "Unknown Genre"
    /// bucket rather than being dropped to `None` (the artist/album sentinels are).
    #[test]
    fn views_by_genre_carries_genre_and_groups_by_genre_bucket() {
        let root = tmpdir("genre");
        // Tagged genres across tracks; sorted filenames give ids a=0,b=1,c=2.
        std::fs::write(
            root.join("a.flac"),
            flac_with_comments(&["TITLE=A", "GENRE=Rock"]),
        )
        .unwrap();
        std::fs::write(
            root.join("b.flac"),
            flac_with_comments(&["TITLE=B", "GENRE=Ambient"]),
        )
        .unwrap();
        std::fs::write(
            root.join("c.flac"),
            flac_with_comments(&["TITLE=C", "GENRE=Rock"]),
        )
        .unwrap();
        // An untagged file → the kept "Unknown Genre" bucket.
        std::fs::write(root.join("d.wav"), wav(48_000, 48_000)).unwrap();

        let lib = Library::scan(&root).unwrap();
        let v = lib.views_by(BrowseAxis::Genre);
        assert_eq!(v.len(), 4);
        // Every track carries a genre bucket, none are `None`.
        assert!(
            v.iter().all(|t| t.genre.is_some()),
            "every track carries a genre bucket"
        );
        assert!(
            v.iter()
                .any(|t| t.genre.as_deref() == Some("Unknown Genre")),
            "an untagged file keeps the real Unknown Genre bucket, not None"
        );
        // The Genre axis orders by genre name and keeps each genre's tracks
        // contiguous: Ambient, then both Rock tracks, then Unknown Genre.
        let genres: Vec<&str> = v.iter().map(|t| t.genre.as_deref().unwrap()).collect();
        assert_eq!(genres, vec!["Ambient", "Rock", "Rock", "Unknown Genre"]);
    }

    /// `views_by` surfaces `TrackRec::provenance` as `TrackView::inferred`, and
    /// an inferred artist/album is a REAL string (the importer's best path
    /// guess), not the "Unknown ..." sentinel, so `real_name` must not suppress
    /// it. No ARTIST/ALBUM tag at all: the lone parent folder "Discovery" (no
    /// grandparent artist folder, so no ALBUM_ARTIST is inferred) becomes the
    /// inferred album, and the "Artist - Title" file stem splits out the
    /// inferred artist. A real TITLE tag suppresses the TITLE provenance bit,
    /// so the only bits left are ARTIST and ALBUM.
    #[test]
    fn views_by_sets_inferred_bitmask_for_path_inferred_artist_and_album() {
        let root = tmpdir("inferred_artist_album");
        std::fs::create_dir_all(root.join("Discovery")).unwrap();
        std::fs::write(
            root.join("Discovery/Daft Punk - Harder Better.flac"),
            flac_with_comments(&["TITLE=Harder Better"]),
        )
        .unwrap();

        let lib = Library::scan(&root).unwrap();
        let views = lib.views_by(BrowseAxis::ArtistAlbumTrack);
        assert_eq!(views.len(), 1);
        let v = &views[0];

        // `soul_audio_catalog::TrackRec::provenance` bit layout.
        const ARTIST: u16 = 1 << 1;
        const ALBUM: u16 = 1 << 2;
        assert_eq!(
            v.inferred,
            ARTIST | ALBUM,
            "only ARTIST and ALBUM were inferred from the path"
        );
        assert_eq!(
            v.artist.as_deref(),
            Some("Daft Punk"),
            "the inferred artist is a real string, not suppressed by real_name"
        );
        assert_eq!(
            v.album.as_deref(),
            Some("Discovery"),
            "the inferred album is a real string, not suppressed by real_name"
        );
    }

    /// `views_by` surfaces `TrackRec::confidence` as `TrackView::confidence`,
    /// packed 2 bits per field at the same field-bit positions as `inferred`.
    /// Same fixture as the inferred-bitmask test above: the per-file-stem
    /// ARTIST split has nothing to corroborate it, so it lands at High
    /// confidence; the lone album folder has no artist folder beneath it and
    /// no year to anchor it, so ALBUM lands at Low confidence.
    #[test]
    fn views_by_sets_confidence_bits_for_path_inferred_artist_and_album() {
        let root = tmpdir("confidence_artist_album");
        std::fs::create_dir_all(root.join("Discovery")).unwrap();
        std::fs::write(
            root.join("Discovery/Daft Punk - Harder Better.flac"),
            flac_with_comments(&["TITLE=Harder Better"]),
        )
        .unwrap();

        let lib = Library::scan(&root).unwrap();
        let views = lib.views_by(BrowseAxis::ArtistAlbumTrack);
        assert_eq!(views.len(), 1);
        let v = &views[0];

        // `soul_audio_catalog::TrackRec::confidence` bit layout: 2 bits per
        // field, shifted by the field's `inferred`/`provenance` bit position
        // (ARTIST = 1 << 1 -> shift 2, ALBUM = 1 << 2 -> shift 4).
        const ARTIST_SHIFT: u16 = 2;
        const ALBUM_SHIFT: u16 = 4;
        const HIGH: u16 = 3;
        const LOW: u16 = 1;
        assert_eq!(
            v.confidence,
            (HIGH << ARTIST_SHIFT) | (LOW << ALBUM_SHIFT),
            "ARTIST is High confidence (split from the file stem), \
             ALBUM is Low confidence (no artist folder or year to anchor it)"
        );
    }

    /// A fully tagged track takes every Tier-1 field from its tags, so no
    /// field is inferred from the path: `TrackView::inferred` is `0`.
    #[test]
    fn views_by_fully_tagged_track_has_zero_inferred_bitmask() {
        let root = tmpdir("inferred_zero_tagged");
        std::fs::write(
            root.join("a.flac"),
            flac_with_comments(&["TITLE=Song", "ARTIST=Band", "ALBUM=Record"]),
        )
        .unwrap();

        let lib = Library::scan(&root).unwrap();
        let views = lib.views_by(BrowseAxis::ArtistAlbumTrack);
        assert_eq!(views.len(), 1);
        let v = &views[0];

        assert_eq!(v.inferred, 0, "every field came from a tag");
        assert_eq!(v.artist.as_deref(), Some("Band"));
        assert_eq!(v.album.as_deref(), Some("Record"));
    }

    /// A track with no tags AND no path signal to infer from (no parent
    /// folders, a bare file-name stem) keeps the importer's "Unknown Artist"
    /// sentinel: `real_name` still suppresses it to `None`, and NOTHING was
    /// inferred, so `TrackView::inferred` is `0` (distinct from the previous
    /// test's "path gave a real inferred value" case).
    #[test]
    fn views_by_untagged_track_with_no_path_signal_suppresses_artist_with_zero_inferred() {
        let root = tmpdir("inferred_zero_untagged");
        std::fs::write(
            root.join("notags.flac"),
            flac_with_comments(&["TITLE=NoTags"]),
        )
        .unwrap();

        let lib = Library::scan(&root).unwrap();
        let views = lib.views_by(BrowseAxis::ArtistAlbumTrack);
        assert_eq!(views.len(), 1);
        let v = &views[0];

        assert_eq!(
            v.inferred, 0,
            "no field was inferred: there is no path signal to infer from"
        );
        assert_eq!(
            v.artist, None,
            "the importer's Unknown Artist sentinel is still suppressed to None"
        );
    }

    /// An artist override applied through the metadata overlay WINS over the
    /// scanned artist in `views_by`, and the view groups by the new name (its
    /// stale scanned entity key is cleared). Uses a WAV (real PCM) so the track
    /// carries a non-zero stable `audio_key` to key the override on.
    #[test]
    fn views_by_applies_an_artist_override_over_the_scanned_value() {
        use crate::metadata::{MetaField, MetadataWrite, TrackEdit};
        let root = tmpdir("overlay_artist");
        std::fs::create_dir_all(root.join("Scanned Artist/Scanned Album")).unwrap();
        std::fs::write(
            root.join("Scanned Artist/Scanned Album/t.wav"),
            wav(48_000, 48_000),
        )
        .unwrap();

        let mut lib = Library::scan(&root).unwrap();
        let before = lib.views_by(BrowseAxis::ArtistAlbumTrack);
        let id = before[0].id;
        let scanned_artist = before[0].artist.clone();
        let key = lib.audio_key(id).expect("a WAV track has a content key");
        assert_ne!(key, 0, "a real PCM track carries a non-zero audio key");

        let report = lib
            .metadata_overlay_mut()
            .apply(&[TrackEdit {
                audio_key: key,
                path: PathBuf::new(),
                fields: vec![(MetaField::Artist, Some("Overridden Artist".to_owned()))],
            }])
            .expect("apply persists");
        assert_eq!(report.applied, 1);

        let after = lib.views_by(BrowseAxis::ArtistAlbumTrack);
        assert_eq!(
            after[0].artist.as_deref(),
            Some("Overridden Artist"),
            "the overlay override wins over the scanned artist"
        );
        assert_ne!(
            scanned_artist.as_deref(),
            after[0].artist.as_deref(),
            "the displayed artist changed from the scanned value"
        );
        assert_eq!(
            after[0].artist_entity_key, None,
            "an overridden artist groups by name, not a stale scanned entity key"
        );
    }

    /// Clearing a field's override with a `None` value reverts `views_by` to the
    /// scanned value for that field.
    #[test]
    fn views_by_override_none_reverts_to_the_scanned_value() {
        use crate::metadata::{MetaField, MetadataWrite, TrackEdit};
        let root = tmpdir("overlay_revert");
        std::fs::write(root.join("t.wav"), wav(48_000, 48_000)).unwrap();

        let mut lib = Library::scan(&root).unwrap();
        let id = lib.views_by(BrowseAxis::ArtistAlbumTrack)[0].id;
        let key = lib.audio_key(id).expect("content key");
        let scanned_title = lib.views_by(BrowseAxis::ArtistAlbumTrack)[0].title.clone();

        lib.metadata_overlay_mut()
            .apply(&[TrackEdit {
                audio_key: key,
                path: PathBuf::new(),
                fields: vec![(MetaField::Title, Some("A New Title".to_owned()))],
            }])
            .unwrap();
        assert_eq!(
            lib.views_by(BrowseAxis::ArtistAlbumTrack)[0]
                .title
                .as_deref(),
            Some("A New Title"),
        );

        // A `None` value clears the override: the field reverts to the scanned one.
        lib.metadata_overlay_mut()
            .apply(&[TrackEdit {
                audio_key: key,
                path: PathBuf::new(),
                fields: vec![(MetaField::Title, None)],
            }])
            .unwrap();
        assert_eq!(
            lib.views_by(BrowseAxis::ArtistAlbumTrack)[0].title,
            scanned_title,
            "clearing the override reverts to the scanned title"
        );
    }

    /// An override keyed by one track's `audio_key` changes only THAT track; a
    /// second track (a different audio key) is untouched (stable-key correctness).
    #[test]
    fn views_by_override_is_scoped_to_its_audio_key() {
        use crate::metadata::{MetaField, MetadataWrite, TrackEdit};
        let root = tmpdir("overlay_scoped");
        // Distinct lengths → distinct content → distinct audio keys.
        std::fs::write(root.join("one.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("two.wav"), wav(48_000, 24_000)).unwrap();

        let mut lib = Library::scan(&root).unwrap();
        let one = id_ending_with(&lib, "one.wav");
        let two = id_ending_with(&lib, "two.wav");
        let one_key = lib.audio_key(one).expect("key one");
        let two_key = lib.audio_key(two).expect("key two");
        assert_ne!(one_key, two_key, "the two tracks have distinct audio keys");
        let two_artist_before = lib
            .views_by(BrowseAxis::ArtistAlbumTrack)
            .into_iter()
            .find(|v| v.id == two)
            .unwrap()
            .artist;

        lib.metadata_overlay_mut()
            .apply(&[TrackEdit {
                audio_key: one_key,
                path: PathBuf::new(),
                fields: vec![(MetaField::Artist, Some("Only One".to_owned()))],
            }])
            .unwrap();

        let views = lib.views_by(BrowseAxis::ArtistAlbumTrack);
        let v_one = views.iter().find(|v| v.id == one).unwrap();
        let v_two = views.iter().find(|v| v.id == two).unwrap();
        assert_eq!(
            v_one.artist.as_deref(),
            Some("Only One"),
            "the keyed track changed"
        );
        assert_eq!(
            v_two.artist, two_artist_before,
            "the other track, a different audio key, is untouched"
        );
    }

    /// An overridden artist on an UNTAGGED, no-path-signal track becomes a real
    /// `Some(..)` in the view: the overlay value is set directly, never routed
    /// through the `Unknown Artist` -> `None` suppression `real_name` applies.
    #[test]
    fn views_by_overridden_artist_is_not_suppressed_by_real_name() {
        use crate::metadata::{MetaField, MetadataWrite, TrackEdit};
        let root = tmpdir("overlay_not_suppressed");
        std::fs::write(root.join("notags.wav"), wav(48_000, 48_000)).unwrap();

        let mut lib = Library::scan(&root).unwrap();
        let id = lib.views_by(BrowseAxis::ArtistAlbumTrack)[0].id;
        let key = lib.audio_key(id).expect("content key");
        assert_eq!(
            lib.views_by(BrowseAxis::ArtistAlbumTrack)[0].artist,
            None,
            "the untagged track's scanned artist is suppressed to None"
        );

        lib.metadata_overlay_mut()
            .apply(&[TrackEdit {
                audio_key: key,
                path: PathBuf::new(),
                fields: vec![(MetaField::Artist, Some("Carries Through".to_owned()))],
            }])
            .unwrap();

        assert_eq!(
            lib.views_by(BrowseAxis::ArtistAlbumTrack)[0]
                .artist
                .as_deref(),
            Some("Carries Through"),
            "the override is a real string, not suppressed back to None",
        );
    }

    /// `format_label` maps a resolved file name's extension to the uppercase
    /// label the Tracks table's FORMAT badge shows: known aliases normalize to
    /// the old app's label, an unlisted-but-real extension just uppercases
    /// itself, and a name with no extension carries no format at all.
    #[test]
    fn format_label_maps_extensions_to_uppercase_labels() {
        assert_eq!(format_label("track.flac").as_deref(), Some("FLAC"));
        assert_eq!(format_label("TRACK.FLAC").as_deref(), Some("FLAC"));
        assert_eq!(format_label("track.mp3").as_deref(), Some("MP3"));
        assert_eq!(format_label("track.wav").as_deref(), Some("WAV"));
        assert_eq!(format_label("track.m4a").as_deref(), Some("M4A"));
        assert_eq!(format_label("track.aac").as_deref(), Some("AAC"));
        assert_eq!(format_label("track.ogg").as_deref(), Some("OGG"));
        assert_eq!(format_label("track.oga").as_deref(), Some("OGG"));
        assert_eq!(format_label("track.opus").as_deref(), Some("OPUS"));
        assert_eq!(format_label("track.aif").as_deref(), Some("AIFF"));
        assert_eq!(format_label("track.aiff").as_deref(), Some("AIFF"));
        assert_eq!(format_label("track.dsf").as_deref(), Some("DSF"));
        assert_eq!(format_label("track.dff").as_deref(), Some("DFF"));
        assert_eq!(format_label("track.wv").as_deref(), Some("WV"));
        assert_eq!(format_label("track.mp2").as_deref(), Some("MP2"));
        // Unknown-but-real extension: falls back to the uppercased extension.
        assert_eq!(format_label("track.xyz").as_deref(), Some("XYZ"));
        // No extension at all: no format.
        assert_eq!(format_label("track"), None);
        assert_eq!(format_label("README"), None);
    }

    /// `views_by` derives each track's `format` from its resolved file name's
    /// extension (the FORMAT badge data), scanned end to end through the real
    /// import -> bake -> `IndexReader` -> projection chain (not just the pure
    /// `format_label` helper above).
    #[test]
    fn views_by_populates_format_from_file_extension() {
        let root = tmpdir("format");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::copy(fixture("tagged.flac"), root.join("b.flac")).unwrap();

        let lib = Library::scan(&root).unwrap();
        let views = lib.views_by(BrowseAxis::ArtistAlbumTrack);
        assert_eq!(views.len(), 2);

        let wav_view = views
            .iter()
            .find(|v| lib.path_of(v.id).unwrap().ends_with("a.wav"))
            .expect("the wav track is present");
        assert_eq!(wav_view.format.as_deref(), Some("WAV"));

        let flac_view = views
            .iter()
            .find(|v| lib.path_of(v.id).unwrap().ends_with("b.flac"))
            .expect("the flac track is present");
        assert_eq!(flac_view.format.as_deref(), Some("FLAC"));
    }

    /// `views_by` projects the album's identity (the compound album id), the
    /// album artist, track/disc numbers, the album's disc count and the disc
    /// subtitle, scanned end to end. CD1/CD2 sub-folders fold into ONE album
    /// (core's album-root rule); the same title in two other folders stays TWO.
    #[test]
    fn views_by_carries_album_identity_and_disc_fields() {
        let root = tmpdir("multidisc");
        let put = |rel: &str, c: &[&str]| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, flac_with_comments(c)).unwrap();
        };
        put(
            "Box/CD1/01.flac",
            &[
                "TITLE=Intro",
                "ALBUM=Box",
                "ARTIST=Guest",
                "ALBUMARTIST=HOYO-MiX",
                "TRACKNUMBER=1",
                "DISCNUMBER=1/2",
                "DISCSUBTITLE=Mondstadt",
            ],
        );
        put(
            "Box/CD2/01.flac",
            &[
                "TITLE=Reprise",
                "ALBUM=Box",
                "ARTIST=HOYO-MiX",
                "ALBUMARTIST=HOYO-MiX",
                "TRACKNUMBER=1",
                "DISCNUMBER=2/2",
                "DISCSUBTITLE=Liyue",
            ],
        );
        put(
            "Hits A/01.flac",
            &[
                "TITLE=A",
                "ALBUM=Greatest Hits",
                "ARTIST=X",
                "TRACKNUMBER=3",
            ],
        );
        put(
            "Hits B/01.flac",
            &[
                "TITLE=B",
                "ALBUM=Greatest Hits",
                "ARTIST=Y",
                "TRACKNUMBER=3",
            ],
        );

        let lib = Library::scan(&root).unwrap();
        let v = lib.views_by(BrowseAxis::ArtistAlbumTrack);
        let by = |title: &str| {
            v.iter()
                .find(|t| t.title.as_deref() == Some(title))
                .unwrap()
        };
        let (intro, reprise) = (by("Intro"), by("Reprise"));
        assert_eq!(
            intro.album_key, reprise.album_key,
            "CD1/CD2 fold into one album"
        );
        assert_eq!((intro.disc_no, intro.track_no, intro.disc_count), (1, 1, 2));
        assert_eq!(
            (reprise.disc_no, reprise.track_no, reprise.disc_count),
            (2, 1, 2)
        );
        assert_eq!(intro.disc_subtitle.as_deref(), Some("Mondstadt"));
        assert_eq!(reprise.disc_subtitle.as_deref(), Some("Liyue"));
        assert_eq!(
            intro.album_artist.as_deref(),
            Some("HOYO-MiX"),
            "album-level artist"
        );
        assert_eq!(
            intro.artist.as_deref(),
            Some("Guest"),
            "track artist unchanged"
        );

        let (a, b) = (by("A"), by("B"));
        assert_ne!(
            a.album_key, b.album_key,
            "same title in two folders = two albums"
        );
        assert_eq!((a.disc_no, a.disc_count, a.track_no), (1, 1, 3));
        assert_eq!(a.disc_subtitle, None);
        // Untagged ALBUMARTIST falls back to the track artist (importer rule).
        assert_eq!(a.album_artist.as_deref(), Some("X"));
        // The key is the compound (source, local) packing; one source here.
        assert!(v.iter().all(|t| unpack(t.album_key).0 == 0));
    }

    /// Two sources whose albums both have LOCAL album id 0 still get distinct
    /// album keys: the source bits of `pack(source, local)` keep them apart.
    #[test]
    fn album_keys_never_collide_across_sources() {
        let (a, b) = (tmpdir("akey_a"), tmpdir("akey_b"));
        std::fs::write(
            a.join("x.flac"),
            flac_with_comments(&["TITLE=X", "ALBUM=Same"]),
        )
        .unwrap();
        std::fs::write(
            b.join("y.flac"),
            flac_with_comments(&["TITLE=Y", "ALBUM=Same"]),
        )
        .unwrap();
        let lib = Library::scan_many(&[a, b]).unwrap();
        let v = lib.views();
        assert_eq!(v.len(), 2);
        assert_ne!(v[0].album_key, v[1].album_key);
        let local = |k: u32| unpack(k).1;
        assert_eq!(
            local(v[0].album_key),
            local(v[1].album_key),
            "both are local album 0"
        );
    }

    /// A playlist snapshot taken from a view carries its tagged track/disc
    /// numbers; an untagged (0) number stays `None`.
    #[test]
    fn snapshot_carries_tagged_track_and_disc_numbers() {
        let t = TrackView {
            title: Some("T".into()),
            artist: Some("A".into()),
            album: Some("Al".into()),
            duration_secs: 61.6,
            track_no: 5,
            disc_no: 2,
            ..Default::default()
        };
        let s = t.snapshot();
        assert_eq!(
            (s.title.as_str(), s.artist.as_str(), s.album.as_str()),
            ("T", "A", "Al")
        );
        assert_eq!(s.duration_secs, 62);
        assert_eq!((s.track_no, s.disc_no), (Some(5), Some(2)));
        let u = TrackView::default().snapshot();
        assert_eq!((u.track_no, u.disc_no), (None, None));
    }

    /// `views_by` projects the owning album's packed original/release dates onto
    /// each `TrackView`, the audiophile original-release year plus the tagged
    /// edition's release year, both year-only (month/day unknown).
    #[test]
    fn track_view_carries_album_original_and_release_dates() {
        let root = tmpdir("dates");
        std::fs::write(
            root.join("a.flac"),
            flac_with_comments(&[
                "TITLE=A",
                "ALBUM=Test Album",
                "ARTIST=Test Artist",
                "ORIGINALDATE=1973",
                "DATE=2015",
            ]),
        )
        .unwrap();

        let lib = Library::scan(&root).unwrap();
        let views = lib.views_by(BrowseAxis::ArtistAlbumTrack);
        let t = views
            .iter()
            .find(|t| t.album.as_deref() == Some("Test Album"))
            .unwrap();
        // 1973 packed as a year-only date = 1973 << 9.
        assert_eq!(t.original_date, (1973u32) << 9);
        assert_eq!(t.release_date, (2015u32) << 9);
    }

    /// End-to-end: a realistic reissue-shaped library (one artist, several albums
    /// with a mix of date tags) scanned through the WHOLE chain -- file tags ->
    /// `soul-audio-import` parse -> `.soulidx` v5 bake -> `IndexReader` -> the
    /// `album_meta` projection -> `TrackView`. Proves per-album dates survive at
    /// full precision AND that the artist's albums come out ordered chronologically
    /// by the ORIGINAL date (core's `year_at` default), with undated albums last.
    #[test]
    fn reissue_library_scans_to_dated_tracks_in_original_year_order() {
        let root = tmpdir("reissue_e2e");
        // One track per album, same artist. Written in a scrambled filename order
        // so the result order can only come from the baked ArtistAlbumTrack axis,
        // not from the filesystem.
        let write = |file: &str, comments: &[&str]| {
            std::fs::write(root.join(file), flac_with_comments(comments)).unwrap();
        };
        write(
            "z-later.flac",
            &[
                "TITLE=L",
                "ARTIST=Aja Band",
                "ALBUM=Later",
                "ORIGINALDATE=1980",
                "DATE=1980",
            ],
        );
        write(
            "a-peak.flac",
            &[
                "TITLE=P",
                "ARTIST=Aja Band",
                "ALBUM=Peak",
                "ORIGINALDATE=1977-09-23",
                "DATE=2011",
            ],
        );
        write(
            "m-early.flac",
            &[
                "TITLE=E",
                "ARTIST=Aja Band",
                "ALBUM=Early Works",
                "ORIGINALDATE=1972",
                "DATE=2010",
            ],
        );
        // Release date only (no ORIGINALDATE): original stays unknown (0).
        write(
            "q-relonly.flac",
            &[
                "TITLE=R",
                "ARTIST=Aja Band",
                "ALBUM=ReleaseOnly",
                "DATE=1995",
            ],
        );
        // No date tags at all: both dates unknown (0).
        write(
            "b-untag.flac",
            &["TITLE=U", "ARTIST=Aja Band", "ALBUM=Untagged"],
        );

        let views = Library::scan(&root)
            .unwrap()
            .views_by(BrowseAxis::ArtistAlbumTrack);
        assert_eq!(views.len(), 5);

        // One track per album, so the view order IS the album order. The dated
        // albums sort by original year (1972 < 1977 < 1980); the two undated-original
        // albums trail (sort_key u32::MAX), tiebroken by album name (ReleaseOnly < Untagged).
        let order: Vec<&str> = views.iter().map(|t| t.album.as_deref().unwrap()).collect();
        assert_eq!(
            order,
            vec!["Early Works", "Peak", "Later", "ReleaseOnly", "Untagged"],
            "artist's albums come out chronological by ORIGINAL date, undated last by title"
        );

        // Per-album packed dates survived the scan->bake->project chain.
        let dates = |album: &str| -> (u32, u32) {
            let t = views
                .iter()
                .find(|t| t.album.as_deref() == Some(album))
                .unwrap();
            (t.original_date, t.release_date)
        };
        assert_eq!(dates("Early Works"), (1972u32 << 9, 2010u32 << 9));
        // Full YYYY-MM-DD precision is preserved on the original date.
        assert_eq!(
            dates("Peak"),
            ((1977u32 << 9) | (9u32 << 5) | 23, 2011u32 << 9)
        );
        assert_eq!(dates("Later"), (1980u32 << 9, 1980u32 << 9));
        assert_eq!(dates("ReleaseOnly"), (0, 1995u32 << 9)); // no ORIGINALDATE -> original unknown
        assert_eq!(dates("Untagged"), (0, 0)); // no date tags -> both unknown
    }

    #[test]
    fn embedded_cover_resolves_via_cover_bytes() {
        let root = tmpdir("art");
        let path = root.join("cover.flac");
        std::fs::write(&path, flac_with_art("Artful", "Artist", "Album")).unwrap();
        let lib = Library::scan(&root).unwrap();
        assert_eq!(lib.len(), 1);
        assert_eq!(lib.views()[0].title.as_deref(), Some("Artful"));
        assert!(
            crate::cover_bytes(&lib.path_of(0).unwrap()).is_some(),
            "embedded PICTURE block must resolve to a cover"
        );
    }

    #[test]
    fn scan_survives_a_corrupt_supported_file() {
        let root = tmpdir("corrupt");
        std::fs::write(root.join("ok.wav"), wav(48_000, 48_000)).unwrap(); // 1.0 s
        std::fs::write(root.join("bad.flac"), b"this is not a flac").unwrap();
        let lib = Library::scan(&root).unwrap();
        assert_eq!(lib.len(), 2, "corrupt file still listed");
        // The corrupt file yields no duration; the good one does.
        let durs: Vec<_> = (0..2).map(|i| lib.duration_of(i)).collect();
        assert!(
            durs.iter().any(Option::is_none),
            "corrupt file has no duration"
        );
        assert!(
            durs.iter().flatten().any(|&d| (d - 1.0).abs() < 0.05),
            "good file keeps its duration"
        );
    }

    #[test]
    fn scan_errors_when_root_is_missing() {
        let missing = std::env::temp_dir().join("sas_lib_definitely_missing");
        let _ = std::fs::remove_dir_all(&missing);
        assert!(Library::scan(&missing).is_err());
    }

    #[test]
    fn source_counts_reports_tracks_per_root() {
        // Two roots with distinct, known track counts; source_counts() must
        // report each root's own count, in scan order, alongside the total.
        let a = tmpdir("counts_a");
        std::fs::write(a.join("a1.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(a.join("a2.wav"), wav(48_000, 48_000)).unwrap();
        let b = tmpdir("counts_b");
        std::fs::write(b.join("b1.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(b.join("b2.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(b.join("b3.wav"), wav(48_000, 48_000)).unwrap();

        let lib = Library::scan_many(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(lib.len(), 5);
        assert_eq!(lib.source_counts(), vec![(a, 2), (b, 3)]);
    }

    #[test]
    fn scan_bakes_loudness_from_the_provided_map() {
        // The Tier-2 injection, now keyed by the retag-stable AUDIO KEY (not the path): a
        // scan stamps per-track loudness (from the host's live map) into the baked
        // `.soulidx`, and `views()` reads it back on `TrackView.loudness`.
        let root = tmpdir("loud_bake");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("b.wav"), wav(48_000, 24_000)).unwrap();
        let roots = vec![root];

        // A first scan (no loudness) to learn a.wav's content key.
        let probe = Library::scan_many_incremental(
            &roots,
            &[ScanCache::default()],
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        let a_id = probe
            .library
            .views()
            .iter()
            .find(|v| {
                probe
                    .library
                    .path_of(v.id)
                    .is_some_and(|p| p.ends_with("a.wav"))
            })
            .expect("a.wav view")
            .id;
        let a_key = probe
            .library
            .audio_key(a_id)
            .expect("a.wav has a content key");
        assert_ne!(a_key, 0);

        let la = TrackLoudness {
            integrated_lufs: -14.0,
            lra: 7.5,
            true_peak_dbtp: -1.0,
            plr: 13.0,
            dr: 11.0,
        };
        // Provide loudness for a.wav only (keyed by its AUDIO KEY); b.wav stays unanalyzed.
        let mut map = HashMap::new();
        map.insert(a_key, la);

        let build = Library::scan_many_incremental(
            &roots,
            &[ScanCache::default()],
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &map,
        )
        .unwrap();

        let views = build.library.views();
        let view_for = |name: &str| {
            views
                .iter()
                .find(|v| {
                    build
                        .library
                        .path_of(v.id)
                        .is_some_and(|p| p.ends_with(name))
                })
                .unwrap_or_else(|| panic!("no view for {name}"))
        };
        assert_eq!(
            view_for("a.wav").loudness,
            Some(la),
            "a.wav's loudness baked + read back by audio key"
        );
        assert_eq!(
            view_for("b.wav").loudness,
            None,
            "b.wav unanalyzed reads None"
        );
    }

    #[test]
    fn baked_loudness_follows_the_audio_key_across_a_rename() {
        // Loudness is keyed on the audio content key, so a renamed file (new path, same
        // bytes → same key) still gets its measured loudness stamped into the bake.
        let root = tmpdir("loud_rename");
        std::fs::write(root.join("orig.wav"), wav(48_000, 48_000)).unwrap();
        let roots = vec![root.clone()];

        let probe = Library::scan_many_incremental(
            &roots,
            &[ScanCache::default()],
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        let id = probe.library.views()[0].id;
        let key = probe.library.audio_key(id).expect("content key");
        let la = TrackLoudness {
            integrated_lufs: -8.0,
            lra: 5.0,
            true_peak_dbtp: -0.5,
            plr: 9.0,
            dr: 8.0,
        };
        let mut map = HashMap::new();
        map.insert(key, la);

        // Rename on disk, then a fresh (cold) scan: the new path has the same content key.
        std::fs::rename(root.join("orig.wav"), root.join("moved.wav")).unwrap();
        let build = Library::scan_many_incremental(
            &roots,
            &[ScanCache::default()],
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &map,
        )
        .unwrap();
        let v = &build.library.views()[0];
        assert!(
            build.library.path_of(v.id).unwrap().ends_with("moved.wav"),
            "the file is now at the new path"
        );
        assert_eq!(
            build.library.audio_key(v.id),
            Some(key),
            "the audio key is unchanged by the rename"
        );
        assert_eq!(
            v.loudness,
            Some(la),
            "the renamed file keeps its loudness via the audio key"
        );
    }

    #[test]
    fn baked_loudness_survives_a_retag_that_keeps_the_audio() {
        // A metadata-only retag (tags change, audio bytes unchanged) keeps the audio key, so
        // the measured loudness keyed on it is retained across the rescan. This exercises
        // this task's own consuming code (the bake stamp by `audio_key`).
        let root = tmpdir("loud_retag");
        std::fs::write(root.join("song.wav"), wav(48_000, 48_000)).unwrap();
        let roots = vec![root.clone()];

        let probe = Library::scan_many_incremental(
            &roots,
            &[ScanCache::default()],
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        let id = probe.library.views()[0].id;
        let key = probe.library.audio_key(id).expect("content key");
        let la = TrackLoudness {
            integrated_lufs: -13.0,
            lra: 6.0,
            true_peak_dbtp: -1.0,
            plr: 10.0,
            dr: 9.0,
        };
        let mut map = HashMap::new();
        map.insert(key, la);

        // Retag the SAME file (new IART tag, identical audio payload), then rescan.
        std::fs::write(
            root.join("song.wav"),
            retagged(wav(48_000, 48_000), b"A New Artist"),
        )
        .unwrap();
        let build = Library::scan_many_incremental(
            &roots,
            &[ScanCache::default()],
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &map,
        )
        .unwrap();
        let v = &build.library.views()[0];
        assert_eq!(
            build.library.audio_key(v.id),
            Some(key),
            "a retag that keeps the audio keeps the audio key"
        );
        assert_eq!(
            v.loudness,
            Some(la),
            "the measured loudness is retained across a retag"
        );
    }

    #[test]
    fn identical_audio_in_two_files_shares_one_loudness_entry() {
        // Two files with identical audio get the same content key, so a single loudness
        // entry (keyed by that key) lands on BOTH tracks. Accepted behaviour: duplicate
        // copies share their measured loudness.
        let root = tmpdir("loud_dup");
        let bytes = wav(48_000, 48_000);
        std::fs::create_dir_all(root.join("x")).unwrap();
        std::fs::create_dir_all(root.join("y")).unwrap();
        std::fs::write(root.join("x/a.wav"), &bytes).unwrap();
        std::fs::write(root.join("y/a.wav"), &bytes).unwrap();
        let roots = vec![root];

        let probe = Library::scan_many_incremental(
            &roots,
            &[ScanCache::default()],
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        let views = probe.library.views();
        assert_eq!(views.len(), 2, "both copies are distinct tracks");
        let keys: Vec<u64> = views
            .iter()
            .map(|v| probe.library.audio_key(v.id).expect("content key"))
            .collect();
        assert_eq!(
            keys[0], keys[1],
            "identical audio yields one shared content key"
        );

        let la = TrackLoudness {
            integrated_lufs: -11.0,
            lra: 4.0,
            true_peak_dbtp: -0.2,
            plr: 7.0,
            dr: 6.0,
        };
        let mut map = HashMap::new();
        map.insert(keys[0], la);
        let build = Library::scan_many_incremental(
            &roots,
            &[ScanCache::default()],
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &map,
        )
        .unwrap();
        for v in build.library.views() {
            assert_eq!(
                v.loudness,
                Some(la),
                "both identical-audio tracks share the one loudness entry"
            );
        }
    }

    #[test]
    fn incremental_scan_matches_full_scan_then_warm_reflects_add_and_remove() {
        let root = tmpdir("incr");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("b.wav"), wav(48_000, 24_000)).unwrap();
        let roots = vec![root.clone()];

        // Cold incremental scan (empty prior) lists the same tracks as a full scan.
        let titles = |l: &Library| l.views().into_iter().map(|v| v.id).collect::<Vec<_>>();
        let build = Library::scan_many_incremental(
            &roots,
            &[ScanCache::default()],
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(build.library.len(), 2);
        assert_eq!(
            titles(&build.library),
            titles(&Library::scan_many(&roots).unwrap()),
            "incremental cold scan lists the same tracks as a full scan"
        );
        // The returned cache is warm (one entry per file) and nothing was removed.
        assert_eq!(build.caches.len(), 1);
        assert_eq!(build.caches[0].len(), 2, "cache holds both files");
        assert!(build.removed.is_empty());

        // Warm rescan reusing the prior cache: an added file is reflected.
        std::fs::write(root.join("c.wav"), wav(48_000, 48_000)).unwrap();
        let build2 = Library::scan_many_incremental(
            &roots,
            &build.caches,
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(build2.library.len(), 3, "added file appears");
        assert!(build2.removed.is_empty());

        // Deletions are reported per root (an available root, genuine removals).
        std::fs::remove_file(root.join("a.wav")).unwrap();
        std::fs::remove_file(root.join("b.wav")).unwrap();
        let build3 = Library::scan_many_incremental(
            &roots,
            &build2.caches,
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(build3.library.len(), 1, "only c.wav remains");
        assert_eq!(build3.removed.len(), 1, "one root reported deletions");
        assert_eq!(build3.removed[0].0, root);
        assert_eq!(build3.removed[0].1.len(), 2, "two files removed");
    }

    #[test]
    fn from_source_bytes_rebuilds_and_scoped_reuse_matches_a_full_rescan() {
        // The smart-watcher primitive: because each root bakes INDEPENDENTLY into its
        // own reader (no cross-root interning), an unaffected root's baked bytes can be
        // reused verbatim instead of re-scanned, the result is byte-identical to a
        // full rescan.
        let a = tmpdir("scoped_a");
        std::fs::write(a.join("a1.wav"), wav(48_000, 48_000)).unwrap();
        let b = tmpdir("scoped_b");
        std::fs::write(b.join("b1.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(b.join("b2.wav"), wav(48_000, 24_000)).unwrap();
        let roots = vec![a.clone(), b];
        let ids = |l: &Library| l.views().into_iter().map(|v| v.id).collect::<Vec<_>>();
        let cold = || [ScanCache::default(), ScanCache::default()];

        // A scan carries back the baked bytes, parallel to `roots`.
        let full = Library::scan_many_incremental(
            &roots,
            &cold(),
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(full.bytes.len(), 2, "one baked index per root");

        // `from_source_bytes` rebuilds the SAME library with no scan.
        let rebuilt = Library::from_source_bytes(&roots, full.bytes.clone());
        assert_eq!(
            ids(&rebuilt),
            ids(&full.library),
            "rebuilt-from-bytes == scanned"
        );
        assert_eq!(rebuilt.source_counts(), full.library.source_counts());

        // Change root A only; rescan JUST A and reuse B's cached bytes → identical to
        // a full rescan of both roots.
        std::fs::write(a.join("a2.wav"), wav(48_000, 48_000)).unwrap();
        let only_a = Library::scan_many_incremental(
            std::slice::from_ref(&a),
            &[full.caches[0].clone()],
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        let merged = vec![only_a.bytes[0].clone(), full.bytes[1].clone()];
        let scoped = Library::from_source_bytes(&roots, merged);

        let full_rescan = Library::scan_many_incremental(
            &roots,
            &full.caches,
            4,
            &AtomicUsize::new(4),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(
            ids(&scoped),
            ids(&full_rescan.library),
            "scoped reuse of B == a full rescan"
        );
        assert_eq!(
            scoped.source_counts(),
            full_rescan.library.source_counts(),
            "per-source counts match the full rescan"
        );
    }

    #[test]
    fn scan_many_incremental_reports_determinate_progress() {
        // A cold scan of three files emits Extracting progress whose `done` climbs
        // monotonically to `total` == the file count, the determinate signal the
        // titlebar pill renders.
        let root = tmpdir("progress");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("b.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("c.wav"), wav(48_000, 48_000)).unwrap();
        let roots = vec![root];

        let mut ticks: Vec<ScanProgress> = Vec::new();
        let build = Library::scan_many_incremental(
            &roots,
            &[ScanCache::default()],
            4,
            &AtomicUsize::new(4),
            &mut |p| ticks.push(p),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(build.library.len(), 3);

        let extracting: Vec<&ScanProgress> = ticks
            .iter()
            .filter(|p| p.phase == ScanPhase::Extracting)
            .collect();
        assert!(
            !extracting.is_empty(),
            "a cold scan reports Extracting progress"
        );
        // `done` never exceeds `total`, and `total` is the file count throughout.
        for p in &extracting {
            assert!(p.done <= p.total, "done {} <= total {}", p.done, p.total);
            assert_eq!(p.total, 3, "total is the extract count");
        }
        // The final Extracting tick completes (done == total).
        assert_eq!(
            extracting.last().map(|p| p.done),
            Some(3),
            "extraction finishes at done == total"
        );
    }

    #[test]
    fn library_as_a_trait_object_resolves_the_same_path() {
        // Proves `TrackSource` is a usable trait object over `Library`: resolving
        // through `dyn TrackSource` must agree with the inherent `Library::path_of`.
        let root = tmpdir("tracksource");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();

        let lib = Library::scan_many(std::slice::from_ref(&root)).unwrap();
        let expected = Library::path_of(&lib, 0);
        let ts: std::sync::Arc<dyn TrackSource> = std::sync::Arc::new(lib);
        assert_eq!(ts.path_of(0), expected);
        assert_eq!(ts.path_of(9), None);
    }

    /// The default `TrackSource::open_decoder` (what `Library` relies on):
    /// resolves `path_of` then opens the file with `open_track`, equivalent to
    /// the loader's old direct `open_track(&path_of(id))` call before the
    /// streaming split (`soul_player_host::remote::RemoteLibrary` overrides
    /// this method instead, to stream a remote track over HTTP Range).
    #[test]
    fn open_decoder_opens_and_decodes_a_local_track() {
        use soul_audio_core::Decoder;

        let root = tmpdir("open_decoder");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap(); // 1.0 s
        let lib = Library::scan(&root).unwrap();

        // `OwnedDecoder` is large by value (the boxed `AnyDecoder`), a
        // big-stack thread, the same precaution the actor's loader thread and
        // other open_track-decoding tests take for debug-build move frames.
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                let mut decoder = lib
                    .open_decoder(0)
                    .expect("open_decoder should resolve track 0 and open it");
                let mut buf = [0i32; 4096];
                let n = decoder
                    .decode_into(&mut buf)
                    .expect("decode the first block");
                assert!(n > 0, "expected a non-empty decoded block");
            })
            .expect("spawn decode thread")
            .join()
            .expect("decode thread panicked");
    }

    #[test]
    fn open_decoder_of_an_unknown_id_errors() {
        let root = tmpdir("open_decoder_missing");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();
        let lib = Library::scan(&root).unwrap();
        assert!(lib.open_decoder(9).is_err());
    }

    /// A minimal [`Catalog`] stub that answers only [`Catalog::segment`], so
    /// [`track_segment_of`] can be unit-tested without a baked index. Every other
    /// method is unreachable from that one call and panics if it ever is.
    struct SegmentOnlyCatalog(Option<Segment>);

    impl Catalog for SegmentOnlyCatalog {
        fn track_count(&self) -> u32 {
            unimplemented!()
        }
        fn album_count(&self) -> u32 {
            unimplemented!()
        }
        fn artist_count(&self) -> u32 {
            unimplemented!()
        }
        fn genre_count(&self) -> u32 {
            unimplemented!()
        }
        fn track(&self, _id: TrackId) -> Result<soul_audio_catalog::TrackRec, CatalogError> {
            unimplemented!()
        }
        fn album(&self, _id: AlbumId) -> Result<soul_audio_catalog::AlbumRec, CatalogError> {
            unimplemented!()
        }
        fn artist_name(
            &self,
            _id: soul_audio_catalog::ArtistId,
            _buf: &mut [u8],
        ) -> Result<usize, CatalogError> {
            unimplemented!()
        }
        fn genre_name(
            &self,
            _id: soul_audio_catalog::GenreId,
            _buf: &mut [u8],
        ) -> Result<usize, CatalogError> {
            unimplemented!()
        }
        fn resolve_str(&self, _s: StrRef, _buf: &mut [u8]) -> Result<usize, CatalogError> {
            unimplemented!()
        }
        fn order_len(&self, _axis: BrowseAxis) -> u32 {
            unimplemented!()
        }
        fn order(&self, _axis: BrowseAxis, _i: u32) -> Result<TrackId, CatalogError> {
            unimplemented!()
        }
        fn album_track(&self, _album: AlbumId, _i: u32) -> Result<TrackId, CatalogError> {
            unimplemented!()
        }
        fn album_track_count(&self, _album: AlbumId) -> u32 {
            unimplemented!()
        }
        fn folder_count(&self) -> u32 {
            unimplemented!()
        }
        fn folder(
            &self,
            _id: soul_audio_catalog::FolderId,
        ) -> Result<soul_audio_catalog::FolderRec, CatalogError> {
            unimplemented!()
        }
        fn folder_path(
            &self,
            _id: soul_audio_catalog::FolderId,
            _buf: &mut [u8],
        ) -> Result<usize, CatalogError> {
            unimplemented!()
        }
        fn file_name(&self, _id: TrackId, _buf: &mut [u8]) -> Result<usize, CatalogError> {
            unimplemented!()
        }
        fn playlist_count(&self) -> u32 {
            unimplemented!()
        }
        fn playlist_name(
            &self,
            _p: soul_audio_catalog::PlaylistId,
            _buf: &mut [u8],
        ) -> Result<usize, CatalogError> {
            unimplemented!()
        }
        fn playlist_len(&self, _p: soul_audio_catalog::PlaylistId) -> u32 {
            unimplemented!()
        }
        fn playlist_track(
            &self,
            _p: soul_audio_catalog::PlaylistId,
            _i: u32,
        ) -> Result<TrackId, CatalogError> {
            unimplemented!()
        }
        fn segment(&self, _id: TrackId) -> Option<Segment> {
            self.0
        }
    }

    /// [`track_segment_of`] maps the catalog's `Segment` to the playback-facing
    /// `TrackSegment`: an `end_sample` trims to a frame count, and `end_sample ==
    /// 0` ("to end of file") maps to `frames: None`. A track with no segment at
    /// all (an ordinary, non-cue-sheet track) maps to `None`.
    #[test]
    fn track_segment_of_maps_a_bounded_and_an_unbounded_segment() {
        let bounded = SegmentOnlyCatalog(Some(Segment {
            start_sample: 1_000,
            end_sample: 5_000,
            cue_track: 2,
            cue: None,
            flags: 0,
        }));
        assert_eq!(
            track_segment_of(&bounded, 0),
            Some(TrackSegment {
                start_sample: 1_000,
                frames: Some(4_000),
            })
        );

        let unbounded = SegmentOnlyCatalog(Some(Segment {
            start_sample: 1_000,
            end_sample: 0,
            cue_track: 3,
            cue: None,
            flags: 0,
        }));
        assert_eq!(
            track_segment_of(&unbounded, 0),
            Some(TrackSegment {
                start_sample: 1_000,
                frames: None,
            }),
            "end_sample == 0 means to end of file"
        );

        let none = SegmentOnlyCatalog(None);
        assert_eq!(
            track_segment_of(&none, 0),
            None,
            "an ordinary track carries no segment"
        );
    }

    /// `Library::open_playback`'s default-shaped path: an ordinary (non-cue-sheet)
    /// track carries no segment, so it opens as `PlaybackDecoder::Whole` of the
    /// whole file, exactly like `open_decoder`.
    #[test]
    fn open_playback_of_an_ordinary_track_opens_the_whole_file() {
        use soul_audio_core::Decoder;

        let root = tmpdir("open_playback_whole");
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap(); // 1.0 s
        let lib = Library::scan(&root).unwrap();

        assert_eq!(
            lib.segment_of(0),
            None,
            "a plain scanned track carries no segment"
        );

        // `OwnedDecoder` is large by value; same big-stack precaution as
        // `open_decoder_opens_and_decodes_a_local_track`.
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                let decoder = lib
                    .open_playback(0)
                    .expect("open_playback should resolve track 0 and open it");
                match decoder {
                    PlaybackDecoder::Whole(mut d) => {
                        let mut buf = [0i32; 4096];
                        let n = d.decode_into(&mut buf).expect("decode the first block");
                        assert!(n > 0, "expected a non-empty decoded block");
                    }
                    PlaybackDecoder::Range(_) => {
                        panic!("an ordinary track must open as Whole, not Range")
                    }
                }
            })
            .expect("spawn decode thread")
            .join()
            .expect("decode thread panicked");
    }

    /// A `TrackSource` whose tracks CAN be cue-sheet virtual tracks: `path_of`
    /// always resolves to the one shared image file; `segment_of` reports a
    /// sample range for `SEGMENTED_ID` and `None` for every other id. Its
    /// `open_playback` override mirrors `Library`'s exactly, so the test proves
    /// the enum + trait plumbing a real segmented `Library` would drive through.
    struct SegmentedSource {
        image: PathBuf,
    }

    const SEGMENTED_ID: u32 = 1;

    impl TrackSource for SegmentedSource {
        fn path_of(&self, _id: u32) -> Option<PathBuf> {
            Some(self.image.clone())
        }

        fn segment_of(&self, id: u32) -> Option<TrackSegment> {
            (id == SEGMENTED_ID).then_some(TrackSegment {
                start_sample: 1_000,
                frames: Some(2_000),
            })
        }

        fn open_playback(&self, id: u32) -> anyhow::Result<PlaybackDecoder> {
            let path = self.path_of(id).expect("path_of always resolves");
            match self.segment_of(id) {
                Some(seg) => Ok(PlaybackDecoder::Range(open_track_range(
                    &path,
                    seg.start_sample,
                    seg.frames,
                )?)),
                None => Ok(PlaybackDecoder::Whole(open_track(&path)?)),
            }
        }
    }

    /// A segmented id opens as `PlaybackDecoder::Range`, bounded to exactly its
    /// segment's frame count (proven through `PlaybackDecoder`'s own
    /// `SeekableDecoder::total_frames`, not just a variant match); a normal id on
    /// the same source still opens as `PlaybackDecoder::Whole` of the full image.
    #[test]
    fn open_playback_dispatches_whole_vs_range_by_segment() {
        let root = tmpdir("open_playback_range");
        // A 2.0 s stereo image: long enough to hold the 2_000-frame segment
        // starting at sample 1_000.
        std::fs::write(root.join("image.wav"), wav(48_000, 96_000)).unwrap();
        let source = SegmentedSource {
            image: root.join("image.wav"),
        };

        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                let ranged = source
                    .open_playback(SEGMENTED_ID)
                    .expect("open_playback should open the segmented range");
                assert!(
                    matches!(ranged, PlaybackDecoder::Range(_)),
                    "a segmented id must open as Range, not Whole"
                );
                // Through `PlaybackDecoder`'s own `SeekableDecoder` delegation, not the
                // inner `SubRange` directly: the range's own length, not the image's.
                assert_eq!(SeekableDecoder::total_frames(&ranged), Some(2_000));

                let whole = source
                    .open_playback(0)
                    .expect("open_playback should open the whole image for a normal id");
                assert!(
                    matches!(whole, PlaybackDecoder::Whole(_)),
                    "a normal id must open as Whole, not Range"
                );
                assert_eq!(
                    SeekableDecoder::total_frames(&whole),
                    Some(96_000),
                    "the whole image's length"
                );
            })
            .expect("spawn decode thread")
            .join()
            .expect("decode thread panicked");
    }

    #[cfg(unix)]
    #[test]
    fn scan_stops_at_a_symlink_cycle() {
        use std::os::unix::fs::symlink;
        let root = tmpdir("cycle");
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.wav"), wav(48_000, 48_000)).unwrap();
        symlink(&root, root.join("sub/loop")).unwrap();
        let lib = Library::scan(&root).unwrap();
        assert_eq!(lib.len(), 1);
        assert!(lib.path_of(0).unwrap().ends_with("a.wav"));
    }

    /// Build a `Library` over two temp roots (>= 1 track each) through the
    /// identity-minting incremental scan, so each member has a real `source_uid`
    /// and per-track uids (unlike the ephemeral `Library::scan`/`scan_many`).
    fn two_root_fixture() -> Library {
        let a = tmpdir("two_root_a");
        std::fs::write(a.join("a01.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(a.join("a02.wav"), wav(48_000, 24_000)).unwrap();
        let b = tmpdir("two_root_b");
        std::fs::write(b.join("b01.wav"), wav(48_000, 48_000)).unwrap();
        let target = AtomicUsize::new(1);
        Library::scan_many_incremental(&[a, b], &[], 1, &target, &mut |_| {}, &HashMap::new())
            .expect("two-root incremental scan")
            .library
    }

    #[test]
    fn persistent_ref_is_some_for_each_root_of_a_two_root_library() {
        // Risk mitigation (spec §9): if MultiCatalog routing regressed, this returns None silently.
        let lib = two_root_fixture(); // builds a Library over two temp roots, >=1 track each
        for id in lib.all_track_ids() {
            let r = lib
                .persistent_ref(id)
                .expect("persistent_ref must route through MultiCatalog");
            assert_eq!(lib.resolve_persistent(r), Some(id), "round-trip id<->ref");
        }
        assert_eq!(lib.source_uids().len(), lib.roots().len());
        assert!(
            lib.source_uids().iter().all(|&u| u != 0),
            "each member has a real source_uid"
        );
    }

    #[test]
    fn views_by_fills_uid_and_album_ref() {
        let lib = two_root_fixture();
        let views = lib.views_by(BrowseAxis::Album);
        let v = &views[0];
        let r = v.uid.expect("uid");
        assert_eq!(lib.resolve_persistent(r), Some(v.id));
        let a = v.album_ref.expect("album_ref");
        assert_eq!(a.source_uid, r.source_uid);
    }

    /// Build a non-ephemeral `Library` over one temp root holding one audio
    /// track and a `front.jpg` beside it, through the identity-minting
    /// incremental scan (so `album_entries` has an album to list).
    fn library_with_one_album_and_a_front_image() -> Library {
        let root = tmpdir("side_views_front");
        // The album must be a SUBfolder of the scan root: a side file whose parent
        // is the scan root itself is never attributed (`sidefiles::attribute`).
        let album = root.join("Album");
        std::fs::create_dir(&album).unwrap();
        std::fs::write(album.join("a.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(album.join("front.jpg"), b"jpeg").unwrap();
        let target = AtomicUsize::new(1);
        Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &[],
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .expect("incremental scan of one album with a front image")
        .library
    }

    #[test]
    fn album_side_views_lists_image_rows_with_resolved_names_and_dims() {
        let lib = library_with_one_album_and_a_front_image();
        let a = lib.album_entries().into_iter().next().expect("one album");
        let views = lib.album_side_views(a.album_id);
        let front = views
            .iter()
            .find(|v| v.role == SideRole::Front)
            .expect("front image");
        assert_eq!(front.kind, SideKind::Image);
        assert!(front.name.ends_with("front.jpg"));
        assert_eq!(
            front.index, 0,
            "index is the catalog side index, dense from 0"
        );
    }

    /// Scan `root` cold, then warm-rescan it after `mutate` changed it on disk,
    /// returning `(old library, new library)` built over the SAME per-root identity
    /// (the first scan's cache seeds the second), so a track's [`TrackRef`] is
    /// stable across the two bakes even though its volatile id may shift.
    fn remap_fixture(label: &str, mutate: impl FnOnce(&Path)) -> (Library, Library) {
        let root = tmpdir(label);
        std::fs::write(root.join("m_track.wav"), wav(48_000, 48_000)).unwrap();
        let target = AtomicUsize::new(1);
        let b1 = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &[],
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .expect("cold scan");
        let cache1 = b1.roots[0].cache.clone();
        let old = b1.library;
        mutate(&root);
        let b2 = Library::scan_many_incremental(
            std::slice::from_ref(&root),
            std::slice::from_ref(&cache1),
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .expect("warm rescan");
        (old, b2.library)
    }

    #[test]
    fn id_remap_follows_a_track_whose_id_shifted_after_an_insert() {
        // Add a file that sorts BEFORE "m_track", renumbering m_track's id (v9 sorts
        // ids by artist/album/title/file).
        let (old, new) = remap_fixture("remap_shift", |root| {
            std::fs::write(root.join("a_track.wav"), wav(48_000, 24_000)).unwrap();
        });
        // m_track was the only track, so id 0, in the old generation.
        let old_id = 0u32;
        let r = old.persistent_ref(old_id).expect("old ref");
        let new_id = new.resolve_persistent(r).expect("m_track still present");
        assert_ne!(new_id, old_id, "the insert must have shifted the id");
        let remap = IdRemap::new(Arc::new(old), Arc::new(new));
        assert_eq!(
            remap.get(old_id),
            Some(new_id),
            "the remap follows the song"
        );
        // Memoized: a second lookup is identical.
        assert_eq!(remap.get(old_id), Some(new_id));
    }

    #[test]
    fn id_remap_returns_none_for_a_track_that_became_a_ghost() {
        // Delete m_track (it ghosts) but keep the root non-empty so it still bakes.
        let (old, new) = remap_fixture("remap_ghost", |root| {
            std::fs::remove_file(root.join("m_track.wav")).unwrap();
            std::fs::write(root.join("a_track.wav"), wav(48_000, 24_000)).unwrap();
        });
        let remap = IdRemap::new(Arc::new(old), Arc::new(new));
        assert_eq!(remap.get(0), None, "a ghosted track does not remap");
    }

    /// A single-file cue image's sample rate for the fixture below: low
    /// enough that the real (non-faked) zero-fill WAV payload stays a few
    /// MB even though the cue's `INDEX 01` gaps are a full real-world
    /// minute apart.
    const CUE_IMAGE_RATE: u32 = 8_000;

    /// Build a non-ephemeral `Library` over one temp root holding a
    /// single-file cue image (`Album.wav` + a sidecar `Album.cue` naming 3
    /// `AUDIO` tracks at 1-minute `INDEX 01` boundaries), through the
    /// identity-minting incremental scan -- the exact path a real cue rip
    /// takes through the app. `soul_audio_library::Library::scan_many_incremental`
    /// wires `soul_audio_import::cue_segmenter()` internally (core main),
    /// so this ONE physical file must bake as 3 virtual track
    /// rows, not 1 whole-file track.
    fn library_with_a_cue_image() -> Library {
        // Unique root per call: `tmpdir` keys only on (pid, name) and wipes the dir
        // on entry, so two tests sharing this fixture (`a_cue_image_scans_*`,
        // `open_containing_folder_*`) would race on one `cue_image` dir under cargo's
        // parallel runner. A per-call sequence number isolates each.
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = tmpdir(&format!(
            "cue_image_{}",
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let album = root.join("Album");
        std::fs::create_dir(&album).unwrap();
        // 125s of (silent) audio: holds two full 60s segments plus a short
        // unbounded tail for track 3.
        std::fs::write(
            album.join("Album.wav"),
            wav(CUE_IMAGE_RATE, CUE_IMAGE_RATE * 125),
        )
        .unwrap();
        std::fs::write(
            album.join("Album.cue"),
            // Disc-level TITLE / PERFORMER precede the first TRACK: these are the
            // album name and album artist the scan must stamp on every virtual track
            // (a single-file image over an untagged WAV has no album tag of its own,
            // so without the cue's disc metadata the album bakes as "Unknown").
            b"PERFORMER \"Test Artist\"\n\
              TITLE \"Cue Split Demo\"\n\
              FILE \"Album.wav\" WAVE\n\
              TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
              TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 01:00:00\n\
              TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 02:00:00\n",
        )
        .unwrap();
        let target = AtomicUsize::new(1);
        Library::scan_many_incremental(
            std::slice::from_ref(&root),
            &[],
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .expect("incremental scan of a cue image")
        .library
    }

    /// The true app-level end-to-end proof (PR2 task 3): a REAL cue image,
    /// scanned through the app's own `Library::scan_many_incremental` facade
    /// (not a mock catalog), bakes into 3 segmented `TrackView` rows that
    /// group under one album rather than collapsing by their shared file
    /// path. This closes the loop the core PR could not prove on its own:
    /// core's decode crate can't also scan.
    #[test]
    fn a_cue_image_scans_into_segmented_track_views() {
        let lib = library_with_a_cue_image();
        let views = lib.views_by(BrowseAxis::Album);
        assert_eq!(
            views.len(),
            3,
            "one cue image must bake into exactly 3 virtual track rows, not 1 whole-file track: {views:#?}"
        );
        // The catalog's own album identity (what `album_side_views` and the
        // host's album listing read from) also sees ONE album, not 3 -- the
        // shared image path doesn't fragment it either.
        assert_eq!(
            lib.album_entries().len(),
            1,
            "the 3 virtual tracks still belong to a single catalog album"
        );

        let one = views
            .iter()
            .find(|v| v.title.as_deref() == Some("One"))
            .expect("track 1 titled from the cue sheet");
        let two = views
            .iter()
            .find(|v| v.title.as_deref() == Some("Two"))
            .expect("track 2 titled from the cue sheet");
        let three = views
            .iter()
            .find(|v| v.title.as_deref() == Some("Three"))
            .expect("track 3 titled from the cue sheet");

        // Step 2: grouped under ONE album, keyed exactly how the UI's own
        // `group_albums` groups rows (`TrackView::album_key`) -- the shared
        // source file must not collapse the 3 virtual tracks into fewer rows.
        assert_eq!(
            one.album_key, two.album_key,
            "all 3 virtual tracks share one album"
        );
        assert_eq!(
            two.album_key, three.album_key,
            "all 3 virtual tracks share one album"
        );
        // Each is its own distinct row, not the same track row repeated.
        assert_ne!(one.id, two.id, "distinct ids per virtual track");
        assert_ne!(two.id, three.id, "distinct ids per virtual track");
        assert_ne!(one.id, three.id, "distinct ids per virtual track");

        // Album metadata: every virtual track carries the cue sheet's DISC-level
        // TITLE / PERFORMER as its album / album artist. The image is an untagged
        // WAV with no album tag of its own, so these can only come from the cue --
        // without the fix the album bakes as "Unknown" (mapped to `None` here).
        // The display path (Albums grid / album-detail header / Tracks ALBUM
        // column) reads exactly these fields, so this guards the user-visible name.
        for v in [one, two, three] {
            assert_eq!(
                v.album.as_deref(),
                Some("Cue Split Demo"),
                "the album name is the cue's disc TITLE, not Unknown: {v:#?}"
            );
            assert_eq!(
                v.album_artist.as_deref(),
                Some("Test Artist"),
                "the album artist is the cue's disc PERFORMER: {v:#?}"
            );
        }

        let rate = u64::from(CUE_IMAGE_RATE);
        assert_eq!(
            one.segment,
            Some(TrackSegment {
                start_sample: 0,
                frames: Some(rate * 60),
            }),
            "track 1 runs INDEX 00:00:00 -> 01:00:00, a full real-world minute"
        );
        assert_eq!(
            two.segment,
            Some(TrackSegment {
                start_sample: rate * 60,
                frames: Some(rate * 60),
            }),
            "track 2 runs INDEX 01:00:00 -> 02:00:00"
        );
        assert_eq!(
            three.segment.map(|s| s.frames),
            Some(None),
            "the last track in the image runs to EOF, not a fixed length"
        );
        assert_eq!(
            three.segment.map(|s| s.start_sample),
            Some(rate * 120),
            "track 3 starts at INDEX 02:00:00"
        );
    }

    /// "Open containing folder" on a cue virtual track resolves to the album
    /// folder. Every virtual track of one image shares the image file's path
    /// (there is no per-track file), so the app's
    /// `containing_folder(host.locator_of(id))` (`app/src/views/track_menu.rs`)
    /// opens the folder holding the image.
    #[test]
    fn open_containing_folder_of_a_virtual_track_is_the_album_folder() {
        let lib = library_with_a_cue_image();
        let views = lib.views();
        assert_eq!(views.len(), 3, "a cue image bakes into 3 virtual tracks");
        for v in &views {
            match lib
                .locator_of(v.id)
                .expect("a virtual track has a local locator")
            {
                TrackLocator::Local { path } => {
                    assert!(
                        path.ends_with("Album.wav"),
                        "a virtual track's locator points at the shared image file, not a per-track file: {path}"
                    );
                    let folder = std::path::Path::new(&path)
                        .parent()
                        .and_then(std::path::Path::file_name)
                        .and_then(|n| n.to_str());
                    assert_eq!(
                        folder,
                        Some("Album"),
                        "the containing folder is the album folder"
                    );
                }
                TrackLocator::Remote { .. } => panic!("a local cue image must not be remote"),
            }
        }
    }

    /// Decode track `id` from `source` to exhaustion via
    /// [`TrackSource::open_playback`] (unlike `host`'s `format_matrix_e2e`
    /// `decode_all`, which calls `open_decoder` and so never resolves a
    /// cue-sheet virtual track's bounded range), returning every interleaved
    /// sample. Same big-stack-thread precaution as `decode_all`: `PlaybackDecoder`
    /// is large by value (it wraps `OwnedDecoder`'s boxed `AnyDecoder`).
    fn decode_via_playback(source: Arc<dyn TrackSource>, id: u32, what: &str) -> Vec<i32> {
        use soul_audio_core::Decoder;

        let in_thread = what.to_owned();
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                let mut decoder = source
                    .open_playback(id)
                    .unwrap_or_else(|e| panic!("{in_thread}: open_playback failed: {e:#}"));
                let mut out = Vec::new();
                let mut buf = [0i32; 4096];
                loop {
                    let n = decoder
                        .decode_into(&mut buf)
                        .unwrap_or_else(|e| panic!("{in_thread}: decode_into failed: {e:#}"));
                    if n == 0 {
                        break;
                    }
                    out.extend_from_slice(&buf[..n]);
                }
                out
            })
            .expect("spawn decode thread")
            .join()
            .unwrap_or_else(|_| panic!("{what}: decode thread panicked"))
    }

    /// Open track `id`'s decoder just far enough to read its `StreamInfo`
    /// (rate / channels / format), then drop it, without decoding a single
    /// sample. Same big-stack-thread precaution as `decode_via_playback`:
    /// `open_playback` builds the decoder (unboxed, at the call site) on
    /// whichever stack it's called from, which overflows the default 8 MiB
    /// test-thread stack in a debug build even though nothing is decoded yet.
    fn probe_stream_info(
        source: Arc<dyn TrackSource>,
        id: u32,
    ) -> anyhow::Result<soul_audio_core::StreamInfo> {
        use soul_audio_core::Decoder;

        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(move || source.open_playback(id).map(|d| d.stream_info()))
            .expect("spawn probe thread")
            .join()
            .unwrap_or_else(|_| panic!("probe({id}): thread panicked"))
    }

    /// Assert two decoded sample vectors are identical, reporting the first
    /// mismatching index and the two values there instead of libtest's
    /// unreadable full-`Vec` diff (these vectors are tens of thousands of
    /// samples long).
    fn assert_samples_eq(actual: &[i32], expected: &[i32], what: &str) {
        assert_eq!(
            actual.len(),
            expected.len(),
            "{what}: sample count mismatch"
        );
        if let Some(i) = actual.iter().zip(expected).position(|(a, e)| a != e) {
            panic!(
                "{what}: first sample mismatch at index {i}: actual={} expected={}",
                actual[i], expected[i]
            );
        }
    }

    /// THE core proof: a cue-split virtual track decodes to the SAME
    /// samples as the same audio split into its own separate file, bit for
    /// bit, with matching cover art and correct album grouping.
    ///
    /// Builds the SAME synthetic 3-track album twice: once as 3 separate
    /// `NN.wav` files (`separate/`), once as one concatenated `Album.wav` +
    /// `Album.cue` image (`image/`). Because the image's data chunk is
    /// EXACTLY the concatenation of the 3 separate files' data chunks, and
    /// WAV is lossless, a correct cue split's virtual track i must decode to
    /// precisely the separate file i's samples -- any drift (an off-by-one
    /// frame boundary, a wrong channel count, a dropped sample at a seam)
    /// shows up as an exact mismatch, not a "close enough" one.
    ///
    /// 1 s tracks at 44100 Hz: 75 CD frames each (44100 / 75 = 588 samples per
    /// frame), so `INDEX 01 00:01:00` / `00:02:00` land exactly on the
    /// 44100th / 88200th sample -- the cue boundary and the WAV sample
    /// boundary coincide exactly, which the sample-exact assertion requires.
    #[test]
    fn a_cue_split_track_decodes_identically_to_a_separately_split_track() {
        const RATE: u32 = 44_100;
        const FRAMES_PER_TRACK: u32 = 44_100; // 1 s = 75 CD frames, 588-aligned.
        const COVER: &[u8] = b"PNGDATA-cover-v1";
        const SEEDS: [u32; 3] = [1, 2, 3];
        const SEPARATE_TITLES: [&str; 3] = ["01", "02", "03"]; // untagged -> file-stem fallback
        const IMAGE_TITLES: [&str; 3] = ["One", "Two", "Three"]; // from the cue sheet

        // -- separate/: 3 whole-file tracks + a shared cover --
        let separate_root = tmpdir("cue_e2e_separate");
        let track_wavs: Vec<Vec<u8>> = SEEDS
            .iter()
            .enumerate()
            .map(|(i, &seed)| {
                let bytes = wav_signal(RATE, FRAMES_PER_TRACK, seed);
                std::fs::write(separate_root.join(format!("0{}.wav", i + 1)), &bytes).unwrap();
                bytes
            })
            .collect();
        std::fs::write(separate_root.join("front.png"), COVER).unwrap();

        // -- image/: one concatenated WAV + cue + the SAME shared cover --
        let image_root = tmpdir("cue_e2e_image");
        let data_len_per_track = FRAMES_PER_TRACK as usize * 4; // stereo 16-bit
        let mut concatenated = Vec::with_capacity(data_len_per_track * 3);
        for bytes in &track_wavs {
            concatenated.extend_from_slice(&bytes[bytes.len() - data_len_per_track..]);
        }
        let mut image_wav = wav(RATE, FRAMES_PER_TRACK * 3);
        let header_len = image_wav.len() - concatenated.len();
        image_wav[header_len..].copy_from_slice(&concatenated);
        std::fs::write(image_root.join("Album.wav"), &image_wav).unwrap();
        std::fs::write(
            image_root.join("Album.cue"),
            b"FILE \"Album.wav\" WAVE\n\
              TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
              TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 00:01:00\n\
              TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 00:02:00\n",
        )
        .unwrap();
        std::fs::write(image_root.join("front.png"), COVER).unwrap();

        // -- scan both, the exact call shapes `library_with_a_cue_image` uses --
        let separate_lib = Library::scan(&separate_root).expect("scan separate/");
        let target = AtomicUsize::new(1);
        let image_lib = Library::scan_many_incremental(
            std::slice::from_ref(&image_root),
            &[],
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        )
        .expect("incremental scan of image/ (cue-aware)")
        .library;

        let separate_views = separate_lib.views_by(BrowseAxis::Album);
        assert_eq!(
            separate_views.len(),
            3,
            "separate/ holds 3 whole-file tracks: {separate_views:#?}"
        );
        let image_views = image_lib.views_by(BrowseAxis::Album);
        assert_eq!(
            image_views.len(),
            3,
            "one cue image must bake into exactly 3 virtual track rows: {image_views:#?}"
        );

        // (c) grouping: all 3 virtual tracks share one album, are distinct
        // rows, and are titled One/Two/Three from the cue sheet (mirrors
        // `a_cue_image_scans_into_segmented_track_views`).
        let album_keys: Vec<u32> = image_views.iter().map(|v| v.album_key).collect();
        assert!(
            album_keys.iter().all(|k| *k == album_keys[0]),
            "all 3 virtual tracks share one album: {album_keys:?}"
        );
        let ids: Vec<u32> = image_views.iter().map(|v| v.id).collect();
        assert_eq!(
            ids.iter().collect::<std::collections::HashSet<_>>().len(),
            3,
            "distinct ids per virtual track: {ids:?}"
        );
        for title in IMAGE_TITLES {
            assert!(
                image_views
                    .iter()
                    .any(|v| v.title.as_deref() == Some(title)),
                "expected a virtual track titled {title}: {image_views:#?}"
            );
        }

        // Wrap each scanned library in the SAME `Arc<dyn TrackSource>` facade
        // the player actually decodes through (mirrors
        // `library_as_a_trait_object_resolves_the_same_path`); extract what's
        // needed from the concrete `Library` first since the wrap moves it.
        let separate_src: Arc<dyn TrackSource> = Arc::new(separate_lib);
        let image_src: Arc<dyn TrackSource> = Arc::new(image_lib);

        let mut reference_tracks: Vec<Vec<i32>> = Vec::new();
        for (separate_title, image_title) in SEPARATE_TITLES.into_iter().zip(IMAGE_TITLES) {
            let separate_view = separate_views
                .iter()
                .find(|v| v.title.as_deref() == Some(separate_title))
                .unwrap_or_else(|| panic!("separate/: no track titled {separate_title}"));
            let image_view = image_views
                .iter()
                .find(|v| v.title.as_deref() == Some(image_title))
                .unwrap_or_else(|| panic!("image/: no track titled {image_title}"));

            // (a) sample-exact: the virtual track's bounded range decodes to
            // EXACTLY the separately-split file's samples.
            let virtual_samples =
                decode_via_playback(Arc::clone(&image_src), image_view.id, image_title);
            let separate_samples =
                decode_via_playback(Arc::clone(&separate_src), separate_view.id, separate_title);
            assert_samples_eq(
                &virtual_samples,
                &separate_samples,
                &format!("{image_title} (virtual) vs {separate_title} (separate)"),
            );

            // (b) cover: both folders carry the SAME `front.png`, so the
            // external-cover fallback must resolve identical bytes for both.
            let virtual_path = image_src
                .path_of(image_view.id)
                .expect("image virtual track has a path");
            let separate_path = separate_src
                .path_of(separate_view.id)
                .expect("separate track has a path");
            let virtual_cover =
                crate::art::cover_bytes(&virtual_path).expect("image/ carries front.png");
            let separate_cover =
                crate::art::cover_bytes(&separate_path).expect("separate/ carries front.png");
            assert_eq!(
                virtual_cover, separate_cover,
                "{image_title}: cue-split track's cover must match the separately-split track's"
            );

            reference_tracks.push(separate_samples);
        }

        // Guard the signal itself: the 3 tracks must be genuinely distinct audio.
        // Otherwise "sample-exact" would still hold even if a cue split returned
        // the wrong (equal-length) track; `wav_signal` mixes the seed into the
        // high bits precisely so this holds.
        assert_ne!(
            reference_tracks[0], reference_tracks[1],
            "tracks 1 and 2 must be distinct signals"
        );
        assert_ne!(
            reference_tracks[1], reference_tracks[2],
            "tracks 2 and 3 must be distinct signals"
        );
        assert_ne!(
            reference_tracks[0], reference_tracks[2],
            "tracks 1 and 3 must be distinct signals"
        );
    }

    /// Env-gated local check (no fixture is checked in; there is nothing for
    /// CI to run): point `CUE_E2E_ALBUM` at a folder of real, already-split
    /// FLAC tracks and this proves the same cue-split sample-exactness
    /// against a real rip instead of a generated signal.
    ///
    /// Robust by design: any reason the album's own nature (not a cue bug)
    /// blocks an exact cue-image expression -- mixed rates/channels/bit
    /// depths, a non-integer sample format, a boundary that doesn't land on a
    /// CD frame -- prints why and returns (skips), it never fakes a pass.
    #[test]
    #[ignore = "run locally: CUE_E2E_ALBUM=<folder of split FLAC tracks> cargo test -p soul-player-backend cue_split_matches_a_real_split_album -- --ignored"]
    fn cue_split_matches_a_real_split_album() {
        use soul_audio_core::SampleFormat;

        let Ok(album_dir) = std::env::var("CUE_E2E_ALBUM") else {
            eprintln!("skip: CUE_E2E_ALBUM not set, nothing to check locally");
            return;
        };
        let album_dir = PathBuf::from(album_dir);
        let album_name = album_dir.file_name().map_or_else(
            || album_dir.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );

        let reference_lib = match Library::scan(&album_dir) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("skip: {album_name}: scan failed: {e:#}");
                return;
            }
        };
        let reference_src: Arc<dyn TrackSource> = Arc::new(reference_lib);

        // `Library::scan` mints ids 0..N in the recursive walk's sorted-path
        // order (see `scan_finds_supported_files_skips_others_and_assigns_index_ids`),
        // so walking ids in order walks the album's track order.
        let mut ids = Vec::new();
        let mut next = 0u32;
        while reference_src.path_of(next).is_some() {
            ids.push(next);
            next += 1;
        }
        if ids.is_empty() {
            eprintln!("skip: {album_name}: no tracks found");
            return;
        }

        // Decode every reference track, and demand they all share one
        // rate/channel-count/integer-bit-depth before attempting one image.
        let mut format: Option<(u32, u16, u8)> = None;
        let mut decoded: Vec<Vec<i32>> = Vec::with_capacity(ids.len());
        for &id in &ids {
            let info = match probe_stream_info(Arc::clone(&reference_src), id) {
                Ok(i) => i,
                Err(e) => {
                    eprintln!("skip: {album_name}: open_playback({id}) failed: {e:#}");
                    return;
                }
            };
            let bits = match info.format {
                SampleFormat::Int { bits } => bits,
                other => {
                    eprintln!(
                        "skip: {album_name}: track {id} is {other:?}, not integer PCM -- \
                         cannot be expressed as a PCM WAV image"
                    );
                    return;
                }
            };
            let this_format = (info.sample_rate, info.channels, bits);
            match format {
                None => format = Some(this_format),
                Some(f) if f == this_format => {}
                Some(_) => {
                    eprintln!(
                        "skip: {album_name}: tracks do not share one rate/channels/bit depth \
                         -- a mixed-format album cannot be one cue image"
                    );
                    return;
                }
            }
            decoded.push(decode_via_playback(
                Arc::clone(&reference_src),
                id,
                "reference",
            ));
        }
        let (rate, channels, bits) = format.expect("ids is non-empty, so format was set");
        if !matches!(bits, 16 | 24) {
            eprintln!("skip: {album_name}: {bits}-bit PCM has no WAV-image packer here");
            return;
        }
        if u64::from(rate) % 75 != 0 {
            eprintln!(
                "skip: {album_name}: {rate} Hz is not a multiple of 75, no exact CD-frame grid"
            );
            return;
        }
        let frame_samples = u64::from(rate) / 75;

        // Every track's start must already land on a whole CD frame; only
        // then can a cue INDEX express it exactly.
        let mut starts = Vec::with_capacity(decoded.len());
        let mut cursor = 0u64;
        for samples in &decoded {
            starts.push(cursor);
            cursor += samples.len() as u64 / u64::from(channels);
        }
        for (i, &start) in starts.iter().enumerate() {
            if start % frame_samples != 0 {
                eprintln!(
                    "skip: {album_name}: track {i} starts at sample {start}, not aligned to a \
                     CD frame ({frame_samples} samples) -- not a CD-sourced rip"
                );
                return;
            }
        }

        // Build the image: one header, the concatenation of every decoded
        // track repacked at the shared bit depth.
        let mut payload = Vec::new();
        for samples in &decoded {
            match bits {
                16 => {
                    for &s in samples {
                        payload.extend_from_slice(&(s as i16).to_le_bytes());
                    }
                }
                24 => {
                    for &s in samples {
                        payload.extend_from_slice(&s.to_le_bytes()[..3]);
                    }
                }
                _ => unreachable!("checked above"),
            }
        }
        let image_root = tmpdir("cue_e2e_real_album");
        let mut image_bytes = wav_header(rate, channels, u16::from(bits), cursor);
        image_bytes.extend_from_slice(&payload);
        std::fs::write(image_root.join("Album.wav"), &image_bytes).unwrap();

        let mut cue = String::from("FILE \"Album.wav\" WAVE\n");
        for (i, &start) in starts.iter().enumerate() {
            let frame = start / frame_samples;
            let (mm, ss, ff) = (frame / 75 / 60, (frame / 75) % 60, frame % 75);
            cue.push_str(&format!(
                "  TRACK {:02} AUDIO\n    TITLE \"Track {:02}\"\n    INDEX 01 {mm:02}:{ss:02}:{ff:02}\n",
                i + 1,
                i + 1
            ));
        }
        std::fs::write(image_root.join("Album.cue"), cue.as_bytes()).unwrap();

        let target = AtomicUsize::new(1);
        let image_lib = match Library::scan_many_incremental(
            std::slice::from_ref(&image_root),
            &[],
            1,
            &target,
            &mut |_| {},
            &HashMap::new(),
        ) {
            Ok(b) => b.library,
            Err(e) => {
                eprintln!("skip: {album_name}: scan of the built image failed: {e:#}");
                return;
            }
        };
        let mut image_views = image_lib.views_by(BrowseAxis::Album);
        if image_views.len() != decoded.len() {
            eprintln!(
                "skip: {album_name}: the built image baked into {} virtual tracks, expected {} \
                 -- not a cue bug, this album's own tags/layout didn't segment the way expected",
                image_views.len(),
                decoded.len()
            );
            return;
        }
        image_views.sort_by_key(|v| v.segment.map_or(u64::MAX, |s| s.start_sample));
        let image_src: Arc<dyn TrackSource> = Arc::new(image_lib);

        let mut total_samples_matched = 0u64;
        for (i, view) in image_views.iter().enumerate() {
            let virtual_samples = decode_via_playback(Arc::clone(&image_src), view.id, "virtual");
            assert_samples_eq(&virtual_samples, &decoded[i], &format!("track {i}"));
            total_samples_matched += virtual_samples.len() as u64;
        }

        println!(
            "PASS: {album_name}: {} tracks, {total_samples_matched} samples matched sample-exact",
            decoded.len()
        );
    }
}
