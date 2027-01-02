//! Desktop assembly over `soul-player-backend`: picks the audio sink, owns the
//! live `Library`, fans backend events out to subscribers, and exposes the one
//! `PlayerHandle` the Rune UI head binds to.
//!
//! Unsafe policy: `deny(unsafe_code)` crate-wide (not `forbid`) so exactly ONE module,
//! `device_format::raw_volume`, may `#[allow(unsafe_code)]` for the Win32 raw-volume
//! calls that FAT32-formatting the device SD requires (#37, approved). The isolation is
//! asserted by `tests/architecture.rs`; every other module stays unsafe-free.
#![deny(unsafe_code)]
// Every public item on this host surface (the PlayerHandle API, the remote/device
// DTOs, the analyzer frames) must be documented, enforced as a build gate so a new
// undocumented `pub` item fails CI rather than relying on docs-as-culture.
#![deny(missing_docs)]

// Licensing guard: AAC is a Via LA patent pool and a clean-room decoder doesn't clear it, so
// soul-audio-core keeps AAC decode behind an opt-in `aac` feature that shipped soul products
// (this player included) must leave OFF. Cargo unifies features across the whole graph, so
// this fails the BUILD if anything in it turns AAC on.
const _: () = assert!(
    !soul_audio_core::AAC_ENABLED,
    "soul-audio-core's `aac` feature is on: shipped soul products must not decode AAC (patent \
     licensing). Remove `features = [\"aac\"]` wherever it was added."
);

pub mod analyzer;
// Bake the Listener's on-SD catalog (`.soulidx` + `art.blob`) for an imported tree,
// reusing the shared scan+bake pipeline (#51). The firmware reads this instead of
// walking the FAT.
pub mod device_catalog;
// Format the device SD as FAT32 (#37): a safe fatfs-based core + target-safety checks.
// The privileged raw-volume write (isolated unsafe) is added alongside.
pub mod device_format;
pub mod device_transport;
// e-ink cover transform (#105): downscale + greyscale-quantize decoded album art
// for the device's e-ink panel. Pure pixel math, host-tested; the import pipeline
// wires decode/encode around it.
pub mod eink_cover;
pub mod eq;
// Firmware update check (#105): compare the connected device's version against
// the latest Soul Audio Listener GitHub release. Check only; flashing is later.
pub mod firmware_flash;
pub mod firmware_update;
pub mod generated_cover;
// The (dev-only) hardware device manager's USB transport: a pure-Rust `nusb`
// hotplug watcher over a connected Soul Audio device, and (later) in-process
// firmware flashing. No external toolchain is ever run from here (ADR 0020).
pub mod hardware;
// The device vendor wire protocol (shared with the Listener firmware). Re-exported
// because `hardware::DeviceReport` exposes these types in its public API, so a
// consumer (and the device-manager e2e tests) must be able to name them.
pub use soul_usb_protocol;
mod media_remote; // Task 2 fills this in; declare it now so the crate layout is set.
// Public (not just `mod`) so the crate's own integration tests
// (`tests/remote_e2e.rs`, a separate crate) can drive the exact same
// login/fetch_index/RemoteLibrary/DownloadCache path
// `add_remote_source` uses below, rather than re-implementing the wire
// protocol a second time just to prove a downloaded track decodes.
pub mod remote;
mod sink;
mod source_ref;
use source_ref::{FolderConfig, HandleRoots, apply_refreshed, dedup_configs};
pub use source_ref::{PathResolver, ResolvedRoot, SourceRef, SourceResolver};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use notify_debouncer_full::notify::event::{EventKind, ModifyKind, RenameMode};
use notify_debouncer_full::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{
    DebounceEventResult, DebouncedEvent, Debouncer, RecommendedCache, new_debouncer,
};
use soul_audio_library::{LibraryStore, RescanOutcome, StoreWriteError};
use soul_player_backend::library::TrackSource;
use soul_player_backend::{AudioPlayer, IndexBlob, Library, OutputConfig, cover_bytes};
use sysinfo::{MINIMUM_CPU_UPDATE_INTERVAL, System};

use remote::{DownloadCache, MediaFetch, RemoteLibrary, RemoteServer, TokenStore};

pub use analyzer::{
    FLOOR_DB, LiveLoudnessFrame, LiveLoudnessShared, SPECTRUM_COLS, SpectrumFrame, SpectrumShared,
};
pub use eq::{
    Band, BandKind, DspChain, DspKind, DspShared, DspUnit, EqUnit, FREQ_MAX, FREQ_MIN,
    GAIN_LIMIT_DB, LimiterConfig, MAX_BANDS, Profile, ProfileSet, Q_MAX, Q_MIN, band_magnitude_db,
    chain_with_headroom, default_bands, eq_magnitude_db, format_autoeq, headroom_db, parse_autoeq,
};
pub use sink::{EXCLUSIVE_SUPPORTED, ExclusiveStatus, SinkMode};
/// The portable audio-profile exchange format (the `*Cfg` serde structs), re-exported
/// so a UI head reaches it through the one host contract. The desktop persists/exports
/// through these; the DAP reads the same shapes.
pub use soul_audio_dsp::format;
/// The write-path "managed library" organizer (stateless `plan`/`apply` into a
/// path-template tree), re-exported so a UI head calls it through the one host
/// contract rather than taking its own core git dependency.
pub use soul_audio_organize as organize;
/// The shared no_std playlist model (durable locator + metadata snapshot,
/// editable ordered playlist, cover selection), re-exported so a UI head
/// reaches them through the one host contract rather than taking its own
/// core git dependency. `soul-player-backend` depends on this same crate
/// (see `types.rs`), so this is the one `TrackLocator`/`Playlist` identity
/// shared by backend, host and app.
pub use soul_audio_playlist::{
    HexU64, Playlist, PlaylistCover, PlaylistEntry, PlaylistId, ResolvedPlaylist, TrackLocator,
    TrackSnapshot, choose_playlist_cover, entries_fingerprint, first_distinct_album_indices,
    select_cover, slugify,
};
use soul_player_backend::RelinkError;
pub use soul_player_backend::{
    AlbumUidRef, ArtistCredit, BrowseAxis, Command, Cover, DiscSection, EmbedWriter, Event,
    GhostReason, IDENTITY_VERSION, IdRemap, Identity, ImageFormat, LoudnessAnalysisMode, MetaField,
    Metadata, MetadataWrite, NoopPersister, OverlayStore, PlayState, QueueState, RepeatMode,
    ReplayGainMode, SCAN_CACHE_VERSION, ScanCache, ScanPhase, ScanProgress, ScanStatePersister,
    SideKind, SideRole, SideView, SignalPath, SkipReason, SkippedGroup, SourceCodec, SourceFormat,
    Tick, TrackEdit, TrackLoudness, TrackRef, TrackView, WriteReport, album_identity_key,
    album_tracklist, apply_overrides, disc_track_key, field_bits, is_unlocated_album_identity_key,
    journal, unlocated_album_identity_key,
};

/// The sanctioned media layer, re-exported so the app can reach it without a direct
/// `soul-audio-*` dependency (the app depends only on this crate).
pub mod media {
    /// The host's `RemoteMediaSource` impl (bridges to `PlayerHandle`'s remote
    /// cover/side plumbing); see `crate::media_remote`.
    pub use crate::media_remote::HostRemote;
    pub use soul_audio_media::{
        AlbumKey, ArtSource, DisplaySize, EncodedImage, Image, MediaConfig, MediaEntity,
        MediaFrame, MediaRequest, MediaStore, RemoteMediaSource, Tier, album_seed, artist_seed,
        decode_local_image,
    };
}

/// The core library type, re-exported so the app can name the `Arc<_>` it passes to
/// `MediaStore::new` without depending on `soul-audio-library` directly.
pub use soul_audio_library::Library as CoreLibrary;

/// The lyric model + parsers, re-exported so the app names `Lyrics` / `LyricLine` /
/// `LyricWord` / `LyricsKind` (and the parse entry points) through the host, without a
/// direct `soul-audio-lyrics` dependency. The lyrics UI reads these off
/// [`PlayerHandle::lyrics_for`].
pub use soul_audio_lyrics as lyrics;

type Subscriber = Box<dyn Fn(Event) + Send>;
/// A handler for a background (watcher-triggered) library refresh (see
/// [`PlayerHandle::on_watch_update`]).
type WatchSubscriber = Box<dyn Fn(WatchUpdate) + Send>;
/// A handler for live scan progress: `Some(p)` per tick *during* a rescan, then a
/// single terminal `None` when it finishes (success or error), so the UI can show
/// and then reliably retire a progress indicator (see
/// [`PlayerHandle::on_scan_progress`]).
type ScanProgressSubscriber = Box<dyn Fn(Option<ScanProgress>) + Send>;

/// A registered list of event subscribers over payload `T`, the shape behind the
/// `subscribers` / `watch_subscribers` / `scan_progress_subscribers` mutexes, generic so one
/// [`fan_out`] serves all three.
type Subscribers<T> = Mutex<Vec<Box<dyn Fn(T) + Send>>>;

/// The most sources (local folders + remote servers, combined) that can be configured at
/// once. The core packs a source index into a compound track id with `SOURCE_BITS = 4`, so
/// `MultiCatalog::new` asserts `<= 16` members and a 17th would panic the scan thread; the add
/// methods ([`PlayerHandle::add_folder`] / [`PlayerHandle::add_remote_source_with_tokens`])
/// refuse before it can, and the UI reads this to show a clear message rather than attempt it.
pub const MAX_SOURCES: usize = 16;

/// Fan `payload` out to every subscriber, isolating each callback so one misbehaving
/// subscriber can't take down the whole event stream. A panicking callback is **caught**
/// (`catch_unwind`) rather than allowed to unwind through the held lock, which would POISON the
/// `Mutex` and brick every future `emit`/`broadcast`; and a lock already poisoned by some other
/// path is recovered (`into_inner`) instead of propagating the panic. Callbacks are expected to
/// be cheap (they marshal onto the app's UI thread), so holding the lock across them is fine.
fn fan_out<T: Clone>(subs: &Subscribers<T>, payload: T) {
    let subs = subs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for sub in subs.iter() {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sub(payload.clone()))).is_err()
        {
            tracing::error!("an event subscriber panicked; isolated so the others still fire");
        }
    }
}

/// Files one rescan walked past without importing: `(root, groups)` for each root
/// that skipped any, counted per extension with the reason.
type Skips = Vec<(PathBuf, Vec<SkippedGroup>)>;

/// What one rescan produced: the library refresh to broadcast, plus the two
/// after-the-fact notices a UI reports, what vanished, and what was passed over.
///
/// A struct rather than a widening tuple because the notices are emitted by the
/// CALLER, deliberately after the refresh is broadcast (so the list already
/// reflects a deletion when the "N removed" notice lands), and an unnamed
/// `(_, _, _)` at four call sites makes that ordering contract easy to get wrong.
struct ScanReport {
    update: WatchUpdate,
    scan_events: Vec<RootScanEvents>,
    skipped: Skips,
}

/// The per-root reconciliation deltas a committed scan found against its prior
/// cache, for the missing / moved / relinked notices. Built only for roots whose
/// scan **committed** (its identity persisted), so a held-back root never reports
/// a change its published library doesn't reflect.
struct RootScanEvents {
    /// The source root these deltas are for.
    root: PathBuf,
    /// Tracks whose files vanished and could not be matched to a new path (newly
    /// ghosted) this scan; drives [`Event::TracksMissing`].
    missing: usize,
    /// Files that moved to a new path within the root (uid carried); drives
    /// [`Event::TracksMoved`].
    moved: usize,
    /// Ghosts matched to a path again this scan; drives [`Event::TracksRelinked`].
    relinked: usize,
}

/// A vanished track (a "ghost") a head renders in its Missing files view: a
/// snapshot of what the file was, its last known path, and the stable identity a
/// relink/purge addresses it by. Flattened from a root's [`ScanCache::ghosts`]
/// with the root + its `source_uid` attached, so one list spans every source and
/// each row knows which cache it belongs to. Pure data (no core types leak), so
/// the app's [`missing`](../../app) model can be unit-tested without a library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GhostView {
    /// The source root whose cache holds this ghost (the root a relink/purge
    /// targets).
    pub root: PathBuf,
    /// That root's random library id, so a head can key user data on the full
    /// `(source_uid, uid)` [`TrackRef`] exactly as a live track's.
    pub source_uid: u64,
    /// The ghost's stable per-source uid (the key a relink keeps and a purge
    /// forgets).
    pub uid: u32,
    /// The album uid the track belonged to (for grouping ghosts by album).
    pub album_uid: u32,
    /// The last-known title tag, so the row reads like the track did even though
    /// the file is gone.
    pub title: String,
    /// The last-known artist tag.
    pub artist: String,
    /// The last-known album tag (also groups ghosts by release).
    pub album: String,
    /// The track's last absolute path (where it was before it vanished): the
    /// folder a "Locate…" dialog opens in and the text the row shows.
    pub last_path: PathBuf,
    /// Unix seconds of the scan that first found it missing (not when it was last
    /// played): the "missing since" the row renders.
    pub missing_since_s: u32,
    /// Why it became a ghost ([`GhostReason::Missing`] = the file is gone,
    /// [`GhostReason::Unreadable`] = present but could not be read).
    pub reason: GhostReason,
}

/// What a successful [`relink_ghost`](PlayerHandle::relink_ghost) did: the live
/// file now carries the ghost's `uid`, and (if the file already held a different
/// identity) the uid that identity was displaced to, as a fresh ghost at that
/// path. A head can note "one missing track was resolved" without re-reading the
/// list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelinkOutcome {
    /// The uid the chosen file now carries (the relinked ghost's uid).
    pub uid: u32,
    /// `Some(old)` when the chosen file already held a *different* live identity,
    /// now displaced to a new ghost at that path (it can be relinked elsewhere or
    /// purged); `None` when the file held no prior identity.
    pub displaced: Option<u32>,
}

/// Why a [`relink_ghost`](PlayerHandle::relink_ghost) was refused. The core
/// [`RelinkError`] cases plus the two the host enforces before calling core (the
/// file must be a live track inside the same source root) and the persistence
/// failure that rolls the relink back. A head maps each to a localized message;
/// none of these panic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelinkFailure {
    /// No ghost with this uid lives in the root anymore (already relinked or
    /// purged, or the list the head holds is stale).
    UnknownGhost(u32),
    /// The chosen file is not a live, whole-file track at that path (it is
    /// missing, could not be read, or is a cue/image container): nothing to give
    /// the ghost's identity to.
    UnknownPath(PathBuf),
    /// A live track elsewhere already carries the ghost's uid, so relinking would
    /// duplicate it; carries that track's path.
    UidInUse(PathBuf),
    /// The chosen file is not under this source root (a relink only re-points a
    /// ghost at a file the same source already owns).
    OutsideRoot(PathBuf),
    /// No scan cache exists for this root (it is not a configured, scanned
    /// source).
    UnknownRoot(PathBuf),
    /// The relink was applied in memory but its identity could not be persisted
    /// durably, so it was rolled back (the on-disk state is unchanged); carries
    /// the I/O error text. [`purge_ghosts`](PlayerHandle::purge_ghosts) reuses it
    /// for the same rollback contract.
    NotSaved(String),
    /// The relink was durably persisted, but the follow-up rebake could not
    /// republish the library, so the file is not yet live in the open library
    /// (the next rescan will publish it); carries the error text. The on-disk
    /// relink stands, it is only the in-memory view that is stale.
    NotPublished(String),
}

impl From<RelinkError> for RelinkFailure {
    fn from(e: RelinkError) -> Self {
        match e {
            RelinkError::UnknownGhost(uid) => RelinkFailure::UnknownGhost(uid),
            RelinkError::UnknownPath(path) => RelinkFailure::UnknownPath(path),
            RelinkError::UidInUse(path) => RelinkFailure::UidInUse(path),
        }
    }
}

/// Map a [`soul_audio_library::StoreWriteError`] (the store's write-side failure) to
/// the host's [`RelinkFailure`], the UI-facing refusal both `relink_ghost` and
/// `purge_ghosts` report. One-to-one across the shared variants; the store's
/// [`StoreWriteError::NotPublished`] carries no text, so this supplies the same
/// message the host used when its own rebake could not republish.
fn map_store_err(e: StoreWriteError) -> RelinkFailure {
    match e {
        StoreWriteError::UnknownGhost(uid) => RelinkFailure::UnknownGhost(uid),
        StoreWriteError::UnknownPath(path) => RelinkFailure::UnknownPath(path),
        StoreWriteError::UidInUse(path) => RelinkFailure::UidInUse(path),
        StoreWriteError::UnknownRoot(path) => RelinkFailure::UnknownRoot(path),
        StoreWriteError::NotSaved(err) => RelinkFailure::NotSaved(err),
        StoreWriteError::NotPublished => {
            RelinkFailure::NotPublished("the library could not be republished".to_string())
        }
    }
}

/// Whether `path` lies inside `root`, compared on the same normalized key the
/// catalog bakes a locator by (forward slashes, case-insensitive), so a Windows
/// file dialog's back-slashed, differently-cased path still matches the walked
/// root. A relink only re-points a ghost at a file the same source already owns.
fn path_is_under(path: &Path, root: &Path) -> bool {
    fn norm(p: &Path) -> String {
        let mut s = p.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        while s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
        s
    }
    let (root, path) = (norm(root), norm(path));
    path == root || path.starts_with(&format!("{root}/"))
}

/// Remote sources added so far: each authenticated server alongside its
/// last-fetched per-root index blobs (see [`Inner::remotes`]).
type RemoteSources = Vec<(Arc<RemoteServer>, Vec<IndexBlob>)>;

/// Debounce window for the live filesystem watcher: filesystem events for one
/// logical change (an editor's write-rename, an album copy's many files) are
/// coalesced into a single rescan this long after the last event in the burst.
/// Long enough to collapse a burst, short enough to feel live.
const WATCH_DEBOUNCE: Duration = Duration::from_millis(600);

/// A watcher event path that can't change the library, editor temp / partial-
/// download files and OS metadata sidecars. When a whole debounced batch is noise,
/// the watcher skips the rescan. Deliberately CONSERVATIVE: only confirmed junk is
/// noise, so a real change (including a cover-art image) is never skipped.
fn is_noise(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let n = name.to_ascii_lowercase();
        // OS metadata sidecars and AppleDouble (`._foo`) resource forks.
        if matches!(n.as_str(), ".ds_store" | "thumbs.db" | "desktop.ini") || n.starts_with("._") {
            return true;
        }
    }
    // Temp / partial-download / editor-swap / lock extensions.
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some(
            "tmp"
                | "temp"
                | "part"
                | "partial"
                | "crdownload"
                | "download"
                | "swp"
                | "swx"
                | "swo"
                | "bak"
                | "lock"
        )
    )
}

/// Whether `path` is inside `root` (or is `root`), compared on component boundaries
/// (so `…/rock` never matches `…/rockabilly`) and case-insensitively on Windows
/// (whose filesystem is), so an event path's casing can't hide a real match.
fn path_under(path: &Path, root: &Path) -> bool {
    let mut rc = root.components();
    let mut pc = path.components();
    loop {
        match rc.next() {
            None => return true, // every component of `root` matched → `path` is within it
            Some(r) => match pc.next() {
                None => return false, // `path` is shorter than `root`
                Some(p) => {
                    let same = if cfg!(windows) {
                        p.as_os_str().eq_ignore_ascii_case(r.as_os_str())
                    } else {
                        p == r
                    };
                    if !same {
                        return false;
                    }
                }
            },
        }
    }
}

/// Where [`PlayerHandle::add_remote_source`]'s [`DownloadCache`] keeps
/// downloaded remote track originals: a dedicated subdirectory of the OS
/// cache dir (falling back to the system temp dir if that's unavailable,
/// headless CI, an exotic platform `dirs` doesn't recognize), so it survives
/// across launches but is understood by the OS as reclaimable, unlike the
/// config dir the app's settings live in.
fn remote_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("soul-audio-player")
        .join("remote-cache")
}

/// Seconds since the Unix epoch, for timestamping a [`RemoteHealth`] probe
/// (see [`PlayerHandle::refresh_remote_health`]). Falls back to 0 on a clock
/// set before the epoch rather than panicking, a timestamp this method
/// produces is only ever used for display/ordering, never safety-critical.
fn now_unix() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The configured roots that contain at least one of `paths`, the set a watcher
/// burst actually touched, so only these need re-reading (the rest are reused). An
/// empty result means no root was affected.
fn affected_roots(paths: &[PathBuf], roots: &[PathBuf]) -> std::collections::HashSet<PathBuf> {
    let mut set = std::collections::HashSet::new();
    for p in paths {
        for r in roots {
            if path_under(p, r) {
                set.insert(r.clone());
            }
        }
    }
    set
}

/// A hint distilled from ONE debounced watcher burst (see [`distill_burst`]), used
/// only to scope and calm the reconciling rescan, NEVER to mutate the library
/// itself (decision D6). The rescan's identity reconciliation stays the single
/// source of truth: a hint never writes the move journal nor re-keys user data on
/// its own. It only (a) widens the rescan scope across roots (both ends of a rename
/// are folded into the burst's changed paths), (b) lets a rename-only burst the
/// rescan then matched fully (no ghost) suppress its move/missing notice, and (c)
/// carries the paired `(old, new)` candidates the rescan may use when it agrees.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
struct RenameHint {
    /// The `(old, new)` path pairs the debouncer stitched within this burst
    /// (Windows `RENAMED_OLD/NEW_NAME`, Linux inotify cookies, macOS file-id). Both
    /// ends also appear in the burst's changed paths, so a cross-root rename scopes
    /// both roots. Pre-selected cross-root re-key candidates for the rescan; the
    /// rescan applies a re-key only when its own identity match agrees.
    pairs: Vec<(PathBuf, PathBuf)>,
    /// Whether every substantive (non-noise) event in the burst was a paired
    /// rename: no creates, removes, or content edits. A rename-only burst the
    /// rescan then matches fully is a non-event for the user, so its move/missing
    /// notice is suppressed. A burst with no rename pair is never rename-only.
    rename_only: bool,
}

/// Distill one debounced watcher burst into (the non-noise paths that changed, a
/// [`RenameHint`]). A paired rename (`Modify(Name(Both))` carrying `[from, to]`)
/// contributes BOTH ends to the changed set, so a cross-root rename scopes both
/// roots, plus one `(from, to)` pair to the hint. The burst is `rename_only` when
/// it carried at least one such pair and every other non-noise event was one too.
/// [`is_noise`] paths are dropped from the changed set (they can't change the
/// library) but a noise-only event never, on its own, makes a burst not
/// rename-only.
fn distill_burst(events: &[DebouncedEvent]) -> (Vec<PathBuf>, RenameHint) {
    let mut changed: Vec<PathBuf> = Vec::new();
    let mut pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut saw_rename = false;
    let mut only_renames = true;
    for ev in events {
        let paired_rename = matches!(
            ev.kind,
            EventKind::Modify(ModifyKind::Name(RenameMode::Both))
        ) && ev.paths.len() == 2;
        if paired_rename {
            saw_rename = true;
            let (from, to) = (ev.paths[0].clone(), ev.paths[1].clone());
            if !is_noise(&from) {
                changed.push(from.clone());
            }
            if !is_noise(&to) {
                changed.push(to.clone());
            }
            pairs.push((from, to));
        } else {
            for p in &ev.paths {
                if is_noise(p) {
                    continue; // noise alone never disqualifies a rename-only burst
                }
                only_renames = false; // a create / remove / edit is not a rename
                changed.push(p.clone());
            }
        }
    }
    (
        changed,
        RenameHint {
            pairs,
            rename_only: saw_rename && only_renames,
        },
    )
}

/// What kind of source a [`SourceStatus`] describes, a local folder root, or
/// a remote `soul-audio-server` identified by its base URL. Lets a UI head render
/// the two kinds distinctly (a Local/Remote badge) without inferring it from
/// `path` (a remote's `path` is a synthetic stand-in, not a real filesystem
/// location, see [`SourceStatus::path`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceKind {
    /// A watched local folder, by its root path.
    Local {
        /// The configured root path.
        path: PathBuf,
    },
    /// A remote `soul-audio-server`, by its base URL (no trailing slash).
    Remote {
        /// The server's base URL, as given to
        /// [`PlayerHandle::add_remote_source_with_tokens`].
        url: String,
    },
}

/// Point-in-time health of a remote source, as last measured by
/// [`remote::probe_health`] (via [`PlayerHandle::refresh_remote_health`]).
/// Never an error value, an unreachable server is `online: false` with the
/// rest `None`, not a missing [`RemoteHealth`], so a UI can always render
/// *something* (an offline row) rather than a gap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteHealth {
    /// Whether the most recent `/v0/ping` succeeded.
    pub online: bool,
    /// Round-trip latency of that ping, in milliseconds, `None` when
    /// offline (there is nothing to time).
    pub latency_ms: Option<u64>,
    /// The server's own crate version, as echoed by `/v0/ping`, `None`
    /// when offline.
    pub server_version: Option<String>,
    /// The server's current catalog index version, as echoed by
    /// `/v0/ping`, `None` when offline. A change since the last sync is a
    /// cheap signal that a re-sync would pick up fresh tracks.
    pub index_version: Option<u64>,
    /// Unix timestamp of this probe, whether it succeeded or not, `None`
    /// only for a remote that has never been probed.
    pub last_checked_unix: Option<u64>,
}

/// A remote server whose `.soulidx` library index is not the format this build
/// reads: its tracks are missing (read as empty) until the two agree. Says
/// which side needs updating when the server's version is readable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexSkew {
    /// The server's index is an older format: update the server.
    ServerOlder {
        /// The server index's `.soulidx` format version.
        server: u16,
        /// The format version this build reads.
        ours: u16,
    },
    /// The server's index is a newer format: update this app.
    ServerNewer {
        /// The server index's `.soulidx` format version.
        server: u16,
        /// The format version this build reads.
        ours: u16,
    },
    /// The server's index has no readable header.
    Unreadable,
}

impl IndexSkew {
    /// The skew for a server index of `server` format version (`None`: no
    /// readable header); `None` when it is the version this build reads.
    #[must_use]
    pub fn of(server: Option<u16>) -> Option<Self> {
        let ours = soul_player_backend::library::INDEX_FORMAT_VERSION;
        match server {
            Some(v) if v == ours => None,
            Some(v) if v < ours => Some(Self::ServerOlder { server: v, ours }),
            Some(v) => Some(Self::ServerNewer { server: v, ours }),
            None => Some(Self::Unreadable),
        }
    }
}

/// The per-source status of one configured folder or remote server, as of
/// the last scan / health probe.
///
/// A source is kept in the configured set regardless of its state, disabling it
/// or losing its root to a transient outage never drops it (the "don't wipe the
/// library when a drive is unplugged" rule that every mature player follows). The
/// flags describe what that source contributed on the most recent aggregation:
/// a disabled or [`unavailable`](Self::available) source lists with a
/// [`track_count`](Self::track_count) of 0, and re-contributes automatically once
/// it is re-enabled or its root returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceStatus {
    /// The configured root path, for a local source (as given by the
    /// caller, deduped in order). For a remote source this is a synthetic
    /// stand-in (the server's URL) kept only for callers that haven't moved
    /// to matching on [`kind`](Self::kind) yet, never a real filesystem
    /// path to read.
    pub path: PathBuf,
    /// Whether the user has this source enabled (disabled sources are skipped
    /// in the aggregate, their tracks leave `views()`, but kept listed
    /// here). A local root toggles via
    /// [`set_folder_enabled`](PlayerHandle::set_folder_enabled); a remote via
    /// [`set_remote_enabled`](PlayerHandle::set_remote_enabled).
    pub enabled: bool,
    /// Whether the root was a readable directory on the last scan (missing /
    /// unmounted / unreadable roots are `false`, but stay in the set). For a
    /// remote source this mirrors [`RemoteHealth::online`].
    pub available: bool,
    /// Tracks this source contributed to the aggregated library, 0 when the
    /// source is disabled or unavailable.
    pub track_count: usize,
    /// Whether this is a local folder or a remote server, and its identity.
    pub kind: SourceKind,
    /// The remote's last-probed health, `Some` for every [`SourceKind::Remote`]
    /// (never probed yet is still `Some`, with every field but the timestamp
    /// `None`), always `None` for a [`SourceKind::Local`].
    pub remote: Option<RemoteHealth>,
    /// For a remote whose index is another `.soulidx` format version, which side
    /// needs updating ([`IndexSkew`]); `None` for a current remote and for every
    /// local source.
    pub index_skew: Option<IndexSkew>,
}

/// The result of changing the configured-source set: the aggregated track views
/// across every *enabled and reachable* source, plus a [`SourceStatus`] for every
/// configured source (including disabled or currently-unavailable ones, which
/// list with 0 tracks and re-aggregate once re-enabled or back online).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WatchUpdate {
    /// Aggregated views across the enabled, reachable sources, in library order.
    pub views: Vec<TrackView>,
    /// Per-source status for the full configured set, in configured order.
    pub sources: Vec<SourceStatus>,
    /// The [`IdRemap`] for this swap (old generation → new), `Some` when a rescan
    /// renumbered ids. A UI folds it into any `TrackId`s it still holds (now-playing,
    /// selection, routes) so they keep pointing at the same songs after the swap;
    /// `None` for the first scan or when nothing was renumbered.
    pub remap: Option<IdRemap>,
}

/// The state behind an active [`hold_rescans`](PlayerHandle::hold_rescans): the
/// roots the operation touches and the set the live watcher reported as changed
/// while the hold was up (deferred instead of rescanned).
#[derive(Default)]
struct RescanHoldState {
    /// The roots the held operation declared it will touch (the suppression scope,
    /// kept for diagnostics / a future scoped drop).
    roots: Vec<PathBuf>,
    /// Roots the watcher saw change while held and could not rescan; the guard's
    /// drop reconciles them in one scoped rescan. Cleared by any committed rescan
    /// that already covered them (so a direct rescan the operation runs itself is
    /// not duplicated on drop).
    dirty: std::collections::HashSet<PathBuf>,
}

/// An RAII guard from [`hold_rescans`](PlayerHandle::hold_rescans): while it is
/// alive, watcher-triggered library rescans are **deferred** (their changed roots
/// are collected, not scanned), so no scan ever observes a half-applied move the
/// organizer is in the middle of. On drop it runs **one** scoped rescan over any
/// roots the watcher reported meanwhile, unless a committed rescan already covered
/// them (the common case: the organizer runs its own `add_folder` reconcile before
/// the guard drops). Dropping it also lets the watcher resume.
#[must_use = "dropping the guard immediately resumes rescans; bind it for the operation's duration"]
pub struct RescanHold {
    handle: PlayerHandle,
}

impl Drop for RescanHold {
    fn drop(&mut self) {
        // Take the hold out so the watcher resumes, and recover the roots it saw
        // change while we held it. Nothing collected -> nothing to reconcile.
        let dirty = {
            let mut guard = self
                .handle
                .inner
                .rescan_hold
                .lock()
                .expect("rescan_hold mutex");
            guard.take().map(|s| s.dirty).unwrap_or_default()
        };
        if dirty.is_empty() {
            return;
        }
        // One scoped rescan reconciles everything the watcher saw while suppressed,
        // then fan it out exactly as the live watcher would (library refresh first,
        // then the reconciliation notices).
        if let Ok(report) = self.handle.rescan_scoped(&dirty) {
            self.handle.broadcast_watch(report.update);
            self.handle.emit_scan_events(report.scan_events);
            self.handle.emit_skips(report.skipped);
        }
    }
}

/// How hard the library scanner may work, the user-facing "indexing speed"
/// knob. Resolves to an extraction thread count ([`resolve_threads`](IndexingMode::resolve_threads))
/// each scan, so [`Automatic`](IndexingMode::Automatic) can follow the machine's
/// live CPU load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IndexingMode {
    /// Follow the machine: scan fast when the CPU is idle, ease off when it's busy.
    /// Reads current CPU load (a brief sample) and scales parallelism to the idle
    /// headroom, the recommended default a UI should offer.
    #[default]
    Automatic,
    /// Always oversubscribe for the quickest scan (best for a big first import);
    /// may briefly load the machine.
    Maximum,
    /// Bounded, low parallelism: gentle on an older machine or a network share
    /// (a NAS), where firing many concurrent reads is counter-productive.
    Gentle,
}

impl IndexingMode {
    /// The config token persisted for this mode (stable across releases).
    #[must_use]
    pub fn as_config(self) -> &'static str {
        match self {
            IndexingMode::Automatic => "auto",
            IndexingMode::Maximum => "max",
            IndexingMode::Gentle => "gentle",
        }
    }

    /// Parse a persisted token back to a mode, defaulting to
    /// [`Automatic`](IndexingMode::Automatic) for anything unknown/missing.
    #[must_use]
    pub fn from_config(s: &str) -> Self {
        match s {
            "max" => IndexingMode::Maximum,
            "gentle" => IndexingMode::Gentle,
            _ => IndexingMode::Automatic,
        }
    }

    /// The extraction thread count to **start** a scan with for this mode *right
    /// now*. `Maximum` oversubscribes the cores (hiding I/O latency); `Gentle` stays
    /// low; `Automatic` samples the current CPU load and scales between the two. For
    /// `Automatic` this is only the *initial* `target`, a [`LoadSampler`] then keeps
    /// it tracking load for the rest of the scan (see [`ceiling`](Self::ceiling)).
    #[must_use]
    pub fn resolve_threads(self) -> usize {
        match self {
            IndexingMode::Maximum => self.ceiling(),
            IndexingMode::Gentle => 2,
            // Idle machine → up to 4× cores; busy → ~0.25× cores. "Mostly idle"
            // fallback if the load can't be read.
            IndexingMode::Automatic => {
                threads_for_idle(cores(), cpu_idle_fraction().unwrap_or(0.75))
            }
        }
    }

    /// The worker **ceiling** for this mode, how many extraction threads the pool
    /// may spawn. `Automatic` shares `Maximum`'s ceiling; its live `target` varies
    /// underneath (down to 2 on a busy machine, up to here when idle).
    #[must_use]
    pub fn ceiling(self) -> usize {
        match self {
            IndexingMode::Gentle => 2,
            IndexingMode::Maximum | IndexingMode::Automatic => {
                (cores() * 4).clamp(4, MAX_SCAN_THREADS)
            }
        }
    }
}

/// Oversubscription cap for extraction parallelism: the I/O-bound small reads scale
/// with concurrency, but a huge core count shouldn't spawn an unreasonable pool.
const MAX_SCAN_THREADS: usize = 32;

/// Logical CPU count (≥1), defaulting to 4 if the platform won't say.
fn cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}

/// Extraction threads for a given CPU idle `fraction` (0.0 = pegged, 1.0 = idle):
/// scales `0.25×…4×` cores, clamped to `[2, MAX_SCAN_THREADS]`. Pure: both the
/// initial [`resolve_threads`](IndexingMode::resolve_threads) and the mid-scan
/// [`LoadSampler`] go through this, so they stay consistent.
fn threads_for_idle(cores: usize, fraction: f32) -> usize {
    let factor = 0.25 + 3.75 * fraction.clamp(0.0, 1.0);
    ((cores.max(1) as f32 * factor).round() as usize).clamp(2, MAX_SCAN_THREADS)
}

/// A background thread that re-samples CPU load (~every [`MINIMUM_CPU_UPDATE_INTERVAL`])
/// and writes an updated extraction `target`, so an `Automatic` scan adapts **while
/// it runs**. Dropping it stops and joins the thread.
struct LoadSampler {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LoadSampler {
    /// Spawn a sampler that keeps `target` tracking the idle headroom, never above
    /// `ceiling`. Runs until dropped (which stops + joins it, within one sample).
    fn spawn(target: Arc<AtomicUsize>, ceiling: usize) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let cores = cores();
        let handle = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                // ~200 ms per sample; loop to keep tracking the live load.
                if let Some(idle) = cpu_idle_fraction() {
                    target.store(
                        threads_for_idle(cores, idle).min(ceiling),
                        Ordering::Relaxed,
                    );
                }
            }
        });
        LoadSampler {
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for LoadSampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// The fraction of CPU that is idle right now (0.0 = pegged, 1.0 = idle), or
/// `None` if it can't be sampled. Takes two CPU readings a short interval apart
/// (sysinfo needs the gap to compute a percentage), so it costs ~one
/// [`MINIMUM_CPU_UPDATE_INTERVAL`] (~200 ms), only paid in `Automatic` mode.
fn cpu_idle_fraction() -> Option<f32> {
    let mut sys = System::new();
    sys.refresh_cpu_usage();
    std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL);
    sys.refresh_cpu_usage();
    let usage = sys.global_cpu_usage();
    usage
        .is_finite()
        .then(|| (1.0 - usage / 100.0).clamp(0.0, 1.0))
}

/// Physical RAM the OS reports as available for new allocations right now, in bytes,
/// or `None` if it can't be read. One cheap `refresh_memory` (no sampling interval,
/// unlike [`cpu_idle_fraction`]); the app reads it to size its image caches to the host.
#[must_use]
pub fn available_memory_bytes() -> Option<u64> {
    let mut sys = System::new();
    sys.refresh_memory();
    let avail = sys.available_memory();
    (avail > 0).then_some(avail)
}

struct Inner {
    mode: SinkMode,
    player: Mutex<Option<AudioPlayer>>,
    library: Mutex<Option<Arc<Library>>>,
    /// A transient PREVIEW library published during a streaming scan (each folder preview),
    /// checked FIRST by id-resolving reads like [`art`](PlayerHandle::art) so a preview
    /// album's cover resolves against the same library its views came from, not the stale
    /// published one. The published `library` above is left untouched (so the commit's
    /// remap stays correct); this is set per preview and cleared when the final library is
    /// published. `None` outside a streaming scan.
    preview_library: Mutex<Option<Arc<Library>>>,
    /// The [`IdRemap`] from the most recent library swap (old generation -> new),
    /// or `None` when no swap has renumbered ids yet. Built in
    /// [`set_library`](PlayerHandle::set_library) and read by
    /// [`remap_ids`](PlayerHandle::remap_ids) so a UI can translate the ids it holds
    /// across the swap; also carried on the swap's [`WatchUpdate`]. Holds ONLY the
    /// newest generation's remap (a later swap overwrites it), so `remap_ids` relies
    /// on the UI applying each `WatchUpdate` in order before the next swap lands; a
    /// consumer that must survive coalescing uses the remap carried on its own
    /// `WatchUpdate` instead.
    last_remap: Mutex<Option<IdRemap>>,
    subscribers: Mutex<Vec<Subscriber>>,
    /// The configured sources (deduped, in order) with their enabled flags,
    /// including any that are currently disabled or unavailable, so a source is
    /// never lost to a transient outage or a toggle.
    folders: Mutex<Vec<FolderConfig>>,
    /// The platform port that turns a handle source into a local root (desktop: paths only).
    resolver: Mutex<Arc<dyn SourceResolver>>,
    /// The roots handle sources resolved to, refreshed at the start of every scan.
    handle_roots: Mutex<HandleRoots>,
    /// The cancel flag of the scan currently running (or last run). A new rescan installs a
    /// fresh flag and sets the old one, so an in-flight scan aborts and releases the store
    /// lock promptly instead of blocking the config change that superseded it; an explicit
    /// [`cancel_scan`](PlayerHandle::cancel_scan) sets it too. `None` before the first scan.
    scan_cancel: Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>,
    /// The most recent [`SourceStatus`] set (with real per-source track counts)
    /// produced by [`rescan`](PlayerHandle::rescan). Cached so
    /// [`sources`](PlayerHandle::sources), which seeds UI state at startup,
    /// reports the true counts from the last aggregation instead of a 0
    /// placeholder, keeping the Sources list in step with the loaded library.
    last_sources: Mutex<Vec<SourceStatus>>,
    /// The sanctioned catalog-write owner ([`soul_audio_library::LibraryStore`]): the
    /// host delegates its whole write lifecycle to it (rescan, purge, relink). The
    /// store owns each configured source's incremental [`ScanCache`] (identity +
    /// metadata, carried across rescans) and the last `.soulidx` bytes baked for it,
    /// and rebuilds the published snapshot from whichever sources are currently
    /// published. Seeded at startup ([`seed_caches`](PlayerHandle::seed_caches)) so a
    /// launch is a warm diff, not a cold full read; a configured-but-unscanned root
    /// (disabled / offline) keeps its cache for when it returns, a de-configured
    /// root's is pruned. Held behind a `Mutex` so a scan and a relink never race.
    store: Mutex<LibraryStore>,
    /// Remote sources added via [`add_remote_source`](PlayerHandle::add_remote_source),
    /// each authenticated server alongside its last-fetched per-root index
    /// blobs, the v0 remote state: not threaded through `folders` /
    /// `caches` / `source_bytes` (a plain rescan never touches it), just
    /// replayed in order into a fresh [`RemoteLibrary`] on every add.
    remotes: Mutex<RemoteSources>,
    /// Per-remote enabled flag, keyed by server base URL (trailing slash
    /// trimmed, matching `remotes`' own key). Absent ⇒ enabled: a remote
    /// added before this flag existed, or never explicitly toggled,
    /// defaults to on (the same "absent from the disabled set ⇒ enabled"
    /// convention `app`'s `sources_disabled` config uses). A disabled
    /// remote stays in `remotes` (and keeps listing in
    /// [`sources`](PlayerHandle::sources)), only its blobs are excluded
    /// from the aggregate [`rebuild_remote_library`](PlayerHandle::rebuild_remote_library)
    /// builds, so its tracks leave [`views`](PlayerHandle::views) without
    /// disconnecting it. Cleared on [`remove_remote_source`](PlayerHandle::remove_remote_source)
    /// so a later re-add doesn't inherit a stale flag for that url.
    remote_enabled: Mutex<HashMap<String, bool>>,
    /// The remote-aware aggregate built from `remotes` plus the local
    /// `source_bytes` snapshot at the time of the last
    /// [`add_remote_source`](PlayerHandle::add_remote_source) call, or `None`
    /// when no remote has ever been added. When `Some`, this, not the plain
    /// `library` above, is what the actor resolves ids against; `library`
    /// still holds `remote_library`'s own aggregate `Library` so
    /// [`views`](PlayerHandle::views)/[`art`](PlayerHandle::art)/etc. see the
    /// union unchanged. Cleared by a plain [`set_library`](Self::set_library)
    /// (e.g. a subsequent local rescan), whose fresh `Library` has a source
    /// layout this aggregate's compound ids no longer match, see
    /// `set_library`.
    remote_library: Mutex<Option<Arc<RemoteLibrary>>>,
    /// The last [`RemoteHealth`] probed for each retained remote, keyed by
    /// server base URL. Written only by
    /// [`refresh_remote_health`](PlayerHandle::refresh_remote_health) (the
    /// one place that does the blocking network probe); read by
    /// [`sources`](PlayerHandle::sources), which must stay non-blocking, a
    /// remote with no entry yet (never probed) reports as offline/unknown
    /// rather than panicking or blocking.
    remote_health: Mutex<HashMap<String, RemoteHealth>>,
    /// Subscribers for a background (watcher-triggered) rescan's [`WatchUpdate`], so
    /// the UI refreshes its library/sources when files change on disk while the app
    /// is open. Registered via [`on_watch_update`](PlayerHandle::on_watch_update);
    /// distinct from `subscribers` (backend playback events) because a `WatchUpdate`
    /// carries the host's own [`SourceStatus`], not a backend [`Event`].
    watch_subscribers: Mutex<Vec<WatchSubscriber>>,
    /// Subscribers for live scan progress, notified on every [`ScanProgress`] tick
    /// *during* a rescan (registered via [`on_scan_progress`](PlayerHandle::on_scan_progress)).
    /// The UI drives a progress indicator from these; they fire on the scanning
    /// thread, so only an off-UI-thread rescan (the watcher, a threaded add) shows
    /// live motion, a rescan that blocks the UI thread repaints only when it ends.
    scan_progress_subscribers: Mutex<Vec<ScanProgressSubscriber>>,
    /// The live filesystem watcher ([`start_watching`](PlayerHandle::start_watching)),
    /// kept alive here so its debounce thread runs; `None` until started. Replaced
    /// (re-armed over the new root set) whenever the configured sources change.
    watcher: Mutex<Option<Debouncer<RecommendedWatcher, RecommendedCache>>>,
    /// An active [`hold_rescans`](PlayerHandle::hold_rescans) guard, if any. While
    /// `Some`, a watcher-triggered rescan is deferred (its affected roots recorded
    /// in [`RescanHoldState::dirty`]) instead of running mid-operation, so no scan
    /// ever sees a half-applied organizer move; the guard's drop reconciles them in
    /// one scoped rescan. A committed [`rescan_build`](PlayerHandle::rescan_build)
    /// clears `dirty` (it already covered those roots), so a direct rescan the
    /// held operation runs itself (e.g. the organizer's `add_folder`) makes the
    /// drop a no-op rather than a redundant second scan.
    rescan_hold: Mutex<Option<RescanHoldState>>,
    /// The library-scan "indexing speed" mode, resolved to a thread count each scan
    /// (so [`IndexingMode::Automatic`] follows live CPU load). Defaults to
    /// [`Maximum`](IndexingMode::Maximum) here, no CPU sampling until the app sets
    /// the user's persisted choice ([`set_indexing_mode`](PlayerHandle::set_indexing_mode),
    /// whose own default is `Automatic`), which also keeps the test suite fast.
    indexing_mode: Mutex<IndexingMode>,
    /// The desired output config, device (one of
    /// [`output_devices`](PlayerHandle::output_devices)), exclusive mode, and strict,
    /// shared with the running pump so a change made while playing applies to the
    /// CURRENT track (live), not just the next session. Written by
    /// [`set_output_device`](PlayerHandle::set_output_device),
    /// [`set_exclusive`](PlayerHandle::set_exclusive),
    /// [`set_exclusive_strict`](PlayerHandle::set_exclusive_strict), and
    /// [`set_follow_default`](PlayerHandle::set_follow_default) (also written by the
    /// background follow-default watcher, `spawn_follow_default_watcher`, when that
    /// toggle is on); the pump reads it each block and rebuilds the sink in place
    /// when the device or exclusive mode differs. Persists across respawns (it
    /// lives here, not in the actor).
    output_config: Arc<Mutex<OutputConfig>>,
    /// What the last exclusive-output request resolved to (active / fell back to
    /// shared with a reason / unavailable under strict / shared by choice). Written by
    /// the sink factory on the pump thread at spawn, read by the UI to show the truth
    /// hence an `Arc` shared with the factory.
    exclusive_status: Arc<Mutex<ExclusiveStatus>>,
    /// The ReplayGain normalization choice `(mode, preamp_db)`. Remembered so a
    /// freshly-spawned actor is told the current setting (via a `SetReplayGain`
    /// command) the moment it starts, and, unlike the output device, a change
    /// also applies to the LIVE actor immediately (see
    /// [`set_replay_gain`](PlayerHandle::set_replay_gain)).
    replay_gain: Mutex<(ReplayGainMode, f32)>,
    /// How the background loudness sweep runs (Off / Throttled / Full). Remembered so a
    /// freshly-spawned actor is told the current mode (via `SetLoudnessAnalysisMode`) the
    /// moment it starts, and a change applies to the live actor immediately. See
    /// [`set_loudness_analysis_mode`](PlayerHandle::set_loudness_analysis_mode).
    loudness_mode: Mutex<LoudnessAnalysisMode>,
    /// The app's persisted loudness cache (`path -> metrics`), supplied by
    /// [`seed_loudness`](PlayerHandle::seed_loudness) at startup and refreshed by the
    /// app's after-scan reconcile. Banked so a lazily- (or re-) spawned actor is
    /// re-seeded on spawn, the hybrid-ReplayGain cache for previously-untagged tracks
    /// survives the actor's lazy start just like the ReplayGain choice does. Keyed by
    /// path (a `HashMap`) so a reconcile MERGES (upserts) into it rather than replacing
    /// it, an entry for an offline / not-yet-scanned track is never dropped by a later
    /// reseed, so a mid-session respawn still re-seeds the whole known set.
    loudness_seed: Mutex<HashMap<PathBuf, TrackLoudness>>,
    /// The live per-track loudness map, keyed by the retag-stable AUDIO KEY
    /// (`Catalog::audio_key`): seeded at startup from `loudness.v2.tsv`
    /// ([`seed_loudness_v2`](PlayerHandle::seed_loudness_v2)) and accumulated from every
    /// `Event::TrackLoudnessAnalyzed` the actor emits (snooped in the event forwarder).
    /// Joined onto the `TrackView` list (`mark_loudness`) for the library loudness/DR
    /// column, and stamped into the baked `.soulidx` on a scan. Keying on the content
    /// key (not the path) means a measured loudness survives a file move/rename and a
    /// metadata-only retag.
    ///
    /// Held behind an `Arc` so a rescan can snapshot it for the bake with an O(1)
    /// refcount bump (`.lock().clone()`) instead of an O(n) deep copy of every entry on
    /// every rescan; inserts copy-on-write via `Arc::make_mut` (at most one real copy
    /// per snapshot generation).
    loudness_map: Mutex<Arc<HashMap<u64, TrackLoudness>>>,
    /// Test-support: when `Some`, [`send`](PlayerHandle::send) records commands
    /// here instead of driving the actor, so a head's command wiring can be
    /// asserted headlessly. `None` (the default) in every real handle.
    recorder: Mutex<Option<Vec<Command>>>,
    /// One-shot "the user actively chose the next thing to play" signal, set by
    /// [`send`](PlayerHandle::send) for a start-playback command and cleared by
    /// [`take_user_start`](PlayerHandle::take_user_start). A gapless auto-advance
    /// sends no command, so this stays false across it; the rune history recorder
    /// reads it on a track change to mark a play as user-chosen vs auto-advanced.
    user_start: std::sync::atomic::AtomicBool,
    /// The live DSP chain. Shared with the device sink's [`eq::DspSink`] (created
    /// per spawn) so a change applies to the LIVE stream at its next block, like
    /// ReplayGain, not the output device. Persists across actor respawns (device
    /// changes) because the same `Arc` is handed to each new sink.
    dsp: DspShared,
    /// The latest spectrum-analyzer snapshot, written by the sink (pump thread) and
    /// polled by the UI. The same `Arc` is handed to each new sink across respawns.
    spectrum: SpectrumShared,
    /// The latest live-loudness snapshot (momentary/short-term LUFS + peak), written by the
    /// sink's meter (pump thread) and polled by the UI. Same `Arc` across respawns.
    live_loudness: LiveLoudnessShared,
    /// Durable scan-state persistence (v9). A rescan writes each root's
    /// [`Identity`] through this seam **before** publishing its bake (persist
    /// before publish), so no uid is ever handed out without a durable record.
    /// The app injects a filesystem-backed `config::FileScanState`, the server its
    /// own, tests an in-memory or failing one; the default
    /// [`NoopPersister`] persists nothing (offline / headless), publishing bakes as
    /// before. Replaceable once, at construction, via
    /// [`with_persister`](PlayerHandle::with_persister).
    persister: Mutex<Arc<dyn ScanStatePersister>>,
    /// When the disposable metadata half was last flushed to the persister. The
    /// metadata persist after a publish is coalesced to at most once per
    /// [`METADATA_COALESCE`] while scans keep coming (a lost metadata write only
    /// costs a re-read); [`flush_scan_state`](PlayerHandle::flush_scan_state)
    /// forces a final write on exit.
    last_metadata_flush: Mutex<Option<std::time::Instant>>,
    /// The HOST-owned, durable, reversible metadata overlay: accepted user edits
    /// layered over the scanned catalog values, keyed by the retag-stable
    /// `audio_key`. Owned here (not inside the swappable `Library`) because the
    /// backend `Library` is cloned as an `Arc<dyn TrackSource>` into the playback
    /// actor and is not mutable in place; a host-owned store is reachable for
    /// writes ([`apply_metadata_edits`](PlayerHandle::apply_metadata_edits)) and
    /// merged at the projection in [`views`](PlayerHandle::views) /
    /// [`views_by`](PlayerHandle::views_by), the same host-owned-mutable-merged-
    /// at-projection pattern as [`loudness_map`](Inner::loudness_map). Reloaded
    /// from the published library's first-root `.soul/metadata/` on every
    /// [`set_library`](PlayerHandle::set_library) (an empty, dirless store when
    /// rootless), so its edits survive a library swap, they live on disk, and a
    /// write persists synchronously before it returns.
    metadata: Mutex<OverlayStore>,
}

/// How often the disposable metadata half is flushed to the persister while scans
/// keep coming (identity is always written synchronously before a publish; this
/// only throttles the re-extractable metadata).
const METADATA_COALESCE: std::time::Duration = std::time::Duration::from_secs(30);

/// Where a batch of metadata edits lands, the destination
/// [`apply_metadata_edits`](PlayerHandle::apply_metadata_edits) writes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaDest {
    /// The reversible, non-destructive host overlay: the edits layer over the
    /// scanned values (persisted to `.soul/metadata/overrides.toml`) and the next
    /// [`views_by`](PlayerHandle::views_by) reflects them with NO library rebuild.
    /// The audio files are never touched; a `None` field reverts to the scanned
    /// value. The safe default.
    Overlay,
    /// The destructive file-tag embed: the edits are stamped straight INTO the
    /// audio files (via the verified copy + atomic-rename [`EmbedWriter`]), then
    /// the affected source roots are rescanned so the fresh on-disk tags replace
    /// the stale projection. A `None` field REMOVES the embedded tag.
    Embed,
    /// Both, in order: apply the reversible overlay first, then embed into the
    /// files and rescan. The overlay keeps a reversible record while the files
    /// also carry the change.
    Both,
}

/// The one UI contract both heads bind to. Owns the backend actor (spawned lazily
/// on first playback), the current library, and an event fan-out.
///
/// `Clone` shares the same underlying player (it's an `Arc` handle), a UI head
/// holds several clones (one per subscriber / init closure) that all drive one
/// actor.
#[derive(Clone)]
pub struct PlayerHandle {
    inner: Arc<Inner>,
}

/// Raw side-file bytes for the scans gallery: the full-size image plus its mime and
/// the stamps a decode cache keys on. Produced by [`PlayerHandle::side_bytes`].
#[derive(Clone, Debug)]
pub struct SideBytes {
    /// The wire `Content-Type` (`image/jpeg`, `image/png`, …) of the side file.
    pub mime: String,
    /// The side file's full bytes.
    pub bytes: Vec<u8>,
    /// XXH3-64 of the bytes from the index, `0` when not computed.
    pub content_key: u64,
    /// Unused by design: always `0`. It was meant to stamp the server's index version
    /// for the remote 409 contract, but Task 7 landed an error-driven skew retry instead
    /// (the side/thumb fetchers carry no `X-Soul-Index-Version` header and nothing reads
    /// this field; the decode cache keys on `content_key`/size/mtime). Revisit together
    /// with [`with_index_skew_retry`](PlayerHandle::with_index_skew_retry) if a future
    /// server-rescan feature makes the index version meaningful.
    pub index_version: u64,
}

/// Full-size cap for a side file (booklet scans run larger than cover art's 40 MiB).
/// A side file whose index-recorded size exceeds this is rejected before any read, so a
/// hostile or corrupt index cannot make a head pull a huge file into memory.
pub const MAX_SIDE_BYTES: u64 = 64 * 1024 * 1024;

/// Best-effort image MIME from a buffer's magic bytes, covering the raster formats the
/// scans gallery decodes. The remote `/v0/side` endpoint hands back a side file's
/// original bytes without a usable `Content-Type` on this path, so the decode worker
/// sniffs the container here; `None` for anything unrecognized (the caller falls back to
/// `application/octet-stream`).
fn mime_from_bytes(bytes: &[u8]) -> Option<String> {
    let mime = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(b"BM") {
        "image/bmp"
    } else if bytes.starts_with(&[0x49, 0x49, 0x2A, 0x00])
        || bytes.starts_with(&[0x4D, 0x4D, 0x00, 0x2A])
    {
        "image/tiff"
    } else if bytes.starts_with(&[0xFF, 0x0A])
        || bytes.starts_with(&[0x00, 0x00, 0x00, 0x0C, 0x4A, 0x58, 0x4C, 0x20])
    {
        "image/jxl"
    } else {
        return None;
    };
    Some(mime.to_string())
}

/// How often [`run_follow_default_watcher`] polls `current_default` when no
/// [`DeviceEvent`](soul_audio_desktop::device_watch::DeviceEvent) arrives meanwhile.
/// Windows pushes a real `DefaultOutputChanged` event, but macOS and Linux do not
/// (see `soul_audio_desktop::device_watch`'s module docs), so this cross-platform
/// poll is their fallback, and doubles as Windows' belt-and-suspenders.
const FOLLOW_DEFAULT_POLL: Duration = Duration::from_secs(1);

/// Spawn the host's background "follow the default output device" watcher: owns a
/// real [`DeviceWatcher`](soul_audio_desktop::device_watch::DeviceWatcher) and runs
/// [`run_follow_default_watcher`] against the real
/// [`soul_audio_desktop::default_output_device_name`]. Detached (not joined); it
/// runs for the life of the process, same as the real device listener it owns.
/// Never spawned for [`SinkMode::Offline`](crate::SinkMode::Offline) (no real
/// device to follow, matching `sink::build_actor`'s own "never follow default"
/// headless branch).
fn spawn_follow_default_watcher(output_config: Arc<Mutex<OutputConfig>>) {
    let (watcher, events) = soul_audio_desktop::device_watch::DeviceWatcher::spawn();
    let build = std::thread::Builder::new()
        .name("soul-audio-player-follow-default".to_string())
        .spawn(move || {
            // Keep the real listener alive for as long as this thread polls its events;
            // it is never explicitly stopped, so this runs until the process exits.
            let _watcher = watcher;
            run_follow_default_watcher(
                &output_config,
                soul_audio_desktop::default_output_device_name,
                &events,
            );
        });
    if let Err(e) = build {
        tracing::warn!(error = %e, "failed to spawn the follow-default watcher thread");
    }
}

/// The "follow the default output device" loop body, generic over the default-name
/// source so a test can inject a fake in place of
/// [`soul_audio_desktop::default_output_device_name`] (device-free, no real
/// listener). Blocks on `events` for up to [`FOLLOW_DEFAULT_POLL`]; on a
/// `DeviceEvent::DefaultOutputChanged`, or simply the polled name differing from
/// the last one seen, re-points `output_config` via
/// [`apply_default_change`](soul_player_backend::apply_default_change) when the
/// result actually differs (so a disabled or exclusive config is never dirtied).
/// `DeviceEvent::CurrentDeviceInvalidated` is a debounced hint only, the deck
/// already self-heals a same-device loss
/// (`soul_audio_core::Deck::recover_output`), nothing to do here. Returns once
/// `events` disconnects (the owning `DeviceWatcher` dropped).
fn run_follow_default_watcher(
    output_config: &Arc<Mutex<OutputConfig>>,
    current_default: impl Fn() -> Option<String>,
    events: &std::sync::mpsc::Receiver<soul_audio_desktop::device_watch::DeviceEvent>,
) {
    use soul_audio_desktop::device_watch::DeviceEvent;
    use std::sync::mpsc::RecvTimeoutError;

    let mut last_seen = current_default();
    loop {
        match events.recv_timeout(FOLLOW_DEFAULT_POLL) {
            Ok(DeviceEvent::DefaultOutputChanged) => {
                last_seen = current_default();
                repoint_output_to_default(output_config, last_seen.as_deref());
            }
            // A debounced hint only: the deck already self-heals a same-device loss
            // (`Deck::recover_output`), so there is nothing for this watcher to do.
            Ok(DeviceEvent::CurrentDeviceInvalidated) => {}
            Err(RecvTimeoutError::Timeout) => {
                let now = current_default();
                if now != last_seen {
                    repoint_output_to_default(output_config, now.as_deref());
                    last_seen = now;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Re-point `output_config` to `new_default` via `apply_default_change`, writing
/// back only when the result actually differs (a no-op when `follow_default` is
/// off or the config is exclusive, and a no-op when the name is unknown).
fn repoint_output_to_default(output_config: &Arc<Mutex<OutputConfig>>, new_default: Option<&str>) {
    let Some(new_default) = new_default else {
        return;
    };
    let mut guard = output_config.lock().expect("output config mutex");
    let next = soul_player_backend::apply_default_change(&guard, new_default);
    if next != *guard {
        *guard = next;
    }
}

impl Default for PlayerHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayerHandle {
    /// Build with the sink `SinkMode::from_env()` picks (Device, or Offline when
    /// `SOUL_AUDIO_PLAYER_OFFLINE` is set).
    pub fn new() -> Self {
        Self::with_sink_mode(SinkMode::from_env())
    }

    /// Build forced to the headless `NullSink` (tests / device-free smoke) with
    /// no env mutation.
    pub fn offline() -> Self {
        Self::with_sink_mode(SinkMode::Offline)
    }

    /// Test-support: a handle that RECORDS sent commands instead of driving the
    /// actor (headless, no library, no audio). A head's command wiring (which
    /// `Command` a click/drag dispatches) can be asserted with
    /// [`recorded_commands`](PlayerHandle::recorded_commands).
    pub fn recording() -> Self {
        let h = Self::offline();
        *h.inner.recorder.lock().expect("recorder mutex") = Some(Vec::new());
        h
    }

    /// The commands sent to a [`recording`](PlayerHandle::recording) handle, in
    /// order (empty for a normal handle).
    pub fn recorded_commands(&self) -> Vec<Command> {
        self.inner
            .recorder
            .lock()
            .expect("recorder mutex")
            .clone()
            .unwrap_or_default()
    }

    /// Build with an explicit sink mode.
    pub fn with_sink_mode(mode: SinkMode) -> Self {
        let output_config = Arc::new(Mutex::new(OutputConfig::default()));
        // The follow-default watcher needs a real device to poll/listen on, so it
        // never runs headless (`SinkMode::Offline`), matching `sink::build_actor`'s
        // own "never follow default" headless branch.
        if matches!(mode, SinkMode::Device) {
            spawn_follow_default_watcher(Arc::clone(&output_config));
        }
        Self {
            inner: Arc::new(Inner {
                mode,
                player: Mutex::new(None),
                library: Mutex::new(None),
                preview_library: Mutex::new(None),
                last_remap: Mutex::new(None),
                subscribers: Mutex::new(Vec::new()),
                folders: Mutex::new(Vec::new()),
                resolver: Mutex::new(Arc::new(PathResolver)),
                handle_roots: Mutex::new(HandleRoots::default()),
                scan_cancel: Mutex::new(None),
                last_sources: Mutex::new(Vec::new()),
                store: Mutex::new(LibraryStore::new()),
                remotes: Mutex::new(Vec::new()),
                remote_enabled: Mutex::new(HashMap::new()),
                remote_library: Mutex::new(None),
                remote_health: Mutex::new(HashMap::new()),
                watch_subscribers: Mutex::new(Vec::new()),
                scan_progress_subscribers: Mutex::new(Vec::new()),
                watcher: Mutex::new(None),
                rescan_hold: Mutex::new(None),
                indexing_mode: Mutex::new(IndexingMode::Maximum),
                output_config,
                exclusive_status: Arc::new(Mutex::new(ExclusiveStatus::Shared)),
                replay_gain: Mutex::new((ReplayGainMode::Off, 0.0)),
                loudness_mode: Mutex::new(LoudnessAnalysisMode::default()),
                loudness_seed: Mutex::new(HashMap::new()),
                loudness_map: Mutex::new(Arc::new(HashMap::new())),
                recorder: Mutex::new(None),
                user_start: std::sync::atomic::AtomicBool::new(false),
                dsp: Arc::new(Mutex::new(DspChain::default())),
                spectrum: Arc::new(Mutex::new(SpectrumFrame::default())),
                live_loudness: Arc::new(Mutex::new(LiveLoudnessFrame::default())),
                persister: Mutex::new(Arc::new(NoopPersister)),
                last_metadata_flush: Mutex::new(None),
                // Empty + dirless until the first library is published; the first
                // `set_library` points it at that library's `.soul/metadata/`.
                metadata: Mutex::new(OverlayStore::default()),
            }),
        }
    }

    /// Inject the durable scan-state [`persister`](Inner::persister) (the app's
    /// `config::FileScanState`, the server's own, or a test double) in place of the
    /// default no-op. Set it once, at startup, before the first scan, so every
    /// rescan persists identity before publishing its bake.
    #[must_use]
    pub fn with_persister(self, persister: Arc<dyn ScanStatePersister>) -> Self {
        *self.inner.persister.lock().expect("persister mutex") = persister;
        self
    }

    /// Inject the platform [`SourceResolver`] for handle sources (default
    /// [`PathResolver`]: plain paths only). Set it once, at startup.
    #[must_use]
    pub fn with_resolver(self, resolver: Arc<dyn SourceResolver>) -> Self {
        *self.inner.resolver.lock().expect("resolver mutex") = resolver;
        self
    }

    /// The scan-state persister, writing each handle root's state under the
    /// handle's key ([`SourceRef::key`]); folder roots pass through unchanged.
    fn persister(&self) -> Arc<dyn ScanStatePersister> {
        let raw = Arc::clone(&self.inner.persister.lock().expect("persister mutex"));
        let cfg = self.inner.folders.lock().expect("folders mutex").clone();
        let roots = self.inner.handle_roots.lock().expect("handle_roots mutex");
        roots.keyed(raw, &cfg)
    }

    /// Resolve every handle source (on the scan thread), recording its root, and
    /// write any refreshed token back to the configured set.
    fn resolve_sources(&self, cfg: Vec<FolderConfig>) -> Vec<FolderConfig> {
        let resolver = Arc::clone(&self.inner.resolver.lock().expect("resolver mutex"));
        let mut roots = self.inner.handle_roots.lock().expect("handle_roots mutex");
        let (cfg, refreshed) = roots.resolve(&*resolver, cfg);
        if refreshed {
            apply_refreshed(&mut self.inner.folders.lock().expect("folders mutex"), &cfg);
        }
        cfg
    }

    /// Scan `dir` into a `Library`, swap it in, and start playing from track 0.
    /// Returns the track views. Errors on scan failure or an empty folder.
    pub fn open_folder(&self, dir: &Path) -> anyhow::Result<Vec<TrackView>> {
        let lib = Arc::new(Library::scan(dir)?);
        let views = lib.views();
        if views.is_empty() {
            anyhow::bail!("no supported audio files in {}", dir.display());
        }
        self.set_library(Arc::clone(&lib));
        let ids: Vec<u32> = views.iter().map(|v| v.id).collect();
        self.send(Command::PlayContext { ids, start: 0 });
        Ok(views)
    }

    /// Re-scan every **enabled and reachable** source, aggregate them into one
    /// library (compound `(source, local)` ids), swap it in so
    /// [`views`](Self::views) / [`art`](Self::art) reflect the union, and build a
    /// [`WatchUpdate`] whose [`sources`](WatchUpdate::sources) carries a
    /// [`SourceStatus`] for the *full* configured set, the single source of truth
    /// every public mutator funnels through.
    ///
    /// Robustness follows what mature players do with an offline location
    /// (foobar2000 "Error!", MusicBee ignore-removable, Roon "storage offline",
    /// Navidrome keep-missing): a root that is not a readable directory is
    /// **skipped** (checked at the ROOT, never by purging individual files), kept
    /// in the set so it re-aggregates when it returns, and flagged
    /// [`available == false`](SourceStatus::available). A disabled source is
    /// skipped the same way but flagged [`enabled == false`](SourceStatus::enabled).
    /// Either way it lists with a 0 `track_count`. An empty / all-disabled /
    /// all-unavailable set yields an empty library, not an error.
    fn rescan(&self) -> anyhow::Result<WatchUpdate> {
        let report = self.rescan_compute()?;
        let up = report.update;
        // Surface this scan's reconciliation deltas (missing / moved / relinked),
        // once per affected root. Each scanned (hence available) root reports against
        // its prior cache; an offline root was never scanned, so a drive unplugged
        // never mass-reports its tracks. The live watcher emits these AFTER
        // broadcasting the library refresh (see [`start_watching`]), so a notice
        // always lands once the list already reflects the change.
        self.emit_scan_events(report.scan_events);
        self.emit_skips(report.skipped);
        // A user source change (set_sources / set_folders / toggle) funnels through
        // here; re-arm the live watcher over the new root set if it is running. The
        // watcher's own background rescans call `rescan_compute`, not this, so they
        // never re-arm (and never recurse).
        self.rearm_watcher();
        Ok(up)
    }

    /// The enabled **and currently reachable** folder roots, in config order: the
    /// set the live watcher covers and a burst is scoped to. Handle sources are not
    /// watched (they rescan on app foreground, [`rescan_handles`](Self::rescan_handles)).
    fn enabled_reachable_roots(&self) -> Vec<PathBuf> {
        let folders = self.inner.folders.lock().expect("folders mutex");
        folders
            .iter()
            .filter_map(|f| match &f.source {
                SourceRef::Path(p) if f.enabled && p.is_dir() => Some(p.clone()),
                _ => None,
            })
            .collect()
    }

    /// Report what a scan passed over, one event per affected root.
    ///
    /// Never emits an empty notice: `skipped` only carries roots that actually
    /// skipped something, so a library this build fully decodes stays silent
    /// rather than nagging about nothing.
    fn emit_skips(&self, skipped: Skips) {
        for (root, groups) in skipped {
            self.emit(Event::TracksSkipped { root, groups });
        }
    }

    /// Fan out one scan's reconciliation deltas as events, one per affected root:
    /// moves first (informational: nothing is lost), then newly-missing files, then
    /// relinks. Never emits a zero count. Shared by the synchronous rescan path and
    /// the live watcher so both order the same way (after the library refresh).
    fn emit_scan_events(&self, events: Vec<RootScanEvents>) {
        for ev in events {
            if ev.moved > 0 {
                tracing::info!(root = ?ev.root, count = ev.moved, "tracks moved within a source");
                self.emit(Event::TracksMoved {
                    root: ev.root.clone(),
                    count: ev.moved,
                });
            }
            if ev.missing > 0 {
                self.emit(Event::TracksMissing {
                    root: ev.root.clone(),
                    count: ev.missing,
                });
            }
            if ev.relinked > 0 {
                self.emit(Event::TracksRelinked {
                    root: ev.root,
                    count: ev.relinked,
                });
            }
        }
    }

    /// A full rescan of every enabled + reachable root, the entry for a source
    /// change, a manual Rescan, and the deferred startup scan. See
    /// [`rescan_build`](Self::rescan_build).
    fn rescan_compute(&self) -> anyhow::Result<ScanReport> {
        let cfg = self.inner.folders.lock().expect("folders mutex").clone();
        self.rescan_build(cfg, None, None)
    }

    /// Like [`rescan_sources`](Self::rescan_sources) (a full rescan of every enabled +
    /// reachable root), but STREAMING: `on_partial` is called with the growing
    /// [`TrackView`] list as each source folder finishes baking, so a UI can fill in
    /// folder-by-folder during the scan, and the progress ticks report one grand total
    /// across all folders. The returned [`WatchUpdate`] is the final, authoritative
    /// result (identical to a plain rescan); the partials are a view-only preview.
    pub fn rescan_sources_streaming(
        &self,
        on_partial: &mut dyn FnMut(Vec<TrackView>),
    ) -> anyhow::Result<WatchUpdate> {
        let cfg = self.inner.folders.lock().expect("folders mutex").clone();
        let report = self.rescan_build(cfg, None, Some(on_partial))?;
        let up = report.update;
        self.emit_scan_events(report.scan_events);
        self.emit_skips(report.skipped);
        self.rearm_watcher();
        Ok(up)
    }

    /// Cancel the scan currently running, if any: set its cancel flag so the scan aborts
    /// cooperatively (within a file), releasing the store lock and committing nothing - the
    /// current library is kept. A no-op when no scan is in flight. Backs a "Stop" control; a
    /// superseding config change cancels the in-flight scan the same way (see `rescan_build`).
    pub fn cancel_scan(&self) {
        if let Some(cancel) = self
            .inner
            .scan_cancel
            .lock()
            .expect("scan_cancel mutex")
            .as_ref()
        {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// A **scoped** rescan: re-read only the roots in `affected` (that are enabled +
    /// reachable) and reuse every other root's cached baked bytes verbatim, the
    /// watcher's smart path. Byte-identical to a full rescan because each root bakes
    /// independently. A root in `affected` (or any root with no cached bytes to
    /// reuse) is re-scanned.
    fn rescan_scoped(
        &self,
        affected: &std::collections::HashSet<PathBuf>,
    ) -> anyhow::Result<ScanReport> {
        let cfg = self.inner.folders.lock().expect("folders mutex").clone();
        self.rescan_build(cfg, Some(affected), None)
    }

    /// The scan itself, **without emitting any event**: (incrementally) re-read the
    /// roots this call scans, all enabled + reachable roots when `affected` is
    /// `None`, else only those roots, swap in the aggregated library, refresh the
    /// per-source caches + baked bytes, and build the [`WatchUpdate`] plus the
    /// per-root deletions. Split out from [`rescan`](Self::rescan) so the live watcher
    /// can broadcast the library refresh *before* the deletion warning (the
    /// synchronous path emits inline right after, ordering the same way).
    fn rescan_build(
        &self,
        cfg: Vec<FolderConfig>,
        affected: Option<&std::collections::HashSet<PathBuf>>,
        on_partial: Option<&mut dyn FnMut(Vec<TrackView>)>,
    ) -> anyhow::Result<ScanReport> {
        use std::collections::HashSet;
        // Start clean: retire any streaming preview left over from a prior scan (e.g. one
        // that errored mid-stream), so id-resolving reads never keep using a dead preview.
        *self
            .inner
            .preview_library
            .lock()
            .expect("preview_library mutex") = None;
        // Each source's root (a handle resolves here, on the scan thread; `None` when
        // it did not resolve, so it lists as unavailable without failing the rest).
        let cfg = self.resolve_sources(cfg);
        let roots: Vec<Option<PathBuf>> = {
            let hr = self.inner.handle_roots.lock().expect("handle_roots mutex");
            cfg.iter().map(|f| hr.root_of(&f.source)).collect()
        };
        // The enabled + reachable subset of the configured set, in configured order:
        // what the store actually re-reads (it decides scoped-vs-full reuse itself).
        let to_scan: Vec<PathBuf> = cfg
            .iter()
            .zip(&roots)
            .filter_map(|(f, r)| r.clone().filter(|r| f.enabled && r.is_dir()))
            .collect();
        // The FULL configured set (disabled / offline roots included): the store keeps
        // a configured-but-unscanned root's cache warm and retires only the rest.
        let configured: HashSet<PathBuf> = roots.iter().flatten().cloned().collect();
        // Resolve the extraction parallelism for the current indexing mode. Copy the
        // mode out of the lock first: the initial sample can sleep ~200 ms and we
        // don't want to block a concurrent mode change.
        let mode = *self
            .inner
            .indexing_mode
            .lock()
            .expect("indexing_mode mutex");
        let ceiling = mode.ceiling();
        // A shared, live concurrency target the extractor re-reads per file. For
        // Automatic, a sampler keeps it tracking CPU load FOR THE DURATION of the
        // scan, a scan that starts idle but hits load mid-run throttles itself (and
        // vice-versa). Fixed modes leave it constant (no sampler).
        let target = Arc::new(AtomicUsize::new(mode.resolve_threads().min(ceiling)));
        let sampler = matches!(mode, IndexingMode::Automatic)
            .then(|| LoadSampler::spawn(Arc::clone(&target), ceiling));
        // Snapshot the live loudness map so the bake stamps any known per-track loudness
        // into the `.soulidx` (DAP + rebake-persistent column); fresh sweep results fill
        // in afterwards via the live map on the next rebake. The store takes the catalog's
        // on-disk `LoudnessRec`, so convert the host's `TrackLoudness` map into it.
        let loud_snapshot = self
            .inner
            .loudness_map
            .lock()
            .expect("loudness map mutex")
            .clone();
        let loud: HashMap<u64, soul_audio_catalog::LoudnessRec> = loud_snapshot
            .iter()
            .map(|(k, v)| (*k, (*v).into()))
            .collect();
        let persister = self.persister();
        // The scan is stale if the configured set changed since `cfg` was snapshotted:
        // the store checks this right before it mutates and discards the scan if so (a
        // source was added / removed / toggled since, triggering its OWN authoritative
        // rescan; committing this one could resurrect a just-removed source).
        // Install this scan's cancel flag, FIRST signalling any in-flight scan to abort so it
        // releases the store lock below promptly instead of blocking the config change (or the
        // Stop) that superseded it. Cooperative cancellation (best practice): the scan polls
        // the flag and winds down within a file.
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Some(prev) = self
            .inner
            .scan_cancel
            .lock()
            .expect("scan_cancel mutex")
            .replace(Arc::clone(&cancel))
        {
            prev.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        // The scan is stale if the configured set changed since `cfg` was snapshotted OR this
        // scan was cancelled: the store checks this right before it mutates and discards the
        // scan if so (a source was added / removed / toggled since, triggering its OWN
        // authoritative rescan; or a cancel/Stop asked to drop this one).
        let still_current = || {
            *self.inner.folders.lock().expect("folders mutex") == cfg
                && !cancel.load(std::sync::atomic::Ordering::Relaxed)
        };
        // Delegate the whole unit of work to the store: the scoped-vs-full reuse
        // decision, scan + bake, persist-identity-before-publish (holding a
        // persist-failed root to its prior bytes), retire de-configured roots, and the
        // one snapshot rebuild. The progress ticks fan out live on the scanning thread.
        let outcome = {
            let mut store = self.inner.store.lock().expect("store mutex");
            match on_partial {
                // Streaming: forward each growing library snapshot the scan publishes as
                // TrackViews, so the UI fills in folder-by-folder. The core partial
                // `Library` is wrapped in a backend projection to build views the same
                // way the final `views()` does (remote + loudness marks included).
                Some(cb) => {
                    let mut emit_partial = |core_lib: soul_audio_library::Library| {
                        let backend = Arc::new(soul_player_backend::library::Library::from_core(
                            Arc::new(core_lib),
                        ));
                        let mut views = backend.views();
                        self.mark_remote(&mut views);
                        self.mark_loudness(&mut views);
                        self.mark_metadata(&mut views);
                        // Publish the preview so cover-art lookups (`art` -> `path_of`)
                        // resolve against it, not the stale published library.
                        *self
                            .inner
                            .preview_library
                            .lock()
                            .expect("preview_library mutex") = Some(backend);
                        cb(views);
                    };
                    store.rescan_streaming(
                        &to_scan,
                        &configured,
                        affected,
                        &loud,
                        ceiling,
                        &target,
                        &cancel,
                        &mut |p| self.broadcast_scan_progress(Some(p)),
                        &mut emit_partial,
                        &still_current,
                        &*persister,
                    )
                }
                None => store.rescan(
                    &to_scan,
                    &configured,
                    affected,
                    &loud,
                    ceiling,
                    &target,
                    &cancel,
                    &mut |p| self.broadcast_scan_progress(Some(p)),
                    &still_current,
                    &*persister,
                ),
            }
        };
        // Terminal tick: the scan is over (whether it succeeded or errored), so retire
        // any progress indicator. Emitted on this same ordered stream *after* every
        // `Some` tick, so the UI's show→hide can't be left stuck.
        self.broadcast_scan_progress(None);
        drop(sampler); // stop the sampler as soon as the scan is done
        // A cancelled scan returns Err (it bailed before baking): treat it like a stale
        // result - keep the prior library, drop any preview, surface NO error - classified by
        // our own cancel flag, so a genuine scan failure still propagates below.
        if outcome.is_err() && cancel.load(std::sync::atomic::Ordering::Relaxed) {
            *self
                .inner
                .preview_library
                .lock()
                .expect("preview_library mutex") = None;
            return Ok(ScanReport {
                update: WatchUpdate {
                    views: self.views(),
                    sources: self.sources(),
                    remap: None,
                },
                scan_events: Vec::new(),
                skipped: Vec::new(),
            });
        }
        let RescanOutcome {
            snapshot,
            committed,
            not_saved,
            // The store surfaces removals as `removed`; the host does not emit a
            // per-removal event (the missing/moved deltas on `committed` cover it).
            removed: _removed,
            skipped,
            truncate_marks,
            metadata,
            stale,
        } = outcome?;
        // Stale: the store detected a concurrent config change and committed nothing
        // (the authoritative rescan owns the publish), so discard this result. It
        // neither renumbered the published library nor has committed deltas to report.
        if stale {
            // Discarded scan: drop any preview it published so reads fall back to the
            // still-current library.
            *self
                .inner
                .preview_library
                .lock()
                .expect("preview_library mutex") = None;
            return Ok(ScanReport {
                update: WatchUpdate {
                    views: self.views(),
                    sources: self.sources(),
                    remap: None,
                },
                scan_events: Vec::new(),
                skipped,
            });
        }
        // Surface each committed root's reconciliation. Only committed (durably
        // persisted, published) roots are reported: a held-back root publishes its
        // prior bytes, so re-attaching or reporting deltas against a library it does
        // not carry would be premature. An identity reset re-attaches user data by
        // path; the missing / moved / relinked deltas become the after-the-fact notices.
        let mut scan_events: Vec<RootScanEvents> = Vec::new();
        for c in &committed {
            if c.identity_reset {
                tracing::warn!(
                    root = ?c.root,
                    source_uid = c.source_uid,
                    "library identity was rebuilt (a fresh namespace was minted); \
                     re-attaching playlists and covers by file path"
                );
                self.emit(Event::LibraryIdentityRebuilt {
                    root: c.root.clone(),
                });
            }
            if c.missing != 0 || c.moved != 0 || c.relinked != 0 {
                scan_events.push(RootScanEvents {
                    root: c.root.clone(),
                    missing: c.missing,
                    moved: c.moved,
                    relinked: c.relinked,
                });
            }
        }
        // A root whose identity could not be persisted held its last saved state;
        // warn the UI so it can show the library is not durable for that root.
        for (root, err) in &not_saved {
            tracing::error!(
                root = ?root,
                error = %err,
                "scan state not persisted; holding the last saved state for this root"
            );
            self.emit(Event::LibraryStateNotSaved {
                root: root.clone(),
                error: err.clone(),
            });
        }
        // Publish the store's fresh snapshot (wrap the core snapshot in the app shell).
        let lib = Arc::new(Library::from_core(snapshot));
        let counts = lib.source_counts(); // (root, n) for the published roots only
        self.set_library(lib);
        // The authoritative library is now published; retire any streaming preview so
        // id-resolving reads fall back to it.
        *self
            .inner
            .preview_library
            .lock()
            .expect("preview_library mutex") = None;
        // This committed rescan already reconciled every root it covered, so a
        // `hold_rescans` guard need not re-scan them on drop: clear its dirty set
        // (the organizer's own `add_folder` reconcile runs through here, making the
        // guard drop a no-op instead of a redundant second scan).
        if let Some(state) = self
            .inner
            .rescan_hold
            .lock()
            .expect("rescan_hold mutex")
            .as_mut()
        {
            state.dirty.clear();
        }
        // The identity of every committed root is now durable, so it is safe to drop
        // the move-journal lines this scan consumed (off the UI thread, with a short
        // retry) and to flush the disposable metadata half (coalesced).
        Self::truncate_journals(truncate_marks);
        self.persist_metadata_coalesced(metadata);
        // Status for the FULL configured set, disabled / unavailable sources are
        // listed too, with 0 tracks, so the caller can render and re-enable them.
        let local_sources: Vec<SourceStatus> = cfg
            .iter()
            .zip(&roots)
            .map(|(f, root)| {
                let root = root.as_ref().filter(|r| r.is_dir());
                let track_count = match root {
                    Some(root) if f.enabled => counts
                        .iter()
                        .find(|(r, _)| r == root)
                        .map_or(0, |(_, n)| *n),
                    _ => 0,
                };
                SourceStatus {
                    path: f.source.key(),
                    enabled: f.enabled,
                    available: root.is_some(),
                    track_count,
                    kind: SourceKind::Local {
                        path: f.source.key(),
                    },
                    remote: None,
                    index_skew: None,
                }
            })
            .collect();
        // Cache the computed status (with real counts) so `sources()`, the
        // startup UI seed, reports true counts, not a 0 placeholder.
        *self.inner.last_sources.lock().expect("last_sources mutex") = local_sources.clone();
        // `set_library` above just cleared `Inner::remote_library` (a fresh local
        // `Library`'s compound ids don't match the old aggregate, see its own doc
        // comment), so a folder reconcile (e.g. Rescan) must rebuild the
        // remote-aware aggregate from the FRESH local bytes just cached above plus
        // every still-retained remote, exactly like `add_remote_source` does.
        // Without this, a rescan silently drops every remote track from `views`
        // (the WatchUpdate reverts to local-only) and zeroes each remote's
        // `track_count` (`remote_statuses` reads `remote_library`'s per-source
        // counts, which were just nulled) even though the remote itself is still
        // connected, the "rescan shows 0 tracks on the remote" bug. Harmless when
        // there are no remotes: rebuilding would just reclone EVERY source's baked
        // `.soulidx` bytes and produce an aggregate equal to the plain local library, so
        // skip it when there is nothing to aggregate in (wasteful on every rescan,
        // including every watcher-triggered one).
        if !self.inner.remotes.lock().expect("remotes mutex").is_empty() {
            self.rebuild_remote_library();
        }
        // With remotes, the aggregate (local ∪ retained, enabled remotes) is now active
        // in `self.inner.library`, not the local-only `lib` above, so a connected
        // remote's tracks stay in the WatchUpdate and `views()` stamps `remote_source`
        // on them. With none, the local-only `lib` set above stays active (equivalent).
        let views = self.views();
        // A folder reconcile (e.g. Rescan) must STILL report the retained REMOTE
        // sources with their live health, otherwise the WatchUpdate drops them
        // and the UI shows a connected remote as offline. Append them exactly as
        // `sources()` does; `last_sources` stays local-only above so `sources()`
        // never double-counts the remotes.
        let mut sources = local_sources;
        sources.extend(self.remote_statuses());
        // The library changed; (re)enqueue it for background loudness analysis so new tracks
        // get a loudness/DR value. No-op if no actor is running yet (single-flight when it is).
        self.start_library_analysis();
        // The swap's id remap (built + stored by `set_library` above): carry it on the
        // update so the UI can translate any `TrackId`s it still holds.
        let remap = self
            .inner
            .last_remap
            .lock()
            .expect("last_remap mutex")
            .clone();
        Ok(ScanReport {
            update: WatchUpdate {
                views,
                sources,
                remap,
            },
            scan_events,
            skipped,
        })
    }

    /// Drop the move-journal lines each committed scan consumed, now the identity
    /// that recorded them is durable (the journal-truncation contract: persist,
    /// then truncate). Runs on a detached worker so a locked / slow journal never
    /// stalls the scan, with a short backoff (50 ms / 200 ms / 1 s) because the
    /// journal lock may be briefly held by a concurrent recorder; a final failure
    /// is only logged, the next scan re-reads and re-truncates the same lines
    /// harmlessly (already-applied moves report as ignored).
    fn truncate_journals(marks: Vec<(PathBuf, journal::Mark)>) {
        if marks.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            for (root, mark) in marks {
                let mut last_err = match journal::truncate(&root, &mark) {
                    Ok(_) => continue,
                    Err(e) => e,
                };
                let mut done = false;
                for backoff_ms in [50u64, 200, 1000] {
                    std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
                    match journal::truncate(&root, &mark) {
                        Ok(_) => {
                            done = true;
                            break;
                        }
                        Err(e) => last_err = e,
                    }
                }
                if !done {
                    tracing::warn!(
                        ?root,
                        error = %last_err,
                        "move journal truncate failed after retries; next scan re-reads it"
                    );
                }
            }
        });
    }

    /// Flush the disposable metadata half of each committed root after a publish,
    /// coalesced to at most once per [`METADATA_COALESCE`] while scans keep coming:
    /// metadata is re-extractable, so a skipped write only costs a later re-read,
    /// and a tight burst of watcher rescans must not thrash the disk. Runs on a
    /// detached worker (the write can be large). A final write on exit is forced by
    /// [`flush_scan_state`](Self::flush_scan_state).
    fn persist_metadata_coalesced(&self, roots_meta: Vec<(PathBuf, Metadata)>) {
        if roots_meta.is_empty() {
            return;
        }
        {
            let mut last = self
                .inner
                .last_metadata_flush
                .lock()
                .expect("metadata flush mutex");
            let now = std::time::Instant::now();
            match *last {
                Some(t) if now.duration_since(t) < METADATA_COALESCE => return,
                _ => *last = Some(now),
            }
        }
        let persister = self.persister();
        std::thread::spawn(move || {
            for (root, meta) in roots_meta {
                persister.persist_metadata(&root, &meta);
            }
        });
    }

    /// Force a final flush of every warm root's disposable metadata half to the
    /// persister, bypassing the coalesce window. The identity half is already
    /// durable (written before every publish); this only saves a re-read next
    /// launch, so the app calls it once on exit.
    pub fn flush_scan_state(&self) {
        let caches = self
            .inner
            .store
            .lock()
            .expect("store mutex")
            .caches_snapshot();
        let persister = self.persister();
        *self
            .inner
            .last_metadata_flush
            .lock()
            .expect("metadata flush mutex") = Some(std::time::Instant::now());
        for (root, cache) in &caches {
            persister.persist_metadata(root, cache.metadata());
        }
    }

    /// Seed the configured-source set from `(path, enabled)` pairs, replacing any
    /// current set, then [`rescan`](Self::rescan). Pairs are deduped preserving
    /// order (the first occurrence of a path wins). Use this at startup to restore
    /// the persisted set with each source's saved enabled flag.
    ///
    /// Does **not** change playback, managing what is configured is separate from
    /// what is playing; re-scanning re-bakes, so compound ids can shift and the
    /// caller should re-queue from the returned views if it wants.
    pub fn set_sources(&self, entries: &[(PathBuf, bool)]) -> anyhow::Result<WatchUpdate> {
        self.set_source_refs(&source_ref::path_refs(entries))
    }

    /// [`set_sources`](Self::set_sources) for any [`SourceRef`] (folders and handles).
    pub fn set_source_refs(&self, entries: &[(SourceRef, bool)]) -> anyhow::Result<WatchUpdate> {
        self.configure_source_refs(entries);
        self.rescan()
    }

    /// Seed the configured-source set from `(path, enabled)` pairs **without
    /// scanning**, for a fast first paint. The window can render the Sources list
    /// immediately ([`sources`](Self::sources) falls back to a count-0 listing of the
    /// configured set before any scan), while the actual library scan runs off the
    /// main thread afterwards via [`rescan_sources`](Self::rescan_sources). Pairs are
    /// deduped preserving order (first occurrence of a path wins). Touches only the
    /// configured set, not the library, the caches, or the watcher.
    pub fn configure_sources(&self, entries: &[(PathBuf, bool)]) {
        self.configure_source_refs(&source_ref::path_refs(entries));
    }

    /// [`configure_sources`](Self::configure_sources) for any [`SourceRef`].
    pub fn configure_source_refs(&self, entries: &[(SourceRef, bool)]) {
        let set = dedup_configs(entries.iter().map(|(s, en)| (s, *en)));
        *self.inner.folders.lock().expect("folders mutex") = set;
    }

    /// Rescan the already-configured source set and return the refreshed
    /// [`WatchUpdate`], the public entry the app's deferred startup scan (and a
    /// manual Rescan) runs off the main thread. Same as the internal post-mutation
    /// rescan but without changing the configured set. Emits the missing / moved /
    /// relinked notices for any reconciled changes and re-arms the watcher if it is
    /// running.
    pub fn rescan_sources(&self) -> anyhow::Result<WatchUpdate> {
        self.rescan()
    }

    /// Seed the per-source scan caches (as persisted by a previous run), keyed by
    /// root path, **before** [`set_sources`](Self::set_sources), so the first scan
    /// at startup is a warm diff (only new/changed files re-read) instead of a cold
    /// full read of the whole library. The caller restores this from disk and must
    /// drop any caches written by an incompatible importer build (compare the
    /// stored version against [`SCAN_CACHE_VERSION`]) before seeding. Replaces any
    /// current cache map.
    pub fn seed_caches(&self, caches: HashMap<PathBuf, ScanCache>) {
        self.inner
            .store
            .lock()
            .expect("store mutex")
            .seed_caches(caches);
    }

    /// The current per-source scan caches, keyed by root path, persist this (with
    /// [`SCAN_CACHE_VERSION`]) after scans so the next startup is warm (see
    /// [`seed_caches`](Self::seed_caches)). Holds one warm cache per configured
    /// root that has been scanned; de-configured roots are already pruned.
    #[must_use]
    pub fn caches_snapshot(&self) -> HashMap<PathBuf, ScanCache> {
        self.inner
            .store
            .lock()
            .expect("store mutex")
            .caches_snapshot()
    }

    /// The enabled local roots' baked `.soulidx` index bytes, keyed by root path, for the
    /// app to persist as a WARM-START cache so the next launch can show the library before
    /// its authoritative rescan runs (see [`publish_index_bytes`](Self::publish_index_bytes)).
    /// Empty before the first scan. `IndexBlob` is an `Arc<[u8]>`, so this copies the bytes
    /// out once for the caller to write to disk.
    #[must_use]
    pub fn local_index_bytes(&self) -> Vec<(PathBuf, Vec<u8>)> {
        self.local_source_blobs()
            .into_iter()
            .map(|(root, blob)| (root, blob.to_vec()))
            .collect()
    }

    /// Publish a library built from PERSISTED index bytes WITHOUT scanning, for an instant
    /// warm startup: the restored library is on screen before the (slower) authoritative
    /// rescan runs. Each entry is a `(root, baked .soulidx bytes)` pair from a previous
    /// session's [`local_index_bytes`](Self::local_index_bytes). A blob whose `.soulidx`
    /// format this build can't read (a stale cache from before an app update) is SKIPPED (it
    /// would read as an empty catalog); the rescan rebuilds it to the current format. Returns
    /// the published [`TrackView`]s (empty if nothing usable was supplied, so the caller can
    /// fall back to a plain scan). The caller folds these in like a streaming partial; the
    /// subsequent rescan's `set_library` remaps ids the same way it does for any swap.
    pub fn publish_index_bytes(&self, entries: Vec<(PathBuf, Vec<u8>)>) -> Vec<TrackView> {
        let mut roots: Vec<PathBuf> = Vec::with_capacity(entries.len());
        let mut blobs: Vec<IndexBlob> = Vec::with_capacity(entries.len());
        for (root, bytes) in entries {
            let blob: IndexBlob = Arc::from(bytes);
            // Only publish a blob this build can actually read; a wrong-version one reads as
            // an empty catalog, so skipping it avoids blanking a source on screen until the
            // rescan rebuilds it.
            if soul_player_backend::library::index_is_current(&blob) {
                roots.push(root);
                blobs.push(blob);
            }
        }
        if blobs.is_empty() {
            return Vec::new();
        }
        self.set_library(Arc::new(Library::from_source_bytes(&roots, blobs)));
        self.views()
    }

    /// Set the library-scan [`IndexingMode`] (the "indexing speed" the user picks in
    /// Settings). Applies to the **next** scan, current scans keep their resolved
    /// thread count. The app restores the persisted choice at startup; call before
    /// (or any time after) the first scan.
    pub fn set_indexing_mode(&self, mode: IndexingMode) {
        *self
            .inner
            .indexing_mode
            .lock()
            .expect("indexing_mode mutex") = mode;
    }

    /// The current [`IndexingMode`] (for seeding the Settings UI).
    #[must_use]
    pub fn indexing_mode(&self) -> IndexingMode {
        *self
            .inner
            .indexing_mode
            .lock()
            .expect("indexing_mode mutex")
    }

    /// The current background [`LoudnessAnalysisMode`] (for seeding the Settings UI / tests).
    #[must_use]
    pub fn loudness_analysis_mode(&self) -> LoudnessAnalysisMode {
        *self
            .inner
            .loudness_mode
            .lock()
            .expect("loudness_mode mutex")
    }

    /// How many sources are configured right now, local folders plus remote servers. Each
    /// consumes one of the [`MAX_SOURCES`] compound-id slots; the UI reads this to refuse a
    /// 17th add before it reaches the scan (which would panic). Counts configured sources
    /// whether enabled or not: a source keeps its slot while disabled.
    pub fn source_count(&self) -> usize {
        let locals = self.inner.folders.lock().expect("folders mutex").len();
        let remotes = self.inner.remotes.lock().expect("remotes mutex").len();
        locals + remotes
    }

    /// Refuse a *new* remote `url` that would push the configured-source count past
    /// [`MAX_SOURCES`]. An already-configured url is re-added in place (no new slot), so it is
    /// always allowed. Checked early (before the browser login / index fetch) so a doomed add
    /// fails fast.
    fn ensure_room_for_remote(&self, url: &str) -> anyhow::Result<()> {
        let normalized = url.trim_end_matches('/');
        let already = self
            .inner
            .remotes
            .lock()
            .expect("remotes mutex")
            .iter()
            .any(|(server, _)| server.url == normalized);
        anyhow::ensure!(
            already || self.source_count() < MAX_SOURCES,
            "cannot add another source: the maximum of {MAX_SOURCES} sources is already configured"
        );
        Ok(())
    }

    /// Reconcile the configured-source set to exactly `refs` (deduped, preserving
    /// order), **without scanning**. The **enabled flag** of any source already
    /// configured is **preserved**; a newly-introduced one defaults to enabled.
    /// Sources absent from `refs` are dropped. Split out from [`set_folders`] so the
    /// streaming add path can update the set and then run a STREAMING rescan.
    fn reconcile_source_set(&self, refs: &[SourceRef]) {
        let prev = self.inner.folders.lock().expect("folders mutex").clone();
        let set = dedup_configs(refs.iter().map(|r| {
            let old = prev.iter().find(|f| f.source.same(r));
            (r, old.is_none_or(|f| f.enabled))
        }));
        *self.inner.folders.lock().expect("folders mutex") = set;
    }

    /// Reconcile the configured-source set to exactly the folders `roots` (deduped,
    /// preserving order), then [`rescan`](Self::rescan). The **enabled flag** of any
    /// path already configured is **preserved**; a newly-introduced path defaults to
    /// enabled. Sources absent from `roots` (handles included) are dropped.
    ///
    /// Does **not** change playback, see [`set_sources`](Self::set_sources) for
    /// the re-bake caveat.
    pub fn set_folders(&self, roots: &[PathBuf]) -> anyhow::Result<WatchUpdate> {
        let refs: Vec<SourceRef> = roots.iter().cloned().map(SourceRef::Path).collect();
        self.reconcile_source_set(&refs);
        self.rescan()
    }

    /// The configured set plus `source` (unchanged if already configured),
    /// refusing a genuinely new source at [`MAX_SOURCES`] before it can push the
    /// scan's MultiCatalog past its slot cap and panic the scan thread.
    fn with_added(&self, source: &SourceRef) -> anyhow::Result<Vec<SourceRef>> {
        let mut set: Vec<SourceRef> = self.source_refs().into_iter().map(|(s, _)| s).collect();
        if !set.iter().any(|s| s.same(source)) {
            anyhow::ensure!(
                self.source_count() < MAX_SOURCES,
                "cannot add another source: the maximum of {MAX_SOURCES} sources is already configured"
            );
            set.push(source.clone());
        }
        Ok(set)
    }

    /// Add `dir` to the configured set (no-op if already configured, preserving
    /// its flag) and re-aggregate. A freshly-added source is enabled by default.
    pub fn add_folder(&self, dir: &Path) -> anyhow::Result<WatchUpdate> {
        self.add_source_ref(&SourceRef::Path(dir.to_path_buf()))
    }

    /// [`add_folder`](Self::add_folder) for any [`SourceRef`] (folders and handles).
    pub fn add_source_ref(&self, source: &SourceRef) -> anyhow::Result<WatchUpdate> {
        self.reconcile_source_set(&self.with_added(source)?);
        self.rescan()
    }

    /// Like [`add_folder`](Self::add_folder), but STREAMING: as the newly-added
    /// (cold) root is indexed, `on_partial` is called with the growing
    /// [`TrackView`] list folder-by-folder (and within a large folder), so a UI
    /// fills Albums / Artists / Tracks in DURING the first scan of the source
    /// instead of waiting for it to finish. The returned [`WatchUpdate`] is the
    /// final, authoritative result (identical to [`add_folder`]); the partials are
    /// a view-only preview. Mirrors [`rescan_sources_streaming`] for the add case,
    /// including the `MAX_SOURCES` guard before a genuinely new source is pushed.
    pub fn add_folder_streaming(
        &self,
        dir: &Path,
        on_partial: &mut dyn FnMut(Vec<TrackView>),
    ) -> anyhow::Result<WatchUpdate> {
        self.reconcile_source_set(&self.with_added(&SourceRef::Path(dir.to_path_buf()))?);
        self.rescan_sources_streaming(on_partial)
    }

    /// Remove `dir` from the configured set (no-op if not configured) and
    /// re-aggregate. A handle source is addressed by its listed path (its key).
    pub fn remove_folder(&self, dir: &Path) -> anyhow::Result<WatchUpdate> {
        self.remove_where(|s| s.matches_path(dir))
    }

    /// [`remove_folder`](Self::remove_folder) for any [`SourceRef`]; a handle is
    /// [released](SourceResolver::release) first.
    pub fn remove_source_ref(&self, source: &SourceRef) -> anyhow::Result<WatchUpdate> {
        self.remove_where(|s| s.same(source))
    }

    fn remove_where(&self, gone: impl Fn(&SourceRef) -> bool) -> anyhow::Result<WatchUpdate> {
        let resolver = Arc::clone(&self.inner.resolver.lock().expect("resolver mutex"));
        let mut set: Vec<SourceRef> = self.source_refs().into_iter().map(|(s, _)| s).collect();
        set.retain(|s| {
            let remove = gone(s);
            if remove && s.is_handle() {
                resolver.release(s);
            }
            !remove
        });
        self.reconcile_source_set(&set);
        self.rescan()
    }

    /// Flip the enabled flag of the configured source at `dir` (no-op if `dir`
    /// isn't configured) and [`rescan`](Self::rescan). Disabling a source drops
    /// its tracks from the library but keeps the source listed, so it can be
    /// re-enabled without re-adding it.
    pub fn set_folder_enabled(&self, dir: &Path, enabled: bool) -> anyhow::Result<WatchUpdate> {
        self.set_enabled_where(|s| s.matches_path(dir), enabled)
    }

    /// [`set_folder_enabled`](Self::set_folder_enabled) for any [`SourceRef`].
    pub fn set_source_ref_enabled(
        &self,
        source: &SourceRef,
        enabled: bool,
    ) -> anyhow::Result<WatchUpdate> {
        self.set_enabled_where(|s| s.same(source), enabled)
    }

    fn set_enabled_where(
        &self,
        hit: impl Fn(&SourceRef) -> bool,
        enabled: bool,
    ) -> anyhow::Result<WatchUpdate> {
        {
            let mut g = self.inner.folders.lock().expect("folders mutex");
            if let Some(f) = g.iter_mut().find(|f| hit(&f.source)) {
                f.enabled = enabled;
            }
        }
        self.rescan()
    }

    /// Rescan when a handle source is configured (its root is re-resolved and
    /// re-read): the app calls this on foreground, since handles are not watched.
    /// With no handle configured it returns the current state without scanning.
    pub fn rescan_handles(&self) -> anyhow::Result<WatchUpdate> {
        if !self.source_refs().iter().any(|(s, _)| s.is_handle()) {
            return Ok(WatchUpdate {
                views: self.views(),
                sources: self.sources(),
                remap: None,
            });
        }
        self.rescan()
    }

    /// The configured sources as [`SourceStatus`], in order, a cheap listing that
    /// does **not** re-scan: it returns the status cached by the most recent
    /// [`rescan`](Self::rescan), so [`track_count`](SourceStatus::track_count)
    /// carries the real per-source counts from the last aggregation (ideal for
    /// seeding UI state at startup). Falls back to a count-0 listing of the
    /// configured set (with live `is_dir` availability) only before the first scan
    /// e.g. if the most recent scan errored.
    ///
    /// Also appends a [`SourceStatus`] for every retained remote (see
    /// [`remote_statuses`](Self::remote_statuses)), remotes aren't part of
    /// the cached local listing above, so they're folded in on every call
    /// regardless of which branch produced the local half.
    pub fn sources(&self) -> Vec<SourceStatus> {
        let cached = self
            .inner
            .last_sources
            .lock()
            .expect("last_sources mutex")
            .clone();
        let mut out = if !cached.is_empty() {
            cached
        } else {
            let roots = self.inner.handle_roots.lock().expect("handle_roots mutex");
            self.inner
                .folders
                .lock()
                .expect("folders mutex")
                .iter()
                .map(|f| SourceStatus {
                    path: f.source.key(),
                    enabled: f.enabled,
                    available: roots.reachable(&f.source).is_some(),
                    track_count: 0,
                    kind: SourceKind::Local {
                        path: f.source.key(),
                    },
                    remote: None,
                    index_skew: None,
                })
                .collect()
        };
        out.extend(self.remote_statuses());
        out
    }

    /// A [`SourceStatus`] for every remote retained in `Inner::remotes`,
    /// using only the CACHED
    /// [`RemoteHealth`] from the last [`refresh_remote_health`](Self::refresh_remote_health)
    /// call (never probes the network itself, so [`sources`](Self::sources)
    /// stays non-blocking). A remote that hasn't been probed yet reports an
    /// "unknown" health (offline, no latency/version, no timestamp) rather
    /// than panicking or blocking on a probe. `track_count` is summed from
    /// the live remote-aggregate's per-source counts for that server's
    /// sentinel roots (`remote:{url}#i`, see [`RemoteLibrary::build`]), 0
    /// if no remote aggregate has been built yet.
    fn remote_statuses(&self) -> Vec<SourceStatus> {
        let servers: Vec<Arc<RemoteServer>> = self
            .inner
            .remotes
            .lock()
            .expect("remotes mutex")
            .iter()
            .map(|(server, _blobs)| Arc::clone(server))
            .collect();
        if servers.is_empty() {
            return Vec::new();
        }
        let (source_counts, stale) = {
            let guard = self
                .inner
                .remote_library
                .lock()
                .expect("remote_library mutex");
            (
                guard.as_ref().map(|lib| lib.library().source_counts()),
                guard
                    .as_ref()
                    .map(|lib| lib.stale_remotes().to_vec())
                    .unwrap_or_default(),
            )
        };
        let health_cache = self
            .inner
            .remote_health
            .lock()
            .expect("remote_health mutex");
        servers
            .into_iter()
            .map(|server| {
                // Each of this server's blobs was given a sentinel root
                // `remote:{url}#i` by `RemoteLibrary::build`, sum every
                // source whose root falls in that server's namespace.
                let prefix = format!("remote:{}#", server.url);
                let track_count = source_counts.as_ref().map_or(0, |counts| {
                    counts
                        .iter()
                        .filter(|(root, _)| root.to_string_lossy().starts_with(&prefix))
                        .map(|(_, n)| *n)
                        .sum()
                });
                let health = health_cache
                    .get(&server.url)
                    .cloned()
                    .unwrap_or(RemoteHealth {
                        online: false,
                        latency_ms: None,
                        server_version: None,
                        index_version: None,
                        last_checked_unix: None,
                    });
                SourceStatus {
                    path: PathBuf::from(&server.url),
                    enabled: self.remote_is_enabled(&server.url),
                    available: health.online,
                    track_count,
                    kind: SourceKind::Remote {
                        url: server.url.clone(),
                    },
                    remote: Some(health),
                    index_skew: stale.iter().find(|s| s.url == server.url).map(|s| s.skew),
                }
            })
            .collect()
    }

    /// Probe every retained remote's health over the network (one blocking
    /// `GET /v0/ping` per remote via [`remote::probe_health`]), cache the
    /// result, and return the refreshed [`sources`](Self::sources). THIS is
    /// the one entry point that does network I/O for remote health,
    /// `sources()` itself never blocks. Callers (the Inc-2 periodic poller,
    /// a manual "refresh" action) are expected to run this off the UI
    /// thread, the same way a library rescan is.
    pub fn refresh_remote_health(&self) -> Vec<SourceStatus> {
        let servers: Vec<Arc<RemoteServer>> = self
            .inner
            .remotes
            .lock()
            .expect("remotes mutex")
            .iter()
            .map(|(server, _blobs)| Arc::clone(server))
            .collect();
        let now = now_unix();
        // Probe every remote CONCURRENTLY, and WITHOUT holding `remote_health`. Each
        // `GET /v0/ping` blocks up to the 5s ping timeout, so probing sequentially made
        // the refresh take the SUM of the timeouts (several offline remotes = tens of
        // seconds); one scoped thread per remote bounds it to the slowest SINGLE probe.
        // The lock is still taken only for the fast inserts below, so `sources()` /
        // `remote_statuses()` on the UI thread never wait on a probe. (Bounded fan-out:
        // at most MAX_SOURCES remotes.)
        let probed: Vec<(String, RemoteHealth)> = std::thread::scope(|scope| {
            // The collect is load-bearing: it spawns ALL probe threads before any
            // join below, so the health probes run in parallel. A lazy iterator
            // would interleave spawn and join and serialize them.
            #[allow(clippy::needless_collect)]
            let handles: Vec<_> = servers
                .iter()
                .map(|server| {
                    scope.spawn(move || (server.url.clone(), remote::probe_health(server, now)))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("remote-health probe thread panicked"))
                .collect()
        });
        {
            let mut cache = self
                .inner
                .remote_health
                .lock()
                .expect("remote_health mutex");
            for (url, health) in probed {
                cache.insert(url, health);
            }
        }
        self.sources()
    }

    /// The configured source paths, in order, including any currently disabled or
    /// unavailable (so a source is never lost to a toggle or a transient outage).
    /// A handle source lists as its [`key`](SourceRef::key).
    pub fn watched_folders(&self) -> Vec<PathBuf> {
        let folders = self.inner.folders.lock().expect("folders mutex");
        folders.iter().map(|f| f.source.key()).collect()
    }

    /// The configured sources with their enabled flags, in order (a refreshed
    /// handle token included, so the app can persist it).
    pub fn source_refs(&self) -> Vec<(SourceRef, bool)> {
        let folders = self.inner.folders.lock().expect("folders mutex");
        folders
            .iter()
            .map(|f| (f.source.clone(), f.enabled))
            .collect()
    }

    /// Choose the output device, by name (one of [`output_devices`](Self::output_devices));
    /// `None` (or an empty string, normalized to `None`) means the system default. If
    /// the named device is gone when the sink is built, playback falls back to the
    /// system default.
    ///
    /// Applies **live**: if a track is playing, the pump rebuilds the sink onto the new
    /// device on the current track (position + ReplayGain preserved), accepting the
    /// brief hardware reopen, the field consensus (foobar / Roon) is to switch
    /// immediately. If nothing is playing, the choice takes effect when playback next
    /// starts.
    pub fn set_output_device(&self, name: Option<String>) {
        let name = name.filter(|n| !n.is_empty());
        self.inner
            .output_config
            .lock()
            .expect("output config mutex")
            .device = name;
    }

    /// The output device currently in effect (what the pump is using), which reflects
    /// both a user pick and a follow-default auto-switch. None = system default.
    pub fn output_device(&self) -> Option<String> {
        self.inner
            .output_config
            .lock()
            .expect("output config mutex")
            .device
            .clone()
    }

    /// The available output device names on this host, for a device picker. Empty
    /// if the host exposes none (e.g. a headless CI machine). Delegates to
    /// [`soul_audio_desktop::output_device_names`].
    pub fn output_devices(&self) -> Vec<String> {
        soul_audio_desktop::output_device_names()
    }

    /// The current system-default output device name, if any, to label / preselect
    /// the "system default" choice. Delegates to
    /// [`soul_audio_desktop::default_output_device_name`].
    pub fn default_output_device(&self) -> Option<String> {
        soul_audio_desktop::default_output_device_name()
    }

    /// Ask for bit-perfect **exclusive** output (WASAPI exclusive mode on Windows),
    /// or shared mode. Like [`set_output_device`](Self::set_output_device), this
    /// applies **live**, if a track is playing, the pump reopens the device in the
    /// new mode on the current track. If the device can't do exclusive at its native
    /// format (in use, 16-bit-only, Bluetooth) or this build/platform has no
    /// exclusive backend, it falls back to shared automatically (unless strict); read
    /// the outcome from [`exclusive_status`](Self::exclusive_status).
    pub fn set_exclusive(&self, on: bool) {
        self.inner
            .output_config
            .lock()
            .expect("output config mutex")
            .exclusive = on;
    }

    /// Whether exclusive output is currently requested (for seeding the Settings
    /// toggle). Whether it is actually *active* is a property of the live stream,
    /// see the signal path's `exclusive` flag and
    /// [`exclusive_status`](Self::exclusive_status).
    #[must_use]
    pub fn exclusive_requested(&self) -> bool {
        self.inner
            .output_config
            .lock()
            .expect("output config mutex")
            .exclusive
    }

    /// Set **strict** exclusive (exclusive-or-stop): when on together with
    /// [`set_exclusive`](Self::set_exclusive), an exclusive-open failure will NOT fall
    /// back to shared, playback simply doesn't start, and
    /// [`exclusive_status`](Self::exclusive_status) reports
    /// [`ExclusiveStatus::Unavailable`]. Strict-only changes don't rebuild the live
    /// sink (they only affect how a future exclusive-open handles a device refusal);
    /// they take effect with the next device/exclusive change or spawn.
    pub fn set_exclusive_strict(&self, on: bool) {
        self.inner
            .output_config
            .lock()
            .expect("output config mutex")
            .strict = on;
    }

    /// Whether strict exclusive is requested (for seeding the Settings toggle).
    #[must_use]
    pub fn exclusive_strict(&self) -> bool {
        self.inner
            .output_config
            .lock()
            .expect("output config mutex")
            .strict
    }

    /// Opt in to following the system default output device even when
    /// [`set_output_device`](Self::set_output_device) names an explicit choice: a
    /// background watcher (started for [`SinkMode::Device`](crate::SinkMode::Device))
    /// re-points the selected device to the new default whenever it changes (shared
    /// mode only; [`set_exclusive`](Self::set_exclusive) owns its device and is never
    /// retargeted). Off by default, matching the pre-existing "system default" MODE,
    /// which only engages when no device is pinned at all.
    pub fn set_follow_default(&self, on: bool) {
        self.inner
            .output_config
            .lock()
            .expect("output config mutex")
            .follow_default = on;
    }

    /// Whether following the system default output device is requested (for
    /// seeding the Settings toggle).
    #[must_use]
    pub fn follow_default(&self) -> bool {
        self.inner
            .output_config
            .lock()
            .expect("output config mutex")
            .follow_default
    }

    /// What the most recent device spawn's exclusive request resolved to (active at
    /// a negotiated device format / fell back to shared with a reason / shared by
    /// choice). The sink factory writes this when it opens the device; before the
    /// first device spawn it is [`ExclusiveStatus::Shared`].
    #[must_use]
    pub fn exclusive_status(&self) -> ExclusiveStatus {
        self.inner
            .exclusive_status
            .lock()
            .expect("exclusive status mutex")
            .clone()
    }

    /// Set the ReplayGain playback normalization: `mode` picks track vs album (vs
    /// off) gain, `preamp_db` is a constant dB offset applied on top. Remembered
    /// so the NEXT playback session starts already normalized (the stored value is
    /// sent to the actor on spawn), AND, unlike the output device, applied to the
    /// LIVE actor right away if one is running, so a change in Settings is heard on
    /// the current track at its next pump cycle. Safe to call before any folder is
    /// opened: it just records the choice (no actor is spawned just to set it).
    pub fn set_replay_gain(&self, mode: ReplayGainMode, preamp_db: f32) {
        *self.inner.replay_gain.lock().expect("replay_gain mutex") = (mode, preamp_db);
        // Apply to a live actor only, never spawn one just to set the gain (that
        // would open a device stream before the user has played anything).
        if let Some(actor) = self.inner.player.lock().expect("player mutex").as_ref() {
            actor.send(Command::SetReplayGain { mode, preamp_db });
        }
    }

    /// Set how the background loudness sweep runs (Off / Throttled / Full). Remembered so a
    /// freshly-spawned actor is told the current mode on spawn (see
    /// [`ensure_actor`](Self::ensure_actor)), and applied to a LIVE actor right away. Safe to
    /// call before any folder is opened, it just records the choice (no actor is spawned).
    pub fn set_loudness_analysis_mode(&self, mode: LoudnessAnalysisMode) {
        *self
            .inner
            .loudness_mode
            .lock()
            .expect("loudness_mode mutex") = mode;
        if let Some(actor) = self.inner.player.lock().expect("player mutex").as_ref() {
            actor.send(Command::SetLoudnessAnalysisMode(mode));
        }
    }

    /// Set the whole DSP chain (its ordered, typed DSP units). Like
    /// [`set_replay_gain`](Self::set_replay_gain), it applies to the LIVE stream at
    /// its next block, the device sink reads the shared chain each block, and is
    /// remembered for the next spawn, without ever spawning an actor just to set it.
    /// An empty / disabled / all-flat chain is a bit-exact passthrough. Each EQ unit's
    /// bands are truncated to [`MAX_BANDS`](eq::MAX_BANDS), and every band and preamp is
    /// clamped into the legal gain/freq/Q envelope with non-finite values stripped (see
    /// [`eq::sanitize_chain`]): a chain loaded from a hand-edited or corrupt config reaches
    /// this live-stream setter unvalidated, and an out-of-range or NaN/inf value would
    /// otherwise drive the real-time biquad to a full-scale blast or poison its state.
    pub fn set_dsp_chain(&self, mut units: Vec<eq::DspUnit>) {
        eq::sanitize_chain(&mut units);
        let mut chain = self.inner.dsp.lock().expect("dsp chain mutex");
        chain.units = units;
        chain.generation = chain.generation.wrapping_add(1);
    }

    /// The live DSP chain the device sink is applying (a clone of the shared state).
    /// Symmetric with [`set_dsp_chain`](Self::set_dsp_chain), lets callers and tests
    /// read back exactly what the engine will apply at its next block, including the
    /// `generation` counter that tells the sink to re-design.
    #[must_use]
    pub fn dsp_chain(&self) -> eq::DspChain {
        self.inner.dsp.lock().expect("dsp chain mutex").clone()
    }

    /// The latest spectrum-analyzer snapshot `(seq, columns)`: `seq` bumps each FFT
    /// (0 if nothing has played yet), `columns` are smoothed dBFS levels on a
    /// 20 Hz…20 kHz log axis. The UI polls this at frame rate; an unchanged `seq`
    /// means no new frame. Cheap: a brief lock and a fixed-size copy.
    #[must_use]
    pub fn spectrum(&self) -> (u64, [f32; SPECTRUM_COLS]) {
        let frame = self.inner.spectrum.lock().expect("spectrum mutex");
        (frame.seq, frame.cols)
    }

    /// The latest live-loudness frame (momentary/short-term LUFS + peak dBFS), for the UI's
    /// real-time meter. The UI polls this at frame rate; `seq` tells a fresh frame from a
    /// repeat. All `f32::NEG_INFINITY` at silence / before any playback. Cheap: a brief lock.
    #[must_use]
    pub fn live_loudness(&self) -> LiveLoudnessFrame {
        *self
            .inner
            .live_loudness
            .lock()
            .expect("live loudness mutex")
    }

    /// Seed the backend's in-memory loudness cache from the app's persisted cache
    /// `(path, computed track_gain_db)` pairs for previously-untagged tracks the
    /// hybrid-ReplayGain path analyzed in a past session. Call once at startup
    /// (before the first playback). Banked so the (lazily-spawned, or later
    /// re-spawned) actor is re-seeded on spawn, and pushed to a live actor right
    /// away if one is already running. Like [`set_replay_gain`](Self::set_replay_gain),
    /// it never spawns an actor just to seed.
    pub fn seed_loudness(&self, entries: Vec<(PathBuf, TrackLoudness)>) {
        {
            // Merge (upsert by path): the after-scan reconcile reseeds the current library
            // each time, and merging keeps entries for offline / not-yet-scanned tracks
            // banked instead of dropping them, so a mid-session respawn still re-seeds the
            // whole known set.
            let mut bank = self
                .inner
                .loudness_seed
                .lock()
                .expect("loudness seed mutex");
            for (path, m) in &entries {
                bank.insert(path.clone(), *m);
            }
        }
        if let Some(actor) = self.inner.player.lock().expect("player mutex").as_ref() {
            actor.send(Command::SeedLoudness(entries));
        }
    }

    /// Seed the host's live loudness map from the app's persisted `loudness.v2.tsv`
    /// `(audio_key, metrics)` pairs, so the library loudness/DR column and the next
    /// scan's bake carry prior-session loudness immediately (keyed by the retag-stable
    /// audio key, so they land on the right track even after a move/retag). Does not
    /// spawn an actor (it is a plain map seed, not a transport call). Existing live
    /// entries (a result that already arrived this session) win over a seed.
    pub fn seed_loudness_v2(&self, entries: Vec<(u64, TrackLoudness)>) {
        let mut guard = self.inner.loudness_map.lock().expect("loudness map mutex");
        let map = Arc::make_mut(&mut guard);
        for (audio_key, m) in entries {
            if audio_key != 0 {
                map.entry(audio_key).or_insert(m);
            }
        }
    }

    /// A snapshot of the per-track loudness the player has measured this session, keyed
    /// by audio key. The device-catalog bake (#51) stamps these onto the imported tracks
    /// (matched by audio key) so the device's `.soulidx` carries loudness for
    /// normalization, without re-decoding anything over the slow USB link.
    pub fn loudness_snapshot(&self) -> Arc<HashMap<u64, TrackLoudness>> {
        Arc::clone(&self.inner.loudness_map.lock().expect("loudness map mutex"))
    }

    /// `(absolute path, audio key)` for every live local track in the current library
    /// that carries a content key, the input the app's one-time
    /// `loudness_cache.txt` → `loudness.v2.tsv` migration joins path-keyed legacy
    /// entries against. Empty when no library is open. One library lock for the batch.
    pub fn library_audio_keys(&self) -> Vec<(PathBuf, u64)> {
        let guard = self.inner.library.lock().expect("library mutex");
        let Some(lib) = guard.as_ref() else {
            return Vec::new();
        };
        lib.views()
            .iter()
            .filter_map(|v| {
                let key = lib.audio_key(v.id)?;
                if key == 0 {
                    return None;
                }
                Some((lib.path_of(v.id)?, key))
            })
            .collect()
    }

    /// Register an event handler. Called on every backend event (Tick ~8 Hz +
    /// Queue on mutation), from the pump thread. Handlers must not call back into
    /// this handle. Works before or after the actor has started.
    pub fn subscribe(&self, on_event: impl Fn(Event) + Send + 'static) {
        self.inner
            .subscribers
            .lock()
            .expect("subscribers mutex")
            .push(Box::new(on_event));
    }

    /// Fan one event out to every current subscriber, the host's own path to the
    /// same fan-out the actor's forwarder uses, for events the host originates
    /// (e.g. a rescan's [`Event::TracksMissing`] notice) rather than the
    /// playing actor. Holds only the subscribers lock, briefly.
    fn emit(&self, ev: Event) {
        fan_out(&self.inner.subscribers, ev);
    }

    /// Register a handler for background (watcher-triggered) library refreshes. The
    /// app applies the [`WatchUpdate`] on its UI thread (library + Sources list), so
    /// on-disk changes show up live. See [`start_watching`](Self::start_watching).
    pub fn on_watch_update(&self, on_update: impl Fn(WatchUpdate) + Send + 'static) {
        self.inner
            .watch_subscribers
            .lock()
            .expect("watch_subscribers mutex")
            .push(Box::new(on_update));
    }

    /// Fan a background rescan's [`WatchUpdate`] out to the watch subscribers.
    fn broadcast_watch(&self, up: WatchUpdate) {
        fan_out(&self.inner.watch_subscribers, up);
    }

    /// Register a handler for live scan progress. It fires `Some(p)` on every tick
    /// *while* a rescan runs, then exactly one terminal `None` when the rescan ends
    /// (success or error), so the UI can drive a determinate indicator and reliably
    /// retire it. Fires on the scanning thread, the app marshals onto its UI thread.
    /// The show and hide arrive on this one ordered stream, so the indicator can't be
    /// left stuck by a late tick racing a separate "done" signal.
    pub fn on_scan_progress(&self, on_progress: impl Fn(Option<ScanProgress>) + Send + 'static) {
        self.inner
            .scan_progress_subscribers
            .lock()
            .expect("scan_progress_subscribers mutex")
            .push(Box::new(on_progress));
    }

    /// Fan one scan-progress update (`Some` tick / terminal `None`) out to subscribers.
    fn broadcast_scan_progress(&self, p: Option<ScanProgress>) {
        fan_out(&self.inner.scan_progress_subscribers, p);
    }

    /// React to one debounced watcher burst, already distilled into its changed
    /// `paths` and a [`RenameHint`] (see [`distill_burst`]): scope the rescan to the
    /// roots those paths touch (a cross-root rename scopes both), defer if an
    /// organizer [`hold_rescans`](Self::hold_rescans) is up, run it, broadcast the
    /// library refresh, then emit the reconciliation notices.
    ///
    /// Split out of [`start_watching`](Self::start_watching)'s callback so the burst
    /// reaction is unit-testable without the OS watcher: a test hands it the same
    /// `(paths, hint)` the debouncer would.
    fn on_watch_burst(&self, paths: &[PathBuf], hint: &RenameHint) {
        // Re-read only the roots the burst actually touched; reuse the rest from
        // their cached bytes. If nothing maps to a root (shouldn't happen under a
        // recursive watch), fall back to a full rescan: correctness over cleverness.
        let affected = affected_roots(paths, &self.enabled_reachable_roots());
        // A `hold_rescans` guard is up (the organizer is applying a plan): do NOT
        // rescan into a half-applied move. Record the touched roots so the guard's
        // drop reconciles them in one scoped rescan (unless the organizer's own
        // reconciling rescan clears them first).
        if self.defer_watch_if_held(&affected) {
            return;
        }
        let result = if affected.is_empty() {
            self.rescan_compute()
        } else {
            self.rescan_scoped(&affected)
        };
        // Broadcast the library refresh BEFORE any notice, so the list already
        // reflects the change when a notice lands.
        if let Ok(report) = result {
            self.broadcast_watch(report.update);
            // A rename-only burst the rescan reconciled FULLY (every scanned root
            // came back with no new ghost) needs no missing/moved/found notice: the
            // files were not lost, only renamed, and the library already followed
            // them, so spamming a notice would be noise. A genuine delete (a ghost
            // remains) or any burst that was not purely renames still reports
            // normally. This is a TOAST-only calm (D6): the rescan did the real
            // identity reconciliation either way; the hint never re-keys or journals.
            let fully_matched = report.scan_events.iter().all(|e| e.missing == 0);
            if hint.rename_only && fully_matched {
                tracing::debug!(
                    pairs = ?hint.pairs,
                    "rename-only burst reconciled with no ghost; suppressing the move/missing notice"
                );
            } else {
                self.emit_scan_events(report.scan_events);
            }
            self.emit_skips(report.skipped);
        }
    }

    /// Start, or re-arm, the live filesystem watcher over the currently enabled
    /// and reachable roots. A debounced change (an album copy coalesces to one
    /// callback) triggers a background rescan; its [`WatchUpdate`] is broadcast to
    /// [`on_watch_update`](Self::on_watch_update) subscribers so the UI refreshes, and
    /// any deletions are emitted right after (so the list updates before the "N
    /// removed" warning). Idempotent: replaces any existing watcher, which is how a
    /// source add/remove re-arms it. A watcher that fails to start degrades silently
    /// (no live reindex; manual Rescan still works).
    ///
    /// The rescan is **smart**: a burst that is all noise (editor temp files, partial
    /// downloads, OS metadata) is dropped with no rescan, and an actual change
    /// re-reads only the roots it touched, the rest are reused from cache. It falls
    /// back to a full rescan whenever a change can't be attributed to a root.
    pub fn start_watching(&self) {
        let roots: Vec<PathBuf> = self.enabled_reachable_roots();
        let weak = Arc::downgrade(&self.inner);
        let mut debouncer = match new_debouncer(
            WATCH_DEBOUNCE,
            None, // tick_rate: let the debouncer pick one (1/4 of the timeout)
            move |res: DebounceEventResult| {
                let Ok(events) = res else {
                    return; // watch-backend hiccup, ignore; the next event re-triggers
                };
                let Some(inner) = weak.upgrade() else {
                    return; // the handle (and app) is gone
                };
                let handle = PlayerHandle { inner };
                // Distill the burst into its non-noise changed paths + a rename hint.
                // Both ends of a paired rename fold into `changed`, so a cross-root
                // rename scopes both roots. A pure-noise burst changes nothing, so skip
                // the rescan (and the activity-widget flicker) on editor/OS churn.
                let (changed, hint) = distill_burst(&events);
                if changed.is_empty() {
                    return;
                }
                handle.on_watch_burst(&changed, &hint);
            },
        ) {
            Ok(d) => d,
            Err(_) => return, // no watcher backend available → no live reindex
        };
        for root in &roots {
            let _ = debouncer.watch(root, RecursiveMode::Recursive);
        }
        // Install the new debouncer and take the old one OUT of the mutex, then drop it
        // AFTER the guard is released. notify-debouncer-full's `Drop` only signals its
        // debounce thread to stop (non-blocking), but a scoped rescan it kicked off may
        // still be finishing on that thread, so dropping the old one outside the
        // `watcher` lock keeps a concurrent `rearm_watcher`/`start_watching` from
        // contending with the teardown.
        let previous = self
            .inner
            .watcher
            .lock()
            .expect("watcher mutex")
            .replace(debouncer);
        drop(previous);
    }

    /// Re-arm the watcher over the current roots, but only if it is already running,
    /// called after a source-set change so a newly added folder is watched (and a
    /// removed one dropped) without the app re-requesting it.
    fn rearm_watcher(&self) {
        let active = self.inner.watcher.lock().expect("watcher mutex").is_some();
        if active {
            self.start_watching();
        }
    }

    /// Current library views (empty until a folder is opened). Stamps
    /// [`TrackView::remote_source`] for every track belonging to a retained
    /// remote source (see [`mark_remote`](Self::mark_remote)), the backend
    /// projection itself always returns `remote_source: None`.
    pub fn views(&self) -> Vec<TrackView> {
        let mut views = self
            .inner
            .library
            .lock()
            .expect("library mutex")
            .as_ref()
            .map(|l| l.views())
            .unwrap_or_default();
        self.mark_remote(&mut views);
        self.mark_loudness(&mut views);
        self.mark_metadata(&mut views);
        views
    }

    /// Current library views in a chosen browse order (Title / ArtistAlbumTrack /
    /// Album / Folder), the baked axis tables, no re-sort. Stamps
    /// [`TrackView::remote_source`] the same way [`views`](Self::views) does.
    pub fn views_by(&self, axis: BrowseAxis) -> Vec<TrackView> {
        let mut views = self
            .inner
            .library
            .lock()
            .expect("library mutex")
            .as_ref()
            .map(|l| l.views_by(axis))
            .unwrap_or_default();
        self.mark_remote(&mut views);
        self.mark_loudness(&mut views);
        self.mark_metadata(&mut views);
        views
    }

    /// Sets [`TrackView::remote_source`] on every view whose compound id belongs to a
    /// retained remote source, the shared tail of [`views`](Self::views) /
    /// [`views_by`](Self::views_by), run on every materialization. The common case has
    /// NO remotes, so it short-circuits without touching the library (the backend
    /// already emits `remote_source: None`). Otherwise it precomputes the per-source
    /// host label ONCE (at most [`MAX_SOURCES`] sources; a remote aggregate source's
    /// root is `remote:{url}#i`, set by [`RemoteLibrary::build`]) and stamps each view
    /// by its packed source index, instead of resolving a path per view. Allocation-free
    /// when there are no remotes (asserted by
    /// `mark_remote_does_not_allocate_when_there_are_no_remotes`).
    fn mark_remote(&self, views: &mut [TrackView]) {
        // Snapshot the remote servers' (url, host label), releasing the remotes lock
        // BEFORE taking the library lock below, so the two are never held together (the
        // old per-view path locked library then remotes; keeping a consistent order
        // avoids a deadlock hazard). No remotes -> nothing to stamp, and no allocation.
        let servers: Vec<(String, String)> = {
            let remotes = self.inner.remotes.lock().expect("remotes mutex");
            if remotes.is_empty() {
                return;
            }
            remotes
                .iter()
                .map(|(server, _blobs)| (server.url.clone(), remote::host_label(&server.url)))
                .collect()
        };
        let guard = self.inner.library.lock().expect("library mutex");
        let Some(lib) = guard.as_ref() else { return };
        let labels: Vec<Option<String>> = lib
            .source_counts()
            .into_iter()
            .map(|(root, _count)| {
                let root = root.to_string_lossy();
                servers
                    .iter()
                    .find(|(url, _label)| root.starts_with(&format!("remote:{url}#")))
                    .map(|(_url, label)| label.clone())
            })
            .collect();
        for view in views {
            let source = soul_audio_multicatalog::unpack(view.id).0 as usize;
            view.remote_source = labels.get(source).cloned().flatten();
        }
    }

    /// Overrides [`TrackView::loudness`] from the host's live analysis map (seeded +
    /// accumulated from `Event::TrackLoudnessAnalyzed`), keyed by the track's retag-stable
    /// audio key. This is fresher than the baked value `Library::views_by` emits, so a
    /// track analyzed this session lights up its column cell without waiting for a rebake.
    /// One library lock for the whole batch (like [`resolve_locators`](Self::resolve_locators)).
    fn mark_loudness(&self, views: &mut [TrackView]) {
        let map = self.inner.loudness_map.lock().expect("loudness map mutex");
        if map.is_empty() {
            return;
        }
        let guard = self.inner.library.lock().expect("library mutex");
        let Some(lib) = guard.as_ref() else { return };
        for view in views {
            if let Some(key) = lib.audio_key(view.id)
                && let Some(m) = map.get(&key)
            {
                view.loudness = Some(*m);
            }
        }
    }

    /// Layer the host-owned metadata overlay (accepted user edits, keyed by the
    /// retag-stable `audio_key`) over the freshly-projected views, the write-side
    /// counterpart of [`mark_loudness`](Self::mark_loudness). Each overridden field
    /// wins over the scanned value (see
    /// [`apply_overrides`](soul_player_backend::apply_overrides)); a field with no
    /// override is left as scanned. I/O-free: a single `Mutex` lock, an O(1)
    /// early-out when nothing is overridden, then a per-view `HashMap` get keyed by
    /// the view's own `audio_key` (filled by the backend projection). A `0`
    /// audio_key (no content key) is skipped so a keyless track never collides with
    /// an override on the sentinel key.
    fn mark_metadata(&self, views: &mut [TrackView]) {
        let overlay = self.inner.metadata.lock().expect("metadata mutex");
        if overlay.is_empty() {
            return;
        }
        for view in views {
            if view.audio_key != 0
                && let Some(overrides) = overlay.get(view.audio_key)
            {
                apply_overrides(view, overrides);
            }
        }
    }

    /// Raw cover art for a track id (bytes + mime), or `None`.
    pub fn art(&self, id: u32) -> Option<Cover> {
        // A streaming preview, if one is live, resolves ids first (its cover art belongs to
        // the preview's own tracks); otherwise the published library.
        let lib = self
            .inner
            .preview_library
            .lock()
            .expect("preview_library mutex")
            .clone()
            .or_else(|| self.inner.library.lock().expect("library mutex").clone())?;
        let path = lib.path_of(id)?;
        cover_bytes(&path)
    }

    /// The current sanctioned core library handle, if one is loaded. Cloned, so the
    /// caller holds a stable snapshot; it goes stale when the library is swapped
    /// (every rescan), which is why `MediaCache::rebind_library` re-fetches it.
    pub fn core_library(&self) -> Option<Arc<CoreLibrary>> {
        self.inner
            .library
            .lock()
            .expect("library mutex")
            .clone()
            .map(|l| l.core())
    }

    /// The LOCAL-only core library, for the media store (`MediaCache::rebind_library`). When a
    /// remote is connected, [`core_library`](Self::core_library) returns the local+remote AGGREGATE,
    /// in which a remote album resolves `album_id_for = Some`; core's cover `retrieve` then takes the
    /// LOCAL branch for it (`track_cover` on a `remote:{url}#i` sentinel path that fs-fails -> a
    /// blank cover) instead of the remote `fetch_cover` branch. Building the media store over a
    /// local-only library makes a remote album resolve to `None` -> the server fetch, while a local
    /// album still resolves locally. When no remote is connected the live library IS local-only, so
    /// this is just `core_library`.
    pub fn core_library_local(&self) -> Option<Arc<CoreLibrary>> {
        if self
            .inner
            .remote_library
            .lock()
            .expect("remote_library mutex")
            .is_none()
        {
            return self.core_library();
        }
        let local = self.local_source_blobs();
        let fetch: Arc<dyn MediaFetch> = Arc::new(DownloadCache {
            dir: remote_cache_dir(),
        });
        Some(
            RemoteLibrary::build(local, Vec::new(), fetch)
                .library()
                .core(),
        )
    }

    /// The parsed lyrics for track `id` (paired `.lrc`/`.txt` side file first, else the
    /// embedded lyric tag), or `None` when the track has none or no library is open.
    /// Reads a side file off disk, so the app fetches this off the UI thread (its
    /// single-slot lyrics cache, on a now-playing change), never inline in a view.
    pub fn lyrics_for(&self, id: u32) -> Option<lyrics::Lyrics> {
        // A REMOTE track's lyrics live on its server, not on disk here: fetch and
        // parse them over `/v0/track/{id}/lyrics` (this already runs off the UI
        // thread, so the network round-trip is fine). Clone and drop the
        // remote_library guard BEFORE any library lock, the same library-then-
        // remote discipline the rest of the host keeps. A fetch error (offline,
        // still-401 after refresh) yields `None`, drawn as "no lyrics", never a
        // panic; the next now-playing change retries.
        let remote_lib = self
            .inner
            .remote_library
            .lock()
            .expect("remote_library mutex")
            .clone();
        if let Some(remote_lib) = remote_lib {
            if let Some((server, server_track_id)) = remote_lib.remote_target(id) {
                return remote::fetch_lyrics(&server, server_track_id)
                    .ok()
                    .flatten()
                    .map(soul_player_backend::lyrics_dto::LyricsDto::into_lyrics);
            }
        }
        let lib = self.inner.library.lock().expect("library mutex").clone()?;
        lib.lyrics_for(id)
    }

    /// Whether track `id` has any lyrics (a paired side file or an embedded lyric tag),
    /// `false` when it has none or no library is open. Cheap and catalog-only (no disk
    /// read), so a view can gate a lyrics affordance synchronously.
    pub fn has_lyrics(&self, id: u32) -> bool {
        self.inner
            .library
            .lock()
            .expect("library mutex")
            .clone()
            .is_some_and(|lib| lib.has_lyrics(id))
    }

    /// The album's side-file listing (roles, dims, names), resolved under the library
    /// lock, so a head can list an album's scans without touching the catalog. Empty
    /// when no library is open or the album is unknown. Structure only; the bytes come
    /// from [`side_bytes`](Self::side_bytes). Works for a remote album too: its side
    /// table is baked into the index the client already holds.
    pub fn album_side_views(&self, album: AlbumUidRef) -> Vec<SideView> {
        let Some(lib) = self.inner.library.lock().expect("library mutex").clone() else {
            return Vec::new();
        };
        let Some(album_id) = self.resolve_album_id(&lib, album) else {
            return Vec::new();
        };
        lib.album_side_views(album_id)
    }

    /// The side-file index that is this album's DISPLAYED cover, when that cover is an
    /// external side-file image (not an embedded picture) also listed in the album's
    /// side files. `None` when the cover is embedded, absent, not a listed side file, or
    /// the album is REMOTE (its cover + side files come from the server, nothing on disk
    /// to match). Lets the Scans gallery drop the one image the album header already
    /// shows, so a side-file cover is not seen twice.
    pub fn album_cover_side_index(&self, album: AlbumUidRef) -> Option<u32> {
        // A remote album serves both its header cover and its side files from the
        // server; there is no local on-disk file to match, so nothing is dropped.
        if self.remote_server_for(album).ok().flatten().is_some() {
            return None;
        }
        let lib = self.inner.library.lock().expect("library mutex").clone()?;
        let album_id = self.resolve_album_id(&lib, album)?;
        lib.album_cover_side_index(album_id)
    }

    /// The volatile catalog album id (`AlbumId`, a `u32` alias) for `album`'s stable
    /// `(source_uid, album_uid)` in `lib`'s current bake, or `None` if no album
    /// matches (an unknown ref, or a ref into a source that has since dropped out).
    /// Shared by [`album_side_views`](Self::album_side_views) and the local arm of
    /// [`side_bytes`](Self::side_bytes), which both address a side file by album id.
    fn resolve_album_id(&self, lib: &Library, album: AlbumUidRef) -> Option<u32> {
        lib.album_entries()
            .into_iter()
            .find(|e| e.source_uid == album.source_uid && e.album_uid == album.album_uid)
            .map(|e| e.album_id)
    }

    /// The remote server backing `album`, or `None` when `album` is LOCAL (or no
    /// remotes are active). Maps the album to its aggregate source index (via
    /// `album_entries`) and reads that source's resolver from the live
    /// [`RemoteLibrary`]. `Err` only when remotes are active but no album matches
    /// the ref (so the caller surfaces it rather than silently falling through to
    /// the local reader, which would then fail the same way).
    fn remote_server_for(&self, album: AlbumUidRef) -> anyhow::Result<Option<Arc<RemoteServer>>> {
        // Clone-and-drop the remote_library guard BEFORE locking `library`, so the
        // two are never held together (the same library-then-remote discipline
        // `set_remote_library` keeps). No remotes active -> every album is local.
        let Some(remote_lib) = self
            .inner
            .remote_library
            .lock()
            .expect("remote_library mutex")
            .clone()
        else {
            return Ok(None);
        };
        let lib = self
            .inner
            .library
            .lock()
            .expect("library mutex")
            .clone()
            .ok_or_else(|| anyhow::anyhow!("no library loaded"))?;
        let source = lib
            .album_entries()
            .into_iter()
            .find(|e| e.source_uid == album.source_uid && e.album_uid == album.album_uid)
            .map(|e| e.source)
            .ok_or_else(|| anyhow::anyhow!("unknown album {album:?}"))?;
        Ok(remote_lib.server_for_source(source))
    }

    /// Run `f` (a remote side/thumb fetch); on ANY error refetch that server's
    /// `/v0/index` once, rebuild the aggregate, and retry `f` EXACTLY once. A
    /// non-2xx from the server (a `409` index-version skew, or a `404` for a side
    /// index `n` that shifted when the server rebaked) collapses to an `Err` that
    /// is indistinguishable here, so the one-shot refetch+retry covers both. A
    /// still-`Err` second attempt surfaces to the caller, which draws the
    /// broken-image placeholder, never an infinite loop, never a wrong image (an
    /// `Err` yields no bytes).
    ///
    /// What this recovers, precisely: the retry re-invokes the SAME captured `f` with
    /// the SAME side index `n` (it does NOT re-resolve `n` from the just-refreshed
    /// model), so it recovers a TRANSIENT error or a still-missing side (both `Err` ->
    /// placeholder), NOT a content-shifted index where the server now serves a different
    /// image at the same `n`.
    ///
    /// KNOWN GAP, revisit when a server-rescan feature lands: this is ERROR-DRIVEN only.
    /// The client's `fetch_side`/`fetch_thumb` send NO `X-Soul-Index-Version` header, and
    /// today the server's index version is dormant at `1` (nothing triggers a server
    /// rescan yet), so no skew ever occurs in practice. Once a rescan CAN bump the server
    /// index, a silent rebake would return `200` with DIFFERENT bytes at the same `n`
    /// (not a `409`), which this retry cannot detect, since an `Ok` never triggers a refetch.
    /// Closing it then means: (1) send the client's baked version on both fetchers so the
    /// server answers `409` on skew, and (2) on that `409`, re-resolve `n` from the
    /// refreshed model before retrying, not just re-run the captured `f`.
    fn with_index_skew_retry<T>(
        &self,
        server: &Arc<RemoteServer>,
        f: impl Fn() -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        match f() {
            Ok(value) => Ok(value),
            Err(_first) => {
                // Best-effort: a refetch failure (server briefly offline) must not
                // swallow the retry; the retry re-reads the freshest state we have.
                let _ = self.refetch_remote_index(server);
                f()
            }
        }
    }

    /// Refetch one remote server's `/v0/index`, swap its cached blobs in place, and
    /// rebuild the aggregate, so a subsequent fetch addresses the server's CURRENT
    /// side-file table. A no-op (beyond the rebuild) if `server` is not a retained
    /// remote. Errors only if the index fetch itself fails.
    fn refetch_remote_index(&self, server: &Arc<RemoteServer>) -> anyhow::Result<()> {
        let blobs = remote::fetch_index(server)?;
        {
            let mut remotes = self.inner.remotes.lock().expect("remotes mutex");
            for (existing, existing_blobs) in remotes.iter_mut() {
                if existing.url == server.url {
                    *existing_blobs = blobs;
                    break;
                }
            }
        }
        self.rebuild_remote_library();
        Ok(())
    }

    /// Full-size bytes of side file `index` of `album`, read off the UI thread (call
    /// from a decode worker, never a view). A LOCAL album reads the guarded, under-root
    /// on-disk path (the [`MAX_SIDE_BYTES`] cap is enforced on the index-recorded size
    /// before any read, so an out-of-range, escaping, or oversized side file is a clean
    /// `Err`). A REMOTE album pulls the original bytes from its server's `/v0/side`
    /// endpoint, with a one-shot index-skew refetch+retry
    /// ([`with_index_skew_retry`](Self::with_index_skew_retry)).
    pub fn side_bytes(&self, album: AlbumUidRef, index: u32) -> anyhow::Result<SideBytes> {
        use anyhow::{Context, anyhow, bail};
        if let Some(server) = self.remote_server_for(album)? {
            let bytes = self.with_index_skew_retry(&server, || {
                remote::fetch_side(&server, album.source_uid, album.album_uid, index)
            })?;
            return Ok(SideBytes {
                // `/v0/side` returns the original bytes; sniff the mime so the decode
                // worker can pick the right built-in decoder.
                mime: mime_from_bytes(&bytes).unwrap_or_else(|| "application/octet-stream".into()),
                bytes,
                content_key: 0,
                index_version: 0,
            });
        }
        let lib = self
            .inner
            .library
            .lock()
            .expect("library mutex")
            .clone()
            .ok_or_else(|| anyhow!("no library loaded"))?;
        let album_id = self
            .resolve_album_id(&lib, album)
            .ok_or_else(|| anyhow!("unknown album {album:?}"))?;
        match lib.side_file_at(album_id, index) {
            soul_player_backend::library::SideLookup::Found(loc) => {
                if loc.size > MAX_SIDE_BYTES {
                    bail!("side file {index} too large: {} bytes", loc.size);
                }
                let bytes = std::fs::read(&loc.path)
                    .with_context(|| format!("reading side file {}", loc.path.display()))?;
                Ok(SideBytes {
                    mime: loc.content_type.to_string(),
                    bytes,
                    content_key: loc.content_key,
                    index_version: 0, // local reads carry no server index version
                })
            }
            soul_player_backend::library::SideLookup::Unknown => {
                bail!("side file {index} not found for {album:?}")
            }
            soul_player_backend::library::SideLookup::Escape => {
                bail!("side file {index} path escapes the source root")
            }
        }
    }

    /// A server-rendered JPEG thumbnail of side `index` of a REMOTE `album`, at about
    /// `px` pixels (the server snaps to `{128,256,512,1024}`), for the grid's Thumb
    /// tier: far less bandwidth than the original, and already a built-in format Rune's
    /// pool decodes. Remote-only, a local album has no server to render it, so this is
    /// an `Err` (the decode worker falls back to [`side_bytes`](Self::side_bytes) + a
    /// local decode). Same one-shot index-skew refetch+retry as `side_bytes`.
    pub fn side_thumb(&self, album: AlbumUidRef, index: u32, px: u32) -> anyhow::Result<SideBytes> {
        let server = self
            .remote_server_for(album)?
            .ok_or_else(|| anyhow::anyhow!("side_thumb is remote-only"))?;
        let bytes = self.with_index_skew_retry(&server, || {
            remote::fetch_thumb(
                &server,
                album.source_uid,
                album.album_uid,
                remote::ThumbSlot::Side(index),
                px,
            )
        })?;
        Ok(SideBytes {
            mime: "image/jpeg".into(),
            bytes,
            content_key: 0,
            index_version: 0,
        })
    }

    /// A server-rendered JPEG thumbnail of REMOTE `album`'s chosen COVER, at about `px`
    /// pixels (snapped server-side to `{128,256,512,1024}`), for the album grid's Thumb
    /// tier: the server renders the cover far cheaper than downloading a track to extract
    /// its embedded picture, and it is already a built-in format Rune's pool decodes.
    /// Remote-only: a LOCAL album's cover comes from [`art`](Self::art) / a folder image,
    /// not a server, so this is an `Err` (the album card then falls back to the embedded /
    /// generated cover). Same one-shot index-skew refetch+retry as [`side_thumb`](Self::side_thumb).
    pub fn cover_thumb(&self, album: AlbumUidRef, px: u32) -> anyhow::Result<SideBytes> {
        let server = self
            .remote_server_for(album)?
            .ok_or_else(|| anyhow::anyhow!("cover_thumb is remote-only"))?;
        let bytes = self.with_index_skew_retry(&server, || {
            remote::fetch_thumb(
                &server,
                album.source_uid,
                album.album_uid,
                remote::ThumbSlot::Cover,
                px,
            )
        })?;
        Ok(SideBytes {
            mime: "image/jpeg".into(),
            bytes,
            content_key: 0,
            index_version: 0,
        })
    }

    /// A durable [`TrackLocator`] for track `id`, or `None` if no library is
    /// open yet or the id doesn't resolve. Delegates to
    /// [`Library::locator_of`]; playlists store this instead of the volatile
    /// id.
    pub fn locator_of(&self, id: u32) -> Option<TrackLocator> {
        let lib = self.inner.library.lock().expect("library mutex").clone()?;
        lib.locator_of(id)
    }

    /// The stable `(source_uid, uid)` [`TrackRef`] for track `id`, or `None` (no
    /// library open, an id that doesn't resolve, or an ephemeral source that mints
    /// no uids). A playlist entry captures this at add time so it survives rescans
    /// and moves; [`resolve_playlist`](Self::resolve_playlist) resolves by it first.
    pub fn persistent_ref(&self, id: u32) -> Option<TrackRef> {
        let lib = self.inner.library.lock().expect("library mutex").clone()?;
        lib.persistent_ref(id)
    }

    /// The current (volatile) track id for a stable [`TrackRef`], or `None` (no
    /// library open, or a ref that no longer resolves, e.g. the track was removed
    /// or now sits on a different source). The inverse of
    /// [`persistent_ref`](Self::persistent_ref); listening history stores refs and
    /// resolves them back to current ids through this at read time.
    pub fn resolve_persistent(&self, r: TrackRef) -> Option<u32> {
        let lib = self.inner.library.lock().expect("library mutex").clone()?;
        lib.resolve_persistent(r)
    }

    /// The stable [`TrackRef`] for the local file at `path`, or `None` (no library
    /// open, the path isn't a live track, or an ephemeral source that mints no
    /// uids). Resolves the path through the same locator key the catalog bakes
    /// (separator- and case-insensitive), then reads its persistent ref. The
    /// organizer uses it to capture a moved file's source identity before the move
    /// and to look up its destination identity after the rescan.
    pub fn persistent_ref_of_path(&self, path: &Path) -> Option<TrackRef> {
        let loc = TrackLocator::Local {
            path: path.to_string_lossy().replace('\\', "/"),
        };
        let id = self
            .resolve_locators(std::slice::from_ref(&loc))
            .into_iter()
            .next()
            .flatten()?;
        self.persistent_ref(id)
    }

    /// The retag-stable audio content key for track `id`, or `None` (no library
    /// open, or unknown). A playlist entry stores this (as [`HexU64`]) so a moved
    /// or re-rooted file still matches by content after its locator goes stale.
    pub fn audio_key(&self, id: u32) -> Option<u64> {
        let lib = self.inner.library.lock().expect("library mutex").clone()?;
        lib.audio_key(id)
    }

    /// Track `id`'s MusicBrainz recording id (lower-case hyphenated text), or
    /// `None` (no library open, or the file carries none). A playlist entry stores
    /// it as the last-resort content match after the ref, locator and audio key.
    pub fn mbid(&self, id: u32) -> Option<String> {
        let lib = self.inner.library.lock().expect("library mutex").clone()?;
        lib.mbid(id)
    }

    /// Durable album identities ([`album_identity_key`]) for `(representative
    /// track id, album title)` pairs, one per pair and in order, resolved against
    /// the open library (local or remote aggregate) under one lock. A pair whose
    /// id has no locator (no library open, or a stale id), or whose track in the
    /// open library carries another album title (the caller's id came from a
    /// library snapshot the host has since replaced), gets
    /// [`unlocated_album_identity_key`] for its title, never another album's
    /// identity.
    pub fn album_identities(&self, reps: &[(u32, &str)]) -> Vec<String> {
        let lib = self.inner.library.lock().expect("library mutex").clone();
        let locs = lib.map(|l| l.album_locators(reps)).unwrap_or_default();
        reps.iter()
            .enumerate()
            .map(
                |(i, &(_, title))| match locs.get(i).and_then(Option::as_ref) {
                    Some(loc) => album_identity_key(loc, title),
                    None => unlocated_album_identity_key(title),
                },
            )
            .collect()
    }

    /// Resolve durable locators back to current track ids against whatever
    /// library is open. Delegates to [`Library::resolve_locators`]; `None`
    /// for each entry (no library open, or that locator doesn't resolve)
    /// rather than erroring.
    pub fn resolve_locators(&self, locs: &[TrackLocator]) -> Vec<Option<u32>> {
        let lib = self.inner.library.lock().expect("library mutex").clone();
        match lib {
            Some(lib) => lib.resolve_locators(locs),
            None => vec![None; locs.len()],
        }
    }

    /// Hold off every **watcher-triggered** library rescan for the lifetime of the
    /// returned [`RescanHold`] guard, so a bulk filesystem operation (the organizer
    /// applying a plan) is never observed half-done: a scan racing the moves would
    /// see files gone from their old path but not yet at the new one and churn uids
    /// into ghosts. Changes the live watcher sees meanwhile are collected and
    /// reconciled in one scoped rescan when the guard drops (unless the caller ran
    /// its own reconciling rescan first, which clears them). Direct rescans the
    /// caller makes (`rescan_sources`, `add_folder`) are **not** held, only the
    /// watcher's background ones. `roots` is the set the operation will touch.
    pub fn hold_rescans(&self, roots: &[PathBuf]) -> RescanHold {
        *self.inner.rescan_hold.lock().expect("rescan_hold mutex") = Some(RescanHoldState {
            roots: roots.to_vec(),
            dirty: std::collections::HashSet::new(),
        });
        RescanHold {
            handle: self.clone(),
        }
    }

    /// If a [`hold_rescans`](Self::hold_rescans) guard is active, record that
    /// `affected` changed (so the guard's drop reconciles them) and return `true`
    /// to tell the watcher to skip its rescan; `false` (not held) lets the watcher
    /// proceed. An empty `affected` (a full-rescan fallback the watcher could not
    /// attribute to a root) marks every held root dirty.
    fn defer_watch_if_held(&self, affected: &std::collections::HashSet<PathBuf>) -> bool {
        let mut guard = self.inner.rescan_hold.lock().expect("rescan_hold mutex");
        match guard.as_mut() {
            Some(state) => {
                if affected.is_empty() {
                    state.dirty.extend(state.roots.iter().cloned());
                } else {
                    state.dirty.extend(affected.iter().cloned());
                }
                true
            }
            None => false,
        }
    }

    /// Forget specific ghosts (vanished tracks) in `root`'s scan cache for good,
    /// returning how many were dropped. The Missing files view calls it when the
    /// user confirms "Forget…"; the organizer calls it after a cross-root move to
    /// auto-purge **exactly** the source-root ghosts left by the files it moved
    /// away (their uid now lives under the destination); no other ghost is ever
    /// touched. Purges the warm in-memory cache, then persists the shrunken
    /// identity **durably** under the same discipline as
    /// [`relink_ghost`](Self::relink_ghost): a failed write rolls the cache back to
    /// the pre-purge clone and returns [`RelinkFailure::NotSaved`], so a user who
    /// confirmed a Forget never sees the row silently reappear next scan with no
    /// signal. A `root` with no cache, or no matching ghost, is `Ok(0)`.
    ///
    /// # Errors
    /// [`RelinkFailure::NotSaved`] when the shrunken identity cannot be persisted
    /// (the purge is rolled back; the on-disk state is unchanged).
    pub fn purge_ghosts(&self, root: &Path, uids: &[u32]) -> Result<usize, RelinkFailure> {
        // The store owns the forget: it mutates the retained cache, persists the
        // shrunken identity, and rolls back (cache unchanged) on a persist failure.
        let persister = self.persister();
        match self
            .inner
            .store
            .lock()
            .expect("store mutex")
            .purge_ghosts(root, uids, &*persister)
        {
            Ok(n) => Ok(n),
            // Host contract: forgetting from a root the store does not know is a no-op,
            // not an error (the list the head holds can name a de-configured root).
            Err(StoreWriteError::UnknownRoot(_)) => Ok(0),
            Err(StoreWriteError::NotSaved(e)) => Err(RelinkFailure::NotSaved(e)),
            Err(other) => Err(map_store_err(other)),
        }
    }

    /// Every vanished track across all scanned sources, as [`GhostView`]s (the
    /// snapshot a head renders in Missing files): each root's
    /// [`ScanCache::ghosts`] flattened with the root + its `source_uid` attached,
    /// sorted by `(root, uid)` for a stable list. Reads the warm in-memory caches,
    /// so a relink/purge is reflected on the next call without a rescan. Empty when
    /// no source has a ghost.
    #[must_use]
    pub fn ghosts(&self) -> Vec<GhostView> {
        let mut out: Vec<GhostView> = self
            .inner
            .store
            .lock()
            .expect("store mutex")
            .ghosts()
            .into_iter()
            .map(|g| GhostView {
                root: g.root,
                source_uid: g.source_uid,
                uid: g.ghost.uid,
                album_uid: g.ghost.album_uid,
                title: g.ghost.title,
                artist: g.ghost.artist,
                album: g.ghost.album,
                last_path: g.ghost.path,
                missing_since_s: g.ghost.missing_since_s,
                reason: g.ghost.reason,
            })
            .collect();
        out.sort_by(|a, b| a.root.cmp(&b.root).then(a.uid.cmp(&b.uid)));
        out
    }

    /// Give the live file at `path` the identity of ghost `uid` in `root` (the user
    /// says a missing track is really this file, after relocating / re-encoding it),
    /// then rebake and publish so the file is live under the ghost's uid and every
    /// playlist / cover keyed on it resolves again.
    ///
    /// The file must be a live, whole-file track **inside** `root`: a path outside
    /// the root is refused ([`RelinkFailure::OutsideRoot`]); a path the cache has
    /// not seen yet (a copy the watcher has not picked up) triggers one scoped
    /// rescan of the root first so core has a live track to relink against. The
    /// edited identity is persisted **before** its bake is published; a failed
    /// write rolls the cache back and returns [`RelinkFailure::NotSaved`], so the
    /// in-memory and on-disk state never diverge. The rebake re-reads no tags (the
    /// file is already scanned) and the purged ghost's uid, like a purged one, is
    /// never reissued.
    ///
    /// # Errors
    /// See [`RelinkFailure`]; nothing is published on any error.
    pub fn relink_ghost(
        &self,
        root: &Path,
        uid: u32,
        path: &Path,
    ) -> Result<RelinkOutcome, RelinkFailure> {
        // The chosen file must belong to the same source as the ghost.
        if !path_is_under(path, root) {
            return Err(RelinkFailure::OutsideRoot(path.to_path_buf()));
        }
        let persister = self.persister();
        // The store owns the cache edit + persist-before-publish + rebake: it mutates
        // the retained cache, persists the edited identity (rolling back on failure),
        // rebakes just this source, and rebuilds the published snapshot.
        let do_relink = |p: &Arc<dyn ScanStatePersister>| {
            self.inner
                .store
                .lock()
                .expect("store mutex")
                .relink(root, uid, path, &**p)
        };
        let out = match do_relink(&persister) {
            Ok(o) => o,
            Err(StoreWriteError::UnknownRoot(_)) => {
                return Err(RelinkFailure::UnknownRoot(root.to_path_buf()));
            }
            // A file the store has not seen yet (never scanned) is scanned in once so
            // there is a live track to relink against, then retried; a file already
            // present took the `Ok` arm above and never reaches here.
            Err(StoreWriteError::UnknownPath(_)) if path.is_file() => {
                let mut one = std::collections::HashSet::new();
                one.insert(root.to_path_buf());
                self.rescan_scoped(&one)
                    .map_err(|_| RelinkFailure::UnknownPath(path.to_path_buf()))?;
                do_relink(&persister).map_err(map_store_err)?
            }
            Err(e) => return Err(map_store_err(e)),
        };
        // Publish the store's rebuilt snapshot (the relinked file is now live under
        // the ghost's uid) and broadcast the refresh so the UI reflects it.
        let lib = Arc::new(Library::from_core(out.snapshot.clone()));
        self.set_library(lib);
        // `set_library` cleared the remote-aware aggregate (its compound ids no
        // longer match the fresh local snapshot); rebuild it from the fresh local
        // bytes plus every retained remote, exactly as `rescan_build` does, so a
        // relink while a remote is connected keeps the remote tracks in the
        // published library instead of dropping them until the next rescan.
        if !self.inner.remotes.lock().expect("remotes mutex").is_empty() {
            self.rebuild_remote_library();
        }
        self.broadcast_watch(WatchUpdate {
            views: self.views(),
            sources: self.sources(),
            remap: self
                .inner
                .last_remap
                .lock()
                .expect("last_remap mutex")
                .clone(),
        });
        Ok(RelinkOutcome {
            uid: out.uid,
            displaced: out.displaced,
        })
    }

    /// Resolve a playlist's `entries` into the shared [`ResolvedPlaylist`] view-model
    /// (per-entry availability, the available play context + its index map, and the
    /// total duration) against whatever library is open. Delegates to
    /// [`Library::resolve_playlist`], building the locator index once; an empty
    /// resolution when no library is open yet. The UI memoizes the result so the
    /// detail page never resolves per frame.
    pub fn resolve_playlist(&self, entries: &[PlaylistEntry]) -> ResolvedPlaylist {
        match self.inner.library.lock().expect("library mutex").clone() {
            Some(lib) => lib.resolve_playlist(entries),
            // No library open yet: resolve against an empty catalog, so every entry
            // reads as unavailable but the result still has one slot per entry (the
            // detail page indexes it by entry position).
            None => {
                ResolvedPlaylist::resolve(entries, std::iter::empty::<(&str, u32, Option<f64>)>())
            }
        }
    }

    /// Fire one transport/queue command (fire-and-forget). No-op until a folder
    /// has been opened (the actor needs a library to start).
    pub fn send(&self, cmd: Command) {
        // Mark a user-initiated start-playback command before any dispatch below, so
        // the signal is set the same way whether this handle is recording (tests) or
        // driving a live actor. See `user_start` on `Inner` and `take_user_start`.
        if matches!(
            cmd,
            Command::Play
                | Command::TogglePlay
                | Command::PlayContext { .. }
                | Command::PlayShuffled { .. }
                | Command::Next
                | Command::Prev
                | Command::PlayNext(_)
                | Command::PlayUpcoming(_)
                | Command::Goto(_)
        ) {
            self.inner
                .user_start
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        // Test-support: a recording handle captures the command instead of driving
        // a live actor, so a head's command wiring can be asserted without a
        // backend. A no-op for every real handle (recorder is `None`).
        if let Some(rec) = self.inner.recorder.lock().expect("recorder mutex").as_mut() {
            rec.push(cmd);
            return;
        }
        self.ensure_actor();
        if let Some(actor) = self.inner.player.lock().expect("player mutex").as_ref() {
            actor.send(cmd);
        }
    }

    /// Whether a user-initiated start-playback command has been sent since the last
    /// call (then clears the flag). The rune history recorder reads this on a track
    /// change to mark a play as user-chosen vs a gapless auto-advance (which sends
    /// no command, so the flag stays false).
    pub fn take_user_start(&self) -> bool {
        self.inner
            .user_start
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    /// Translate a set of `TrackId`s the UI still holds (now-playing, selection,
    /// routes) across the most recent library swap, through its [`IdRemap`]. Returns
    /// the `old -> new` id for each input that still resolves to a live track;
    /// inputs that are unchanged, that mapped to a ghost, or that predate any swap
    /// are omitted (the caller keeps whatever it had). Taken under a single lock, so
    /// translating a whole held set is one critical section. The same remap rides on
    /// the swap's [`WatchUpdate::remap`] for a caller that needs ghost-vs-unchanged
    /// precision (a `None` there means the track is gone).
    #[must_use]
    pub fn remap_ids(&self, ids: &[u32]) -> HashMap<u32, u32> {
        let guard = self.inner.last_remap.lock().expect("last_remap mutex");
        let Some(remap) = guard.as_ref() else {
            return HashMap::new();
        };
        ids.iter()
            .filter_map(|&id| remap.get(id).filter(|&new| new != id).map(|new| (id, new)))
            .collect()
    }

    /// If `SOUL_AUDIO_PLAYER_FOLDER` is set, load it as the watched source set, the
    /// shared launch harness for both heads. Uses `set_folders`, not
    /// `open_folder`, so the library populates WITHOUT autoplaying (an app
    /// shouldn't start playing on its own at launch); `open_folder` keeps its
    /// play-from-0 for callers that want it.
    pub fn autoload_from_env(&self) -> anyhow::Result<()> {
        if let Some(dir) = std::env::var_os("SOUL_AUDIO_PLAYER_FOLDER") {
            self.set_folders(&[PathBuf::from(dir)])?;
        }
        Ok(())
    }

    /// Swap the library the actor resolves ids against (and cache it app-side).
    /// Locks library then player, never both at once, to avoid a lock-order
    /// inversion with `ensure_actor` (which snapshots library before locking
    /// player).
    ///
    /// Also drops any active [`remote_library`](Inner::remote_library): a
    /// plain library swap (a local rescan, `open_folder`, …) hands back a
    /// fresh `Library` whose source layout the old remote aggregate's
    /// compound ids no longer match, keeping it would resolve remote ids
    /// against the wrong source. [`add_remote_source`](Self::add_remote_source)
    /// rebuilds the remote aggregate from this fresh library's generation of
    /// local bytes, so remote sources survive an explicit re-add, just not a
    /// bare rescan yet (v0, see
    /// [`add_remote_source_with_tokens`](Self::add_remote_source_with_tokens)'s
    /// doc comment).
    fn set_library(&self, lib: Arc<Library>) {
        // Capture the generation being replaced so a swap can be remapped: every
        // volatile `TrackId` the old library minted maps, through its stable
        // `TrackRef`, to the new library's id for the same song (see [`IdRemap`]).
        let prev = {
            let mut guard = self.inner.library.lock().expect("library mutex");
            guard.replace(Arc::clone(&lib))
        };
        // Point the host-owned overlay at the newly-published library's first-root
        // `.soul/metadata/`. The overlay is host-owned (not inside the swapped
        // `Library`), so it is never lost on a swap; reloading from disk here lets
        // its persisted edits survive the swap and tracks a root change, and is
        // loss-free because every write persists synchronously before it returns.
        self.reload_metadata_overlay(&lib);
        *self
            .inner
            .remote_library
            .lock()
            .expect("remote_library mutex") = None;
        if let Some(actor) = self.inner.player.lock().expect("player mutex").as_ref() {
            let ts: Arc<dyn TrackSource> = lib.clone();
            actor.set_library(ts);
        }
        // Build the remap for this swap and store it for `remap_ids` / the WatchUpdate.
        // There is nothing to remap on the very first load (no `prev`).
        let remap = prev.map(|prev| IdRemap::new(prev, Arc::clone(&lib)));
        // Rewrite the live play queue / now-playing / preloads through it, but only
        // when there is actually a queue to fix: a running actor (real playback) or a
        // recording test handle. Sending it otherwise would spin up the actor just to
        // remap an empty queue.
        if let Some(remap) = remap.clone() {
            let has_queue = self.inner.player.lock().expect("player mutex").is_some()
                || self
                    .inner
                    .recorder
                    .lock()
                    .expect("recorder mutex")
                    .is_some();
            if has_queue {
                self.send(Command::RemapIds(remap));
            }
        }
        *self.inner.last_remap.lock().expect("last_remap mutex") = remap;
    }

    /// Reload the host-owned metadata overlay from `lib`'s first-root
    /// `.soul/metadata/` (an empty, dirless store when the library has no root), so
    /// the overlay tracks the published library's root. Mirrors the old
    /// backend-side `Library::load_overlay`, now that the overlay is host-owned.
    /// Called on every [`set_library`](Self::set_library); loss-free because a
    /// write persists to the same sidecar synchronously.
    fn reload_metadata_overlay(&self, lib: &Library) {
        let store = match lib.roots().first() {
            Some(root) => OverlayStore::load(&root.join(".soul").join("metadata")),
            None => OverlayStore::default(),
        };
        *self.inner.metadata.lock().expect("metadata mutex") = store;
    }

    /// Apply a batch of accepted metadata edits (`TrackEdit`s, each keyed by the
    /// retag-stable `audio_key`) to `dest`:
    ///
    /// - [`MetaDest::Overlay`]: layer the edits over the scanned values in the
    ///   host-owned, reversible overlay (persisted to `.soul/metadata/`). The next
    ///   [`views_by`](Self::views_by) reflects them with NO library rebuild; the
    ///   audio files are untouched. The returned report never carries a per-track
    ///   failure (one in-memory mutate + one atomic sidecar write).
    /// - [`MetaDest::Embed`]: stamp the edits straight into the audio files via the
    ///   verified [`EmbedWriter`] (keeping a `.bak` of each original), then rescan
    ///   the affected source roots so the fresh on-disk tags replace the stale
    ///   projection. Per-file rejections ride in [`WriteReport::failed`].
    /// - [`MetaDest::Both`]: overlay first, then embed + rescan; the embed report
    ///   is returned (it carries any per-file failures; the overlay half always
    ///   succeeds).
    ///
    /// An `Err` means the batch could not be persisted at all (an I/O failure on
    /// the overlay sidecar), not a per-track rejection.
    pub fn apply_metadata_edits(
        &self,
        edits: &[TrackEdit],
        dest: MetaDest,
        keep_backup: bool,
    ) -> std::io::Result<WriteReport> {
        self.apply_metadata_edits_cancellable(
            edits,
            dest,
            keep_backup,
            &std::sync::atomic::AtomicBool::new(false),
        )
    }

    /// Like [`apply_metadata_edits`](Self::apply_metadata_edits) but `cancel` can
    /// stop an in-flight embed batch between files (the overlay is a single atomic
    /// write and ignores it). Files already embedded stay written; the report
    /// counts them, and the next rescan picks them up.
    pub fn apply_metadata_edits_cancellable(
        &self,
        edits: &[TrackEdit],
        dest: MetaDest,
        keep_backup: bool,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> std::io::Result<WriteReport> {
        match dest {
            MetaDest::Overlay => self.apply_overlay_edits(edits),
            MetaDest::Embed => self.apply_embed_edits(edits, keep_backup, cancel),
            MetaDest::Both => {
                let overlay = self.apply_overlay_edits(edits)?;
                let mut report = self.apply_embed_edits(edits, keep_backup, cancel)?;
                // The overlay (reversible) applied every edit even when the embed half
                // fails for some files (a remote track, a locked file): report the
                // overlay's count so "N updated" reflects what the view now shows, and
                // keep the embed failures so the files can be retried.
                report.applied = overlay.applied;
                Ok(report)
            }
        }
    }

    /// Apply `edits` to the host-owned overlay, persisting the sidecar (the overlay
    /// owns its own atomic write). The next [`views_by`](Self::views_by) reflects
    /// them straight away, no library rebuild. See
    /// [`apply_metadata_edits`](Self::apply_metadata_edits).
    fn apply_overlay_edits(&self, edits: &[TrackEdit]) -> std::io::Result<WriteReport> {
        let mut overlay = self.inner.metadata.lock().expect("metadata mutex");
        overlay.apply(edits)
    }

    /// Remove the ENTIRE reversible overlay, reverting every overridden track to its
    /// scanned value, and rewrite the (now empty) sidecar. The next
    /// [`views_by`](Self::views_by) reflects it with no library rebuild. Returns the
    /// number of tracks that had overrides (`0` = nothing to remove). Does NOT touch
    /// embedded tags (those live in the files, with their `.bak`).
    pub fn clear_metadata_overlay(&self) -> std::io::Result<usize> {
        self.inner.metadata.lock().expect("metadata mutex").clear()
    }

    /// Whether the reversible metadata overlay holds any overrides, so the UI can
    /// offer "Remove overlay" only when there is one to remove.
    #[must_use]
    pub fn metadata_overlay_is_empty(&self) -> bool {
        self.inner
            .metadata
            .lock()
            .expect("metadata mutex")
            .is_empty()
    }

    /// Stamp `edits` into their files via the verified [`EmbedWriter`], then rescan
    /// the affected roots so the new embedded tags are re-read. See
    /// [`apply_metadata_edits`](Self::apply_metadata_edits).
    fn apply_embed_edits(
        &self,
        edits: &[TrackEdit],
        keep_backup: bool,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> std::io::Result<WriteReport> {
        // The edits arrive with EMPTY paths: the overlay keys purely on audio_key, so
        // the app leaves `path` unset and the host resolves the real file here. Without
        // this, every embed write failed `guard_target("")` and nothing was ever
        // written. Resolve each edit's path from the catalog's audio_key->path map; a
        // key with no local path (e.g. a remote track) keeps an empty path and is
        // reported as failed by the writer rather than silently skipped.
        let by_key: std::collections::HashMap<u64, PathBuf> = self
            .library_audio_keys()
            .into_iter()
            .map(|(p, k)| (k, p))
            .collect();
        let resolved: Vec<TrackEdit> = edits
            .iter()
            .map(|e| TrackEdit {
                audio_key: e.audio_key,
                path: by_key.get(&e.audio_key).cloned().unwrap_or_default(),
                fields: e.fields.clone(),
            })
            .collect();
        // A destructive write to the user's files optionally keeps a `.bak` of each
        // original (the write is otherwise irreversible, unlike the overlay); the
        // caller chooses via the apply flow's keep-backup toggle. `cancel` stops the
        // batch between files (those already written stay, undoable via their .bak).
        let report = EmbedWriter {
            make_backup: keep_backup,
        }
        .apply_cancellable(&resolved, cancel)?;
        // Re-read the touched roots so the projection picks up the fresh on-disk
        // tags; the overlay (if any) still layers over them, keyed by audio_key,
        // which a metadata-only retag leaves unchanged.
        let paths: Vec<PathBuf> = resolved.iter().map(|e| e.path.clone()).collect();
        self.rescan_after_embed(&paths);
        Ok(report)
    }

    /// Re-read the source roots the just-embedded `paths` live under so the fresh
    /// on-disk tags replace the stale projection, reusing the scoped-rescan/watch
    /// path (every unaffected root is reused from its cached bytes). Scoped to the
    /// affected roots; a path under no configured source triggers nothing (there is
    /// no source to refresh, and a bare full rescan with no configured sources would
    /// wrongly publish an empty library). Respects an active
    /// [`hold_rescans`](Self::hold_rescans) by deferring, exactly like the watcher.
    fn rescan_after_embed(&self, paths: &[PathBuf]) {
        let affected = affected_roots(paths, &self.enabled_reachable_roots());
        if affected.is_empty() {
            return;
        }
        if self.defer_watch_if_held(&affected) {
            return;
        }
        if let Ok(report) = self.rescan_scoped(&affected) {
            // Broadcast the refreshed library BEFORE any notice, matching the
            // watcher's ordering, so the list already reflects the retag.
            self.broadcast_watch(report.update);
            self.emit_scan_events(report.scan_events);
            self.emit_skips(report.skipped);
        }
    }

    /// Swap in a remote-aware aggregate: like [`set_library`](Self::set_library)
    /// but the actor resolves ids through `remote_lib` (an `Arc<dyn
    /// TrackSource>`, so remote ids download on demand) while
    /// [`views`](Self::views)/[`art`](Self::art)/etc. keep reading
    /// `remote_lib`'s own aggregate [`Library`], the same one the actor's
    /// ids are compound-addressed against, so browsing and playback always
    /// agree. Locks library then `remote_library` then player, in that order
    /// (the same discipline as `set_library`), so it can never invert with
    /// `ensure_actor`.
    fn set_remote_library(&self, remote_lib: Arc<RemoteLibrary>) {
        let browse = remote_lib.library();
        {
            *self.inner.library.lock().expect("library mutex") = Some(browse);
        }
        {
            *self
                .inner
                .remote_library
                .lock()
                .expect("remote_library mutex") = Some(Arc::clone(&remote_lib));
        }
        if let Some(actor) = self.inner.player.lock().expect("player mutex").as_ref() {
            let ts: Arc<dyn TrackSource> = remote_lib;
            actor.set_library(ts);
        }
    }

    /// Log into a soul-audio-server via the OAuth2.1 Authorization-Code+PKCE
    /// browser flow ([`remote::login`]), durably store the issued refresh
    /// token in the OS keychain ([`remote::KeyringStore`]) so a later
    /// session can skip the interactive login, then fetch the catalog index
    /// and fold it into the live library, see
    /// [`add_remote_source_with_tokens`](Self::add_remote_source_with_tokens)
    /// for the shared tail (and for tests/E2E, which drive that entry point
    /// directly to skip the browser and the real OS keychain).
    pub fn add_remote_source(&self, url: &str) -> anyhow::Result<()> {
        // Fail before the browser login if there's no room for another source.
        self.ensure_room_for_remote(url)?;
        let tokens = remote::login(url)?;
        remote::KeyringStore.save_refresh(url, &tokens.refresh)?;
        self.add_remote_source_with_tokens(url, tokens)
    }

    /// Like [`add_remote_source`](Self::add_remote_source), but takes an
    /// already-obtained [`remote::Tokens`] pair instead of driving the
    /// browser login itself, and never touches the OS keychain, the entry
    /// point for tests/E2E (against an in-process AS) and for a caller
    /// (a head, or a refresh-token-backed relogin) that already has tokens
    /// in hand.
    ///
    /// v0: rebuilds the aggregate from the host's already-scanned LOCAL
    /// `(root, bytes)` cache plus every remote added so far (this one
    /// included), a dedicated rebuild path rather than threading remote
    /// sources through `set_sources`/`WatchUpdate`/`SourceStatus` the way
    /// local sources are. A follow-up: fold remotes into that machinery (a
    /// remote `SourceStatus`, surviving a plain rescan without re-adding).
    pub fn add_remote_source_with_tokens(
        &self,
        url: &str,
        tokens: remote::Tokens,
    ) -> anyhow::Result<()> {
        // Authoritative cap check (covers direct callers: tests / relogin), before the fetch.
        self.ensure_room_for_remote(url)?;
        let normalized = url.trim_end_matches('/').to_string();
        // Attach the keychain-backed token store so playback can re-mint this
        // server's access token on a 401 once it expires mid-session (the token
        // is short-lived; the refresh token in the keychain is durable).
        let server = Arc::new(
            RemoteServer::new(normalized.clone(), tokens.access)
                .with_store(Arc::new(remote::KeyringStore)),
        );
        let blobs = remote::fetch_index(&server)?;

        {
            let mut remotes = self.inner.remotes.lock().expect("remotes mutex");
            // No duplicate sources: re-adding or reconnecting a URL already in
            // the set REPLACES its entry (fresh token + freshly-fetched index)
            // rather than appending a second row for the same server.
            remotes.retain(|(existing, _blobs)| existing.url != normalized);
            remotes.push((server, blobs));
        }

        self.rebuild_remote_library();
        Ok(())
    }

    /// Drop a remote source added via [`add_remote_source`](Self::add_remote_source)
    /// / [`add_remote_source_with_tokens`](Self::add_remote_source_with_tokens) (or
    /// reconnected via [`reconnect_remote_source`](Self::reconnect_remote_source)):
    /// removes it from `Inner::remotes` (and its cached health), then rebuilds the
    /// aggregate so it immediately drops out of [`views`](Self::views)/[`sources`](Self::sources).
    /// `url` is matched the same way [`add_remote_source_with_tokens`](Self::add_remote_source_with_tokens)
    /// normalizes it (trailing slash trimmed), so passing either form removes the
    /// same entry. A no-op if `url` isn't a currently-added remote.
    pub fn remove_remote_source(&self, url: &str) {
        let url = url.trim_end_matches('/');
        self.inner
            .remotes
            .lock()
            .expect("remotes mutex")
            .retain(|(server, _blobs)| server.url != url);
        self.inner
            .remote_health
            .lock()
            .expect("remote_health mutex")
            .remove(url);
        // Drop any stored enabled/disabled flag too, so a later re-add of this
        // same url starts fresh (enabled) rather than inheriting a stale toggle.
        self.inner
            .remote_enabled
            .lock()
            .expect("remote_enabled mutex")
            .remove(url);
        self.rebuild_remote_library();
    }

    /// Whether the retained remote at `url` is enabled, `true` unless it has
    /// been explicitly disabled via [`set_remote_enabled`](Self::set_remote_enabled)
    /// (see `Inner::remote_enabled`'s "absent ⇒ enabled" convention).
    fn remote_is_enabled(&self, url: &str) -> bool {
        self.inner
            .remote_enabled
            .lock()
            .expect("remote_enabled mutex")
            .get(url)
            .copied()
            .unwrap_or(true)
    }

    /// Turn a retained remote source on or off, mirroring
    /// [`set_folder_enabled`](Self::set_folder_enabled) for a local root: the
    /// remote stays in `Inner::remotes` (and keeps listing in
    /// [`sources`](Self::sources), reporting the new `enabled` with
    /// `track_count` 0 while off) but, disabled, its blobs are excluded from
    /// the aggregate [`rebuild_remote_library`](Self::rebuild_remote_library)
    /// builds, so its tracks leave [`views`](Self::views) without
    /// disconnecting it (no network call, no keychain change; re-enabling
    /// brings its tracks straight back from the already-fetched blobs). A
    /// no-op if `url` isn't currently retained. `url` is matched the same way
    /// [`add_remote_source_with_tokens`](Self::add_remote_source_with_tokens)
    /// normalizes it (trailing slash trimmed).
    pub fn set_remote_enabled(&self, url: &str, enabled: bool) -> anyhow::Result<()> {
        let url = url.trim_end_matches('/');
        self.inner
            .remote_enabled
            .lock()
            .expect("remote_enabled mutex")
            .insert(url.to_string(), enabled);
        self.rebuild_remote_library();
        Ok(())
    }

    /// Silently re-authenticate a previously-added remote using its stored
    /// refresh token, so a restarted app can reconnect without the interactive
    /// browser login: looks up `store.load_refresh(url)` (erroring with "no
    /// stored credential" if there is none), redeems it via
    /// [`remote::refresh`] for a fresh access/refresh pair, persists the
    /// ROTATED refresh token back to `store` (the server rotates it on every
    /// use, the caller must never keep the old one), then reuses
    /// [`add_remote_source_with_tokens`](Self::add_remote_source_with_tokens)'s
    /// tail to fetch the catalog index and rebuild the aggregate.
    ///
    /// `store` is an injected [`remote::TokenStore`] (the app passes
    /// [`remote::KeyringStore`] in production; tests pass a
    /// [`remote::MemStore`]) rather than a hardcoded keychain lookup, so this
    /// is testable without touching the real OS keychain.
    ///
    /// A failure here (offline, expired/revoked refresh token, server down)
    /// is returned as an `Err` and otherwise has NO side effect: nothing is
    /// added to `Inner::remotes`, and the caller's persisted config entry is
    /// untouched, a transient failure must never drop a remote the user
    /// configured, only leave it unreconnected until the next retry.
    pub fn reconnect_remote_source(
        &self,
        url: &str,
        store: &dyn remote::TokenStore,
    ) -> anyhow::Result<()> {
        let Some(stored_refresh) = store.load_refresh(url) else {
            anyhow::bail!("no stored credential for {url}");
        };
        let tokens = remote::refresh(url, &stored_refresh)?;
        // Rotation: the server issued a NEW refresh token with this call, so the
        // old one (just used) is no longer valid, persist the fresh one before
        // doing anything else, so a crash between here and the index fetch below
        // still leaves a usable credential for the next attempt.
        store.save_refresh(url, &tokens.refresh)?;
        self.add_remote_source_with_tokens(url, tokens)
    }

    /// Rebuild the remote-aware aggregate from the current local
    /// `source_bytes` cache (in configured-source order) plus every ENABLED
    /// remote in `self.inner.remotes`, and swap it in via
    /// [`set_remote_library`](Self::set_remote_library), the shared tail of
    /// [`add_remote_source`](Self::add_remote_source),
    /// [`remove_remote_source`](Self::remove_remote_source),
    /// [`set_remote_enabled`](Self::set_remote_enabled), and
    /// [`reconnect_remote_source`](Self::reconnect_remote_source).
    /// The current ENABLED, reachable local roots paired with their baked bytes, in configured
    /// order (so the aggregate's local source indices are stable and match a plain rescan). Shared
    /// by [`rebuild_remote_library`](Self::rebuild_remote_library) (local + remotes) and
    /// [`core_library_local`](Self::core_library_local) (local only, for the media store).
    fn local_source_blobs(&self) -> Vec<(PathBuf, IndexBlob)> {
        let folders = self.inner.folders.lock().expect("folders mutex").clone();
        let roots = self.inner.handle_roots.lock().expect("handle_roots mutex");
        let have: HashMap<PathBuf, IndexBlob> = self
            .inner
            .store
            .lock()
            .expect("store mutex")
            .source_bytes()
            .into_iter()
            .collect();
        folders
            .iter()
            // A disabled/offline folder with stale cached bytes must not leak back in.
            .filter(|f| f.enabled)
            .filter_map(|f| roots.reachable(&f.source))
            .filter_map(|r| have.get(&r).cloned().map(|b| (r, b)))
            .collect()
    }

    fn rebuild_remote_library(&self) {
        let local = self.local_source_blobs();
        let remotes = self.inner.remotes.lock().expect("remotes mutex").clone();
        // A disabled remote stays retained (so it keeps listing in `sources()`,
        // and reconnects on restart) but is excluded here, the same way a
        // disabled local folder is excluded above, its blobs just don't
        // contribute sources to the rebuilt aggregate, so its tracks drop out
        // of `views()` until it's re-enabled.
        let remotes: RemoteSources = remotes
            .into_iter()
            .filter(|(server, _blobs)| self.remote_is_enabled(&server.url))
            .collect();
        let fetch: Arc<dyn MediaFetch> = Arc::new(DownloadCache {
            dir: remote_cache_dir(),
        });
        let remote_lib = Arc::new(RemoteLibrary::build(local, remotes, fetch));
        self.set_remote_library(remote_lib);
    }

    /// Pre-warm the audio pipeline: spawn the player actor NOW (if a library exists) so the
    /// output device opens in the background, instead of paying that cost, seconds, on a slow
    /// WASAPI / Bluetooth endpoint, on the user's FIRST play. Cheap and non-blocking: it only
    /// spawns the pump thread; the device open runs on that thread, off the caller's, so this
    /// is safe to call from the UI thread (e.g. right after the startup scan lands). Idempotent
    /// a no-op if the actor is already running or no library has been opened yet. A later
    /// library update reaches the already-spawned actor via `set_library` (a swap, not a
    /// re-open), so the warmed device stays open.
    pub fn prewarm(&self) {
        self.ensure_actor();
    }

    /// Lazily spawn the actor once a library exists. Snapshots the library WITHOUT
    /// holding the player lock (avoids inverting `set_library`'s library→player
    /// order). The forwarder fans each event out to the current subscribers.
    fn ensure_actor(&self) {
        let lib = { self.inner.library.lock().expect("library mutex").clone() };
        let Some(lib) = lib else {
            return; // no folder opened yet
        };
        // A remote-aware aggregate (if one is active) is what the actor must
        // resolve ids against, not the plain `lib` snapshot above, same
        // precedence as `set_remote_library`/`set_library`. Snapshot it here
        // (library-then-player order, matching `set_library`/
        // `set_remote_library`) rather than under `guard`.
        let remote_lib = self
            .inner
            .remote_library
            .lock()
            .expect("remote_library mutex")
            .clone();
        let ts: Arc<dyn TrackSource> = match remote_lib {
            Some(remote_lib) => remote_lib,
            None => lib,
        };
        let mut guard = self.inner.player.lock().expect("player mutex");
        if guard.is_some() {
            return;
        }
        // Weak, not Arc: the pump thread owns this closure, and Inner owns the
        // AudioPlayer whose cmd_tx drop is the only shutdown signal. A strong ref
        // here would be a cycle that pins the actor alive forever after the last
        // PlayerHandle drops. Upgrade per-event; skip if the handle is gone.
        let weak = Arc::downgrade(&self.inner);
        let forward = move |ev: Event| {
            let Some(inner) = weak.upgrade() else { return };
            // Snoop analysis results into the live loudness map (for the library column +
            // the next scan's bake), keyed by the retag-stable audio key, before fanning the
            // event out to the app's subscribers. A keyless track (`audio_key == 0`, an
            // ephemeral build) is not mapped (the app persists it path-keyed instead).
            if let Event::TrackLoudnessAnalyzed {
                loudness,
                audio_key,
                ..
            } = &ev
                && *audio_key != 0
            {
                let mut guard = inner.loudness_map.lock().expect("loudness map mutex");
                Arc::make_mut(&mut guard).insert(*audio_key, *loudness);
            }
            fan_out(&inner.subscribers, ev);
        };
        // Share the desired output config (device / exclusive / strict) with the pump.
        // It's the SAME cell `set_output_device` / `set_exclusive` /
        // `set_exclusive_strict` write, so a change made while this actor runs is
        // applied to the current track live by the pump, not deferred to the next
        // spawn. Share the status cell too, so the factory records what exclusive
        // resolved to.
        let output_config = Arc::clone(&self.inner.output_config);
        let exclusive_status = Arc::clone(&self.inner.exclusive_status);
        // Snapshot the ReplayGain choice the same way, then tell the fresh actor so
        // the session starts already normalized. Lock ordering: this holds `guard`
        // (player) then briefly `replay_gain`; `set_replay_gain` never holds
        // `replay_gain` while taking `player`, so the two can't deadlock.
        let (rg_mode, rg_preamp) = *self.inner.replay_gain.lock().expect("replay_gain mutex");
        // Snapshot the persisted loudness cache the same way, to re-seed the fresh
        // actor so previously-analyzed untagged tracks are normalized immediately.
        let loudness_seed: Vec<(PathBuf, TrackLoudness)> = self
            .inner
            .loudness_seed
            .lock()
            .expect("loudness seed mutex")
            .iter()
            .map(|(p, m)| (p.clone(), *m))
            .collect();
        let loudness_mode = *self
            .inner
            .loudness_mode
            .lock()
            .expect("loudness_mode mutex");
        let actor = sink::build_actor(
            self.inner.mode,
            output_config,
            exclusive_status,
            self.inner.dsp.clone(),
            self.inner.spectrum.clone(),
            self.inner.live_loudness.clone(),
            ts,
            forward,
        );
        actor.send(Command::SetReplayGain {
            mode: rg_mode,
            preamp_db: rg_preamp,
        });
        // Tell the fresh actor the current sweep mode BEFORE any AnalyzeTracks below, so an
        // Off mode suppresses the sweep from its first tick.
        actor.send(Command::SetLoudnessAnalysisMode(loudness_mode));
        if !loudness_seed.is_empty() {
            actor.send(Command::SeedLoudness(loudness_seed));
        }
        // Kick off the background loudness sweep for the current library now that the
        // worker (in this actor) exists: single-flight skips already-analyzed/seeded paths,
        // so the column fills in over time without re-analyzing. (The actor owns the audio
        // device, so we never force-spawn it just to analyze; analysis rides an actor the
        // user brought up by playing, plus any later rescan.)
        // Only walk the library when a sweep is actually wanted. `analysis_jobs` is
        // O(library) (a full `views()` + a per-track `path_of`, under the library
        // lock), and `ensure_actor` runs on the caller, which for the cold-open
        // prewarm is the UI thread, so computing it unconditionally stalled startup
        // just to discard it at the gate under the default Off mode. Mirrors
        // `start_library_analysis`, which checks `sweeps()` before the walk.
        if loudness_mode.sweeps() {
            let jobs = self.analysis_jobs();
            if !jobs.is_empty() {
                actor.send(Command::AnalyzeTracks(jobs));
            }
        }
        *guard = Some(actor);
    }

    /// The source file path for each of `ids` (library track ids), in order, `None` for
    /// any id not in the current library or that has no local path (a remote-source
    /// track). The device-manager library import uses this to copy the selected tracks'
    /// files to the device.
    pub fn paths_of(&self, ids: &[u32]) -> Vec<Option<PathBuf>> {
        let guard = self.inner.library.lock().expect("library mutex");
        let Some(lib) = guard.as_ref() else {
            return vec![None; ids.len()];
        };
        ids.iter().map(|&id| lib.path_of(id)).collect()
    }

    /// The library track id for each of `paths` (`None` where the file isn't in the library),
    /// matched on canonicalized paths so symlinks / `..` / case-preserving spellings still hit.
    /// Used when the OS asks the app to open files (Finder "Open With", a launch argument).
    pub fn track_ids_for_paths(&self, paths: &[PathBuf]) -> Vec<Option<u32>> {
        let canon =
            |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let index: std::collections::HashMap<PathBuf, u32> = self
            .analysis_jobs()
            .into_iter()
            .map(|(id, p)| (canon(&p), id))
            .collect();
        paths
            .iter()
            .map(|p| index.get(&canon(p)).copied())
            .collect()
    }

    /// `(track_id, absolute_path)` for every track in the current library, the batch the
    /// background loudness sweep enqueues. Empty if no library is loaded.
    fn analysis_jobs(&self) -> Vec<(u32, PathBuf)> {
        let guard = self.inner.library.lock().expect("library mutex");
        let Some(lib) = guard.as_ref() else {
            return Vec::new();
        };
        lib.views()
            .iter()
            .filter_map(|v| lib.path_of(v.id).map(|p| (v.id, p)))
            .collect()
    }

    /// Enqueue the whole current library for background loudness analysis, iff an actor (and
    /// thus the worker) is already running AND the analysis mode is not Off. A no-op otherwise
    /// analysis starts when the user next brings the actor up (see
    /// [`ensure_actor`](Self::ensure_actor)). Idempotent.
    fn start_library_analysis(&self) {
        if !self
            .inner
            .loudness_mode
            .lock()
            .expect("loudness_mode mutex")
            .sweeps()
        {
            return;
        }
        let jobs = self.analysis_jobs();
        if jobs.is_empty() {
            return;
        }
        if let Some(actor) = self.inner.player.lock().expect("player mutex").as_ref() {
            actor.send(Command::AnalyzeTracks(jobs));
        }
    }
}

/// Install the counting allocator for the test build so memory-constraint tests (e.g.
/// `eq`'s "a steady-state audio block allocates nothing") can assert allocation counts.
/// Declaring the static is safe code; the `unsafe` `GlobalAlloc` impl lives in the
/// `alloc-probe` dev-dependency, so this crate stays `#![forbid(unsafe_code)]`.
#[cfg(test)]
#[global_allocator]
static TEST_ALLOC_PROBE: alloc_probe::Counting = alloc_probe::Counting;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_skew_names_which_side_needs_the_update() {
        let ours = soul_player_backend::library::INDEX_FORMAT_VERSION;
        assert_eq!(IndexSkew::of(Some(ours)), None);
        assert_eq!(
            IndexSkew::of(Some(ours - 1)),
            Some(IndexSkew::ServerOlder {
                server: ours - 1,
                ours
            })
        );
        assert_eq!(
            IndexSkew::of(Some(ours + 1)),
            Some(IndexSkew::ServerNewer {
                server: ours + 1,
                ours
            })
        );
        assert_eq!(IndexSkew::of(None), Some(IndexSkew::Unreadable));
    }

    #[test]
    fn fan_out_isolates_a_panicking_subscriber_and_never_poisons() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let seen = Arc::new(AtomicUsize::new(0));
        let s2 = Arc::clone(&seen);
        let subs: Subscribers<u32> = Mutex::new(vec![
            // A subscriber that blows up on every event...
            Box::new(|_| panic!("a subscriber blew up")),
            // ...must not stop this one from receiving every event.
            Box::new(move |_| {
                s2.fetch_add(1, Ordering::SeqCst);
            }),
        ]);
        // Silence the expected panic's default output so the test run stays clean.
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        fan_out(&subs, 1u32);
        // The real regression: a poisoned lock would make THIS call panic/propagate.
        fan_out(&subs, 2u32);
        std::panic::set_hook(prev);
        assert_eq!(
            seen.load(Ordering::SeqCst),
            2,
            "the good subscriber fired on both fan-outs: the panic was isolated and the \
             lock was never poisoned"
        );
    }

    /// Memory constraint (via the alloc-probe counting allocator): the baked `.soulidx`
    /// blobs a rebuild gathers out of `source_bytes` are shared [`IndexBlob`]s, so
    /// cloning them, which `rebuild_remote_library` does for EVERY local source (and
    /// every remote blob) on every rebuild, is a refcount bump, NOT an O(size) copy of
    /// each (potentially multi-MB) index. Reverting `IndexBlob` to `Vec<u8>` would copy
    /// every byte and fail this.
    #[test]
    fn gathering_the_baked_byte_cache_for_a_rebuild_clones_no_blob() {
        let mut cache: HashMap<PathBuf, IndexBlob> = HashMap::new();
        for i in 0..8 {
            cache.insert(
                PathBuf::from(format!("/root{i}")),
                vec![0u8; 1 << 20].into(),
            );
        }
        // The exact move `rebuild_remote_library` makes: clone each cached blob into the
        // `local` list handed to `RemoteLibrary::build`. The destination is pre-sized so
        // a push can't grow it, leaving only the blob clones for the probe to count.
        let mut gathered: Vec<IndexBlob> = Vec::with_capacity(cache.len());
        let (_g, probe) = alloc_probe::measure(|| {
            for b in cache.values() {
                gathered.push(b.clone());
            }
        });
        assert_eq!(gathered.len(), 8);
        assert_eq!(
            probe.allocs, 0,
            "gathering 8 cached 1 MiB blobs for a rebuild must copy none of them \
             (made {} allocations)",
            probe.allocs
        );
    }

    fn fill_folders(h: &PlayerHandle, n: usize) {
        let mut f = h.inner.folders.lock().expect("folders");
        *f = (0..n)
            .map(|i| FolderConfig {
                source: SourceRef::Path(PathBuf::from(format!("/src{i}"))),
                enabled: i % 2 == 0, // mix enabled/disabled: a disabled source still holds a slot
            })
            .collect();
    }

    #[test]
    fn source_count_counts_configured_folders_including_disabled() {
        let h = PlayerHandle::offline();
        assert_eq!(h.source_count(), 0);
        fill_folders(&h, 3);
        assert_eq!(
            h.source_count(),
            3,
            "all configured folders count, enabled or not"
        );
    }

    #[test]
    fn add_folder_refuses_a_new_source_at_the_cap() {
        let h = PlayerHandle::offline();
        fill_folders(&h, MAX_SOURCES);
        // A 17th distinct source would push MultiCatalog past its slot cap and panic the scan;
        // it's refused (before any rescan) with a message the UI can surface.
        let err = h
            .add_folder(Path::new("/one-too-many"))
            .expect_err("a new source past the cap must be refused, not accepted");
        assert!(
            err.to_string().contains("maximum"),
            "the refusal names the cap: {err}"
        );
    }

    #[test]
    fn add_remote_source_refuses_a_new_server_at_the_cap() {
        let h = PlayerHandle::offline();
        fill_folders(&h, MAX_SOURCES);
        // The cap check runs BEFORE the index fetch, so this needs no network: a new remote at
        // the cap is refused up front.
        let err = h
            .add_remote_source_with_tokens(
                "http://new.example",
                remote::Tokens {
                    access: "a".into(),
                    refresh: "r".into(),
                },
            )
            .expect_err("a new remote past the cap must be refused before fetching its index");
        assert!(err.to_string().contains("maximum"), "names the cap: {err}");
    }

    /// Memory constraint (via the alloc-probe counting allocator): a rescan snapshots
    /// the live loudness map for the bake with `loudness_map.lock().clone()`. With the
    /// map held behind an `Arc` that is an O(1) refcount bump, NOT an O(n) deep copy of
    /// every entry on EVERY rescan. At a million analyzed tracks the old deep clone was
    /// ~1M allocations per rescan.
    #[test]
    fn snapshotting_the_loudness_map_does_not_deep_clone_it() {
        let h = PlayerHandle::offline();
        {
            let mut guard = h.inner.loudness_map.lock().expect("loudness map mutex");
            let map = Arc::make_mut(&mut guard);
            for i in 0..5000u64 {
                map.insert(
                    i,
                    TrackLoudness {
                        integrated_lufs: -14.0,
                        lra: 6.0,
                        true_peak_dbtp: -1.0,
                        plr: 9.0,
                        dr: 12.0,
                    },
                );
            }
        }
        // The exact snapshot `rescan_build` takes before a bake.
        let (_snap, probe) = alloc_probe::measure(|| {
            h.inner
                .loudness_map
                .lock()
                .expect("loudness map mutex")
                .clone()
        });
        assert_eq!(
            probe.allocs, 0,
            "snapshotting the loudness map for a bake must be an O(1) Arc clone, not a deep \
             copy (made {} allocations over 5000 entries)",
            probe.allocs
        );
    }

    #[test]
    fn offline_handle_has_empty_views_before_open() {
        let h = PlayerHandle::offline();
        assert!(h.views().is_empty());
    }

    /// `refresh_remote_health` must NOT hold the `remote_health` lock while it probes
    /// the network: `sources()` reads that lock on the UI thread, so holding it across
    /// the (up to 5s) blocking pings would stall the UI for the whole refresh. Inject a
    /// remote pointing at a server that accepts the ping then stalls, run the refresh on
    /// another thread, and assert the lock is still immediately available while that
    /// probe is in flight.
    #[test]
    fn refresh_remote_health_does_not_hold_the_lock_while_probing() {
        use std::io::Read;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let (hit_tx, hit_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        // Accept the /v0/ping, signal that the probe is now in flight, wait until the
        // test has checked the lock, then close so `probe_health` returns promptly.
        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 256];
                let _ = sock.read(&mut buf);
                let _ = hit_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
                // Dropping `sock` closes the connection so the probe stops waiting.
            }
        });

        let h = PlayerHandle::offline();
        h.inner.remotes.lock().expect("remotes mutex").push((
            Arc::new(RemoteServer::new(format!("http://{addr}"), String::new())),
            Vec::new(),
        ));

        std::thread::scope(|s| {
            let refresher = s.spawn(|| h.refresh_remote_health());
            // Wait until the probe is definitely in flight (the server got the ping).
            hit_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the probe should reach the stalled server");
            // With the probe blocked mid-flight, remote_health MUST still be free.
            let start = Instant::now();
            drop(h.inner.remote_health.lock().expect("remote_health mutex"));
            let waited = start.elapsed();
            let _ = release_tx.send(());
            let _ = refresher.join();
            assert!(
                waited < Duration::from_secs(1),
                "remote_health was held across the network probe (waited {waited:?})"
            );
        });
    }

    /// `refresh_remote_health` must probe remotes CONCURRENTLY, not one by one: each
    /// `GET /v0/ping` blocks up to the 5s timeout, so sequential probing takes the SUM
    /// of the timeouts (several offline remotes = tens of seconds). Proven without
    /// waiting a real timeout: each of N servers bumps an in-flight counter when its
    /// ping arrives and then stalls; with concurrent probes all N are in flight at once
    /// (count reaches N), whereas sequential probing never exceeds 1 (the second probe
    /// can't start until the first returns).
    #[test]
    fn refresh_remote_health_probes_remotes_concurrently() {
        use std::io::Read;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        const N: usize = 3;
        let in_flight = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(AtomicBool::new(false));
        let h = PlayerHandle::offline();

        for _ in 0..N {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let addr = listener.local_addr().expect("local addr");
            h.inner.remotes.lock().expect("remotes mutex").push((
                Arc::new(RemoteServer::new(format!("http://{addr}"), String::new())),
                Vec::new(),
            ));
            let in_flight = Arc::clone(&in_flight);
            let release = Arc::clone(&release);
            std::thread::spawn(move || {
                if let Ok((mut sock, _)) = listener.accept() {
                    let mut buf = [0u8; 256];
                    let _ = sock.read(&mut buf);
                    in_flight.fetch_add(1, Ordering::SeqCst);
                    // Stall until the test has observed the in-flight count (or a
                    // fallback), then drop `sock` so the probe returns promptly.
                    let start = Instant::now();
                    while !release.load(Ordering::SeqCst)
                        && start.elapsed() < Duration::from_secs(5)
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            });
        }

        std::thread::scope(|scope| {
            let refresher = scope.spawn(|| h.refresh_remote_health());
            // With concurrent probes every ping is in flight almost immediately.
            let start = Instant::now();
            while in_flight.load(Ordering::SeqCst) < N && start.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let reached = in_flight.load(Ordering::SeqCst);
            release.store(true, Ordering::SeqCst);
            let _ = refresher.join();
            assert_eq!(
                reached, N,
                "all {N} remotes must be probed concurrently (only {reached} in flight at once; \
                 sequential probing never exceeds 1)"
            );
        });
    }

    #[test]
    fn a_recording_handle_captures_sent_commands_in_order() {
        let h = PlayerHandle::recording();
        assert!(h.recorded_commands().is_empty(), "nothing sent yet");
        h.send(Command::PlayNext(7));
        h.send(Command::ClearQueue);
        assert_eq!(
            h.recorded_commands(),
            vec![Command::PlayNext(7), Command::ClearQueue],
            "a recording handle captures commands in send order"
        );
        // A normal handle never records (recorder is None).
        let normal = PlayerHandle::offline();
        normal.send(Command::ClearQueue);
        assert!(
            normal.recorded_commands().is_empty(),
            "a normal handle records nothing"
        );
    }

    #[test]
    fn user_start_signal_is_one_shot() {
        let h = PlayerHandle::recording();
        assert!(!h.take_user_start(), "nothing sent yet");
        h.send(Command::Next);
        assert!(h.take_user_start(), "Next is a start-playback command");
        assert!(!h.take_user_start(), "cleared by the take");
        h.send(Command::Seek { secs: 5.0 });
        assert!(
            !h.take_user_start(),
            "a non-start command does not set the signal"
        );
    }

    #[test]
    fn send_before_open_is_a_noop() {
        let h = PlayerHandle::offline();
        h.send(Command::TogglePlay); // no library yet → no actor → no panic
        assert!(h.views().is_empty());
    }

    #[test]
    fn output_device_selection_is_set_without_panicking() {
        // The device picker's host surface: enumerate, read the default, and store a
        // choice. None of these open a stream (the Offline handle never spawns a
        // CpalSink), so this runs device-free in CI, it just asserts the plumbing
        // doesn't panic and tolerates a host with no output devices (empty list).
        let h = PlayerHandle::offline();
        let _names = h.output_devices(); // may be empty on a headless runner
        let _default = h.default_output_device();
        h.set_output_device(Some("Some Soundcard".to_string()));
        h.set_output_device(Some(String::new())); // empty normalizes to the default
        h.set_output_device(None);
    }

    #[test]
    fn exclusive_toggle_is_remembered_and_read_without_spawning() {
        // The exclusive-output toggle's host surface: set/read the request and read
        // the resolved status. None of these open a device (the Offline handle never
        // spawns a real sink), so this runs device-free in CI, it asserts the
        // plumbing doesn't panic and starts in the shared state.
        let h = PlayerHandle::offline();
        assert!(
            !h.exclusive_requested(),
            "defaults to shared (not requested)"
        );
        assert_eq!(
            h.exclusive_status(),
            ExclusiveStatus::Shared,
            "no device spawned yet → shared"
        );
        h.set_exclusive(true);
        assert!(h.exclusive_requested(), "the request is remembered");
        h.set_exclusive(false);
        assert!(!h.exclusive_requested(), "and can be turned back off");
        // Strict (exclusive-or-stop) is an independent remembered flag.
        assert!(!h.exclusive_strict(), "strict defaults off");
        h.set_exclusive_strict(true);
        assert!(h.exclusive_strict(), "the strict request is remembered");
        h.set_exclusive_strict(false);
        assert!(!h.exclusive_strict(), "and can be turned back off");
        assert!(
            h.inner.player.lock().unwrap().is_none(),
            "no actor is spawned just to set the toggles"
        );
    }

    #[test]
    fn follow_default_toggle_is_remembered_without_spawning() {
        let h = PlayerHandle::offline();
        assert!(!h.follow_default(), "off by default");
        h.set_follow_default(true);
        assert!(h.follow_default(), "the request is remembered");
        h.set_follow_default(false);
        assert!(!h.follow_default(), "and can be turned back off");
        assert!(
            h.inner.player.lock().unwrap().is_none(),
            "no actor is spawned just to set the toggle, and Offline never starts \
             the real device-watch thread either"
        );
    }

    /// Spawn [`run_follow_default_watcher`] against `output_config`, fed by a fake
    /// name source (starting at `"Old"`) and a `test_emitter`'d `DeviceEvent`
    /// channel, entirely device-free: it never touches
    /// `soul_audio_desktop::default_output_device_name` or a real listener. Returns
    /// the watcher's join handle, the fake name (flip it, then emit/poll to drive a
    /// change) and the emitter (drop it to disconnect the channel, letting the
    /// watcher thread exit).
    fn spawn_fake_follow_default_watcher(
        output_config: Arc<Mutex<OutputConfig>>,
    ) -> (
        JoinHandle<()>,
        Arc<Mutex<Option<String>>>,
        soul_audio_desktop::device_watch::FakeEmitter,
    ) {
        use soul_audio_desktop::device_watch::test_emitter;
        use std::sync::mpsc;

        let current_name = Arc::new(Mutex::new(Some("Old".to_string())));
        let (tx, rx) = mpsc::channel();
        let emitter = test_emitter(tx);
        let name_for_thread = Arc::clone(&current_name);
        let handle = std::thread::spawn(move || {
            let name_source = move || name_for_thread.lock().expect("name mutex").clone();
            run_follow_default_watcher(&output_config, name_source, &rx);
        });
        (handle, current_name, emitter)
    }

    /// With `follow_default` on and shared mode, the watcher re-points the shared
    /// `output_config`'s selected device to the new default once it changes
    /// (driven here by an emitted `DeviceEvent::DefaultOutputChanged`; a polled
    /// name flip with no event would also work, same `apply_default_change` path).
    #[test]
    fn follow_default_watcher_repoints_output_config_to_the_new_default() {
        let output_config = Arc::new(Mutex::new(OutputConfig {
            device: Some("Old".to_string()),
            exclusive: false,
            strict: false,
            follow_default: true,
        }));
        let (handle, fake_name, emitter) =
            spawn_fake_follow_default_watcher(Arc::clone(&output_config));

        *fake_name.lock().expect("name mutex") = Some("New".to_string());
        emitter.emit(soul_audio_desktop::device_watch::DeviceEvent::DefaultOutputChanged);

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if output_config
                .lock()
                .expect("output config mutex")
                .device
                .as_deref()
                == Some("New")
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for the watcher to follow the new default"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        drop(emitter); // disconnects the channel, letting the watcher thread exit
        handle.join().expect("watcher thread panicked");
    }

    /// With `follow_default` off, or under exclusive (which owns its device), the
    /// watcher must leave the selected device untouched even when the default
    /// changes.
    #[test]
    fn follow_default_watcher_ignores_changes_when_off_or_exclusive() {
        for cfg in [
            OutputConfig {
                device: Some("Old".to_string()),
                exclusive: false,
                strict: false,
                follow_default: false,
            },
            OutputConfig {
                device: Some("Old".to_string()),
                exclusive: true,
                strict: false,
                follow_default: true,
            },
        ] {
            let output_config = Arc::new(Mutex::new(cfg));
            let (handle, fake_name, emitter) =
                spawn_fake_follow_default_watcher(Arc::clone(&output_config));

            *fake_name.lock().expect("name mutex") = Some("New".to_string());
            emitter.emit(soul_audio_desktop::device_watch::DeviceEvent::DefaultOutputChanged);
            // No success condition to wait for here; give the watcher a short,
            // bounded window to (not) act, then confirm it left the device alone.
            std::thread::sleep(Duration::from_millis(200));
            assert_eq!(
                output_config
                    .lock()
                    .expect("output config mutex")
                    .device
                    .as_deref(),
                Some("Old"),
                "off or exclusive must never retarget the selected device"
            );

            drop(emitter);
            handle.join().expect("watcher thread panicked");
        }
    }

    #[test]
    fn set_replay_gain_before_open_is_remembered_without_spawning() {
        // Recording the choice must not spawn an actor (no device stream before
        // playback) and must not panic, it is just stored for the next spawn.
        let h = PlayerHandle::offline();
        h.set_replay_gain(ReplayGainMode::Album, -3.0);
        assert_eq!(
            *h.inner.replay_gain.lock().unwrap(),
            (ReplayGainMode::Album, -3.0),
            "the choice is remembered"
        );
        assert!(
            h.inner.player.lock().unwrap().is_none(),
            "no actor is spawned just to set the gain"
        );
        // A live change on a running actor also just flows through (no panic):
        // open a folder (spawns the actor), then set it again.
        h.set_replay_gain(ReplayGainMode::Track, 6.0);
        assert_eq!(
            *h.inner.replay_gain.lock().unwrap(),
            (ReplayGainMode::Track, 6.0)
        );
    }

    #[test]
    fn set_loudness_analysis_mode_is_remembered_without_spawning() {
        // Recording the mode must not spawn an actor (no device stream before playback).
        let h = PlayerHandle::offline();
        assert_eq!(
            *h.inner.loudness_mode.lock().unwrap(),
            LoudnessAnalysisMode::Throttled,
            "defaults to the playback-yielding Throttled"
        );
        h.set_loudness_analysis_mode(LoudnessAnalysisMode::Off);
        assert_eq!(
            *h.inner.loudness_mode.lock().unwrap(),
            LoudnessAnalysisMode::Off,
            "the mode is remembered"
        );
        assert!(
            h.inner.player.lock().unwrap().is_none(),
            "no actor is spawned just to set the mode"
        );
    }

    #[test]
    fn seed_loudness_v2_populates_the_live_map_by_audio_key() {
        // The v2 seed lands in the live loudness map keyed by the audio key, so the library
        // loudness/DR column + the next scan's bake see prior-session loudness immediately,
        // without spawning an actor (no device stream before playback). A `0` key (no
        // content key) is ignored.
        let h = PlayerHandle::offline();
        h.seed_loudness_v2(vec![
            (0xA1, test_loudness(-14.0)),
            (0, test_loudness(-3.0)), // keyless → not mapped
        ]);
        {
            let map = h.inner.loudness_map.lock().unwrap();
            assert_eq!(
                map.get(&0xA1),
                Some(&test_loudness(-14.0)),
                "seed landed by key"
            );
            assert!(!map.contains_key(&0), "a keyless seed is ignored");
        }
        assert!(
            h.inner.player.lock().unwrap().is_none(),
            "seeding does not spawn an actor"
        );
    }

    fn test_loudness(integrated: f32) -> TrackLoudness {
        TrackLoudness {
            integrated_lufs: integrated,
            lra: 7.0,
            true_peak_dbtp: -1.0,
            plr: 10.0,
            dr: 11.0,
        }
    }

    #[test]
    fn seed_loudness_before_open_is_remembered_without_spawning() {
        // Seeding the loudness cache must not spawn an actor (no device stream
        // before playback) and must not panic, it's banked for the next spawn.
        let h = PlayerHandle::offline();
        h.seed_loudness(vec![
            (PathBuf::from("/music/a.flac"), test_loudness(-12.0)),
            (PathBuf::from("/music/b.wav"), test_loudness(-20.5)),
        ]);
        assert_eq!(
            h.inner.loudness_seed.lock().unwrap().len(),
            2,
            "the seed is remembered for the next spawn"
        );
        assert!(
            h.inner.player.lock().unwrap().is_none(),
            "no actor is spawned just to seed the cache"
        );
    }

    #[test]
    fn seed_loudness_merges_so_an_offline_entry_survives_a_reseed() {
        // reconcile_loudness re-seeds the bank after every scan; it MERGES (not replaces), so
        // a banked entry for an offline / not-yet-scanned track is not lost. Warm start: a
        // mid-session actor respawn then still re-seeds the whole known set, as before this task.
        let h = PlayerHandle::offline();
        let offline = PathBuf::from("/music/offline.flac");
        h.seed_loudness(vec![(offline.clone(), test_loudness(-5.0))]);
        // Two later reconcile-style reseeds of a different (live) set.
        h.seed_loudness(vec![(
            PathBuf::from("/music/live1.flac"),
            test_loudness(-9.0),
        )]);
        h.seed_loudness(vec![(
            PathBuf::from("/music/live2.flac"),
            test_loudness(-8.0),
        )]);
        let bank = h.inner.loudness_seed.lock().unwrap();
        assert_eq!(
            bank.get(&offline),
            Some(&test_loudness(-5.0)),
            "an offline entry stays banked across reseeds (merge, not replace)"
        );
        assert_eq!(bank.len(), 3, "all three distinct entries are banked");
    }

    /// Minimal stereo-16-bit WAV (mirrors the backend actor tests' writer).
    fn wav(rate: u32, frames: u32) -> Vec<u8> {
        let channels: u16 = 2;
        let block_align = channels * 2;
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
        v.extend_from_slice(&16u16.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        v.resize(v.len() + data_len as usize, 0);
        v
    }

    #[test]
    fn open_folder_scans_and_exposes_views() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.wav"), wav(48_000, 96_000)).unwrap();
        std::fs::write(dir.path().join("b.wav"), wav(48_000, 96_000)).unwrap();

        let h = PlayerHandle::offline();
        let views = h.open_folder(dir.path()).expect("open_folder");
        assert_eq!(views.len(), 2, "both wavs scanned");
        assert_eq!(h.views().len(), 2, "views() reflects the opened library");
    }

    /// Constraint (via alloc-probe): stamping `remote_source` on a library with NO
    /// remotes must allocate NOTHING. `mark_remote` runs on every `views()` /
    /// `views_by()` materialization (and once per ~8 Hz Tick during a loudness sweep);
    /// it used to call `remote_source_of` per view (a library lock, an Arc clone, a
    /// discarded `locate` that resolves + drops a PathBuf, and a fresh `source_counts`
    /// Vec) even with zero remotes, so a million-track library paid ~millions of wasted
    /// allocations per materialization in the common all-local case.
    #[test]
    fn mark_remote_does_not_allocate_when_there_are_no_remotes() {
        let dir = tempfile::tempdir().expect("tempdir");
        for i in 0..8 {
            std::fs::write(dir.path().join(format!("t{i}.wav")), wav(48_000, 48_000)).unwrap();
        }
        let h = PlayerHandle::offline();
        let mut views = h.open_folder(dir.path()).expect("open_folder");
        assert_eq!(views.len(), 8);
        assert!(
            h.inner.remotes.lock().expect("remotes mutex").is_empty(),
            "no remotes configured"
        );
        let (_, probe) = alloc_probe::measure(|| h.mark_remote(&mut views));
        assert_eq!(
            probe.allocs, 0,
            "stamping remote_source with no remotes must not allocate per view (made {})",
            probe.allocs
        );
    }

    /// A local-only rescan must NOT build a redundant remote aggregate. `rescan_build`
    /// called `rebuild_remote_library` unconditionally, which clones EVERY source's
    /// baked `.soulidx` bytes and rebuilds an aggregate equal to the plain local
    /// library, wasted on every rescan (including every watcher-triggered one) when
    /// there are no remotes. Observable proxy: with no remotes the rebuild is skipped,
    /// so `remote_library` stays `None` (set_library cleared it) instead of being set to
    /// that redundant aggregate.
    #[test]
    fn a_local_rescan_with_no_remotes_does_not_build_a_remote_aggregate() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.wav"), wav(48_000, 48_000)).unwrap();
        let h = PlayerHandle::offline();
        h.add_folder(dir.path()).expect("add_folder"); // goes through rescan_build
        assert!(
            h.inner.remotes.lock().expect("remotes mutex").is_empty(),
            "no remotes configured"
        );
        assert!(
            h.inner
                .remote_library
                .lock()
                .expect("remote_library mutex")
                .is_none(),
            "a local-only rescan must not build a redundant remote aggregate"
        );
    }

    #[test]
    fn prewarm_spawns_the_actor_once_a_library_exists() {
        let h = PlayerHandle::offline();
        // No library yet → prewarm is a no-op: nothing to play, so no actor/device is opened.
        h.prewarm();
        assert!(
            h.inner.player.lock().unwrap().is_none(),
            "prewarm with no library opened spawns nothing"
        );

        // `set_sources` scans + sets the library WITHOUT auto-playing (the app's restore-at-
        // launch path), so it does not spawn the actor by itself, unlike `open_folder`, which
        // auto-plays. This is exactly the path where pre-warming matters.
        let a = folder_with("prewarm_src", &["a.wav"]);
        h.set_sources(&[(a.path().to_path_buf(), true)]).unwrap();
        assert!(
            h.inner.player.lock().unwrap().is_none(),
            "set_sources alone (no play) does not spawn the actor"
        );

        // prewarm now spawns it, so the output device opens ahead of the user's first play.
        h.prewarm();
        assert!(
            h.inner.player.lock().unwrap().is_some(),
            "prewarm spawns the actor once a library exists (device opens in the background)"
        );

        // Idempotent: a second prewarm does not respawn (would needlessly reopen the device).
        h.prewarm();
        assert!(h.inner.player.lock().unwrap().is_some());
    }

    #[test]
    fn locator_of_and_resolve_locators_round_trip_through_the_handle() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.wav"), wav(48_000, 96_000)).unwrap();
        std::fs::write(dir.path().join("b.wav"), wav(48_000, 96_000)).unwrap();

        let h = PlayerHandle::offline();
        h.open_folder(dir.path()).expect("open_folder");
        let id = h.views()[0].id;

        let loc = h.locator_of(id).expect("locator for a scanned track");
        match &loc {
            TrackLocator::Local { path } => {
                assert!(path.ends_with("a.wav") || path.ends_with("b.wav"));
            }
            TrackLocator::Remote { .. } => panic!("a local scan must yield a Local locator"),
        }

        let resolved = h.resolve_locators(&[loc]);
        assert_eq!(
            resolved,
            vec![Some(id)],
            "locator resolves back to the same id"
        );

        // An id with no library yet (or a path that was never scanned) falls
        // through to None on both ends of the round trip.
        let empty = PlayerHandle::offline();
        assert_eq!(empty.locator_of(id), None);
        let missing = TrackLocator::Local {
            path: "D:/nope/gone.flac".into(),
        };
        assert_eq!(h.resolve_locators(&[missing]), vec![None]);
    }

    /// Same-title albums in two folders get two identities; CD1/CD2 of one album
    /// get one; an unresolvable id falls back to the title-only identity.
    ///
    /// Path inference now fills a missing album title from the folder name (fill-
    /// missing-only: a real tag would win), so these untagged fixtures no longer
    /// carry the empty album title the original test pinned. To keep testing the
    /// SAME-title case, the two editions are the same album folder name
    /// (`Greatest Hits`) under two different parents: the folder path, not the
    /// (now equal) inferred title, is what keeps their identities apart. The
    /// `Box` disc folders still infer one album (`Box`) and fold to one identity.
    #[test]
    fn album_identities_tell_same_title_editions_apart_and_join_disc_folders() {
        let dir = tempfile::tempdir().expect("tempdir");
        for rel in [
            "Edition One/Greatest Hits/01.wav",
            "Edition Two/Greatest Hits/01.wav",
            "Box/CD1/01.wav",
            "Box/CD2/01.wav",
        ] {
            let p = dir.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, wav(48_000, 96_000)).unwrap();
        }
        let h = PlayerHandle::offline();
        h.open_folder(dir.path()).expect("open_folder");
        let id_of = |suffix: &str| {
            h.views()
                .iter()
                .map(|t| t.id)
                .find(|&id| {
                    matches!(h.locator_of(id), Some(TrackLocator::Local { path }) if path.ends_with(suffix))
                })
                .unwrap_or_else(|| panic!("no track at {suffix}"))
        };
        // Both editions infer the SAME album title (`Greatest Hits`, from the
        // shared album-folder name); `Box/CD1` and `Box/CD2` both infer `Box`.
        let (a, b) = (
            id_of("Edition One/Greatest Hits/01.wav"),
            id_of("Edition Two/Greatest Hits/01.wav"),
        );
        let (c1, c2) = (id_of("Box/CD1/01.wav"), id_of("Box/CD2/01.wav"));
        let keys = h.album_identities(&[
            (a, "Greatest Hits"),
            (b, "Greatest Hits"),
            (c1, "Box"),
            (c2, "Box"),
        ]);
        assert_ne!(keys[0], keys[1], "two same-title editions, two identities");
        assert_eq!(keys[2], keys[3], "CD1 and CD2 are one album");
        assert!(keys.iter().all(|k| !is_unlocated_album_identity_key(k)));
        assert_eq!(
            PlayerHandle::offline().album_identities(&[(a, "Greatest Hits")]),
            vec![unlocated_album_identity_key("Greatest Hits")],
            "no library: the title-only fallback"
        );
    }

    /// An id whose track carries another album title (the caller's id is from a
    /// library snapshot the host has since replaced) must not be attributed to
    /// that title: it falls back to the title-only identity instead.
    #[test]
    fn album_identities_fall_back_when_the_id_names_another_album() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path().join("Hits A/01.wav");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, wav(48_000, 96_000)).unwrap();
        let h = PlayerHandle::offline();
        h.open_folder(dir.path()).expect("open_folder");
        let id = h.views()[0].id;
        assert_eq!(
            h.album_identities(&[(id, "Greatest Hits")]),
            vec![unlocated_album_identity_key("Greatest Hits")]
        );
    }

    /// The playlist's greyed "unavailable" state is UNIVERSAL, not remote-only:
    /// disabling a LOCAL source makes its tracks' durable locators resolve to
    /// None (→ the greyed row), exactly like a disabled/offline remote, and
    /// re-enabling restores them. A playlist entry for a track whose source is
    /// turned off (or whose drive is unplugged) must grey out, never silently
    /// vanish or resolve to a different song. Pairs with the remote case in
    /// `remote::tests::a_remote_track_locator_round_trips_and_greys_out_when_the_remote_is_disabled`.
    #[test]
    fn a_local_track_locator_greys_out_when_its_source_is_disabled() {
        let a = folder_with("locator_disable", &["a1.wav", "a2.wav"]);
        let real = a.path().to_path_buf();

        let h = PlayerHandle::offline();
        h.set_sources(&[(real.clone(), true)]).unwrap();
        let id = h.views()[0].id;

        // What a playlist stores for this local track.
        let loc = h
            .locator_of(id)
            .expect("a scanned local track yields a durable locator");
        assert_eq!(
            h.resolve_locators(std::slice::from_ref(&loc)),
            vec![Some(id)],
            "the local locator resolves while its source is enabled"
        );

        // Disable the source: its tracks leave the aggregate, so the locator
        // resolves to None, the playlist greys it, same as a disabled remote.
        h.set_folder_enabled(&real, false).unwrap();
        assert_eq!(
            h.resolve_locators(std::slice::from_ref(&loc)),
            vec![None],
            "a disabled local source's track locator resolves to None (greyed/unavailable)"
        );

        // Re-enable: it resolves again.
        h.set_folder_enabled(&real, true).unwrap();
        assert_eq!(
            h.resolve_locators(std::slice::from_ref(&loc)),
            vec![Some(id)],
            "re-enabling the source restores resolution"
        );
    }

    #[test]
    fn subscribe_receives_now_playing_tick() {
        use soul_player_backend::PlayState;
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.wav"), wav(48_000, 96_000)).unwrap();
        std::fs::write(dir.path().join("b.wav"), wav(48_000, 96_000)).unwrap();

        let h = PlayerHandle::offline();
        let (tx, rx) = mpsc::channel::<Event>();
        h.subscribe(move |ev| {
            let _ = tx.send(ev);
        });
        h.open_folder(dir.path()).expect("open_folder");

        // Wait (bounded) for a Tick showing track 0 playing.
        let deadline = Duration::from_secs(5);
        let mut saw_playing = false;
        while let Ok(ev) = rx.recv_timeout(deadline) {
            if let Event::Tick(t) = ev
                && t.now_playing_id == Some(0)
                && t.state == PlayState::Playing
            {
                saw_playing = true;
                break;
            }
        }
        assert!(saw_playing, "never observed track 0 playing via subscribe");
    }

    /// Wait (bounded by WALL-CLOCK, so a continuous tick stream can't spin this
    /// forever) for a `Tick` the predicate accepts. Returns the matching tick.
    fn wait_for_tick(
        rx: &std::sync::mpsc::Receiver<Event>,
        pred: impl Fn(&Tick) -> bool,
    ) -> Option<Tick> {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Event::Tick(t)) if pred(&t) => return Some(t),
                Ok(_) => {}
                Err(_) => {}
            }
        }
        None
    }

    #[test]
    fn open_folder_plays_reports_duration_and_forwards_seek() {
        use soul_player_backend::PlayState;
        use std::sync::mpsc;

        // open_folder → play → seek → event, end to end through the handle. The
        // offline (NullSink) pump is unthrottled, so exact post-seek POSITION
        // isn't deterministically observable here (a track plays to EOF within one
        // ~8 Hz tick, and a load transitions the deck to Playing regardless of a
        // pre-load pause), that precision is covered deterministically in the
        // backend (tests/seek_audit.rs + driver's seek_clamps_at_track_bounds).
        // What IS robustly observable, and what this asserts, is the host wiring:
        // open_folder spawns the actor, playback starts, a Tick carries the
        // correct DURATION (the seek-bar denominator), and a Seek sent through the
        // handle flows handle → actor → deck without breaking the event stream.
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.wav"), wav(48_000, 48_000 * 10)).unwrap(); // 10 s

        let h = PlayerHandle::offline();
        let (tx, rx) = mpsc::channel::<Event>();
        h.subscribe(move |ev| {
            let _ = tx.send(ev);
        });
        h.open_folder(dir.path()).expect("open_folder");

        // A Tick must show track 0 playing with a ~10 s duration (decoder length,
        // or the library-tag fallback the actor applies). Duration is
        // timing-independent, so this is deterministic despite the fast pump.
        let playing = wait_for_tick(&rx, |t| {
            t.now_playing_id == Some(0) && t.state == PlayState::Playing
        });
        let t = playing.expect("never observed track 0 playing");
        let dur = t.duration_secs.expect("playing tick carries a duration");
        assert!(
            (dur - 10.0).abs() < 0.3,
            "tick duration {dur:.3}s is not ~10 s (the seek-bar denominator)"
        );

        // Forward a Seek through the handle and confirm the actor stays live
        // (still emitting events), i.e. the handle → actor → apply_command(Seek)
        // path neither panics nor deadlocks the event fan-out.
        h.send(Command::Seek { secs: 3.0 });
        let still_alive = wait_for_tick(&rx, |_| true);
        assert!(
            still_alive.is_some(),
            "no events after Seek, the handle→actor command path stalled"
        );
    }

    // --- multi-source watched folders ---

    fn folder_with(name: &str, wavs: &[&str]) -> tempfile::TempDir {
        let d = tempfile::Builder::new().prefix(name).tempdir().unwrap();
        for w in wavs {
            std::fs::write(d.path().join(w), wav(48_000, 96_000)).unwrap();
        }
        d
    }

    /// The configured-but-unreachable roots of a `WatchUpdate`, in order, the
    /// new-shape equivalent of the removed `WatchUpdate::unavailable` field.
    fn unavailable_of(up: &WatchUpdate) -> Vec<PathBuf> {
        up.sources
            .iter()
            .filter(|s| !s.available)
            .map(|s| s.path.clone())
            .collect()
    }

    #[test]
    fn set_folders_aggregates_multiple_sources() {
        let a = folder_with("src_a", &["a1.wav"]);
        let b = folder_with("src_b", &["b1.wav", "b2.wav"]);

        let h = PlayerHandle::offline();
        let up = h
            .set_folders(&[a.path().to_path_buf(), b.path().to_path_buf()])
            .unwrap();
        assert_eq!(up.views.len(), 3, "1 from a + 2 from b aggregate");
        assert!(unavailable_of(&up).is_empty(), "both roots are reachable");
        assert_eq!(
            h.watched_folders(),
            vec![a.path().to_path_buf(), b.path().to_path_buf()]
        );
        assert_eq!(h.views().len(), 3, "views() reflects the union");
    }

    #[test]
    fn album_side_views_returns_the_front_image_for_a_staged_album() {
        let dir = tempfile::Builder::new()
            .prefix("host_side_views")
            .tempdir()
            .unwrap();
        // The album lives in a SUBfolder of the scan root (a side file at the scan
        // root itself is never attributed).
        let album = dir.path().join("Album");
        std::fs::create_dir(&album).unwrap();
        std::fs::write(album.join("a.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(album.join("front.jpg"), b"jpeg").unwrap();

        let h = PlayerHandle::offline();
        h.set_sources(&[(dir.path().to_path_buf(), true)]).unwrap();
        let album_ref = h
            .views()
            .into_iter()
            .find_map(|v| v.album_ref)
            .expect("the staged album has a durable ref");

        let views = h.album_side_views(album_ref);
        let front = views
            .iter()
            .find(|v| v.role == SideRole::Front)
            .expect("front image");
        assert_eq!(front.kind, SideKind::Image);
        assert!(front.name.ends_with("front.jpg"));
    }

    /// Stage a temp library whose one album holds a tiny `front.jpg` and `back.png`
    /// (beside a track so the scan attributes them as side files). Returns the live
    /// handle, the album ref, and the `TempDir` kept alive so the on-disk side files
    /// survive a later byte read.
    fn host_with_one_album_and_a_front_image() -> (PlayerHandle, AlbumUidRef, tempfile::TempDir) {
        let dir = tempfile::Builder::new()
            .prefix("host_side_bytes")
            .tempdir()
            .unwrap();
        let album = dir.path().join("Album");
        std::fs::create_dir(&album).unwrap();
        std::fs::write(album.join("a.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(album.join("front.jpg"), b"\xff\xd8\xff\xe0 tiny jpeg").unwrap();
        std::fs::write(album.join("back.png"), b"\x89PNG tiny png").unwrap();

        let h = PlayerHandle::offline();
        h.set_sources(&[(dir.path().to_path_buf(), true)]).unwrap();
        let album_ref = h
            .views()
            .into_iter()
            .find_map(|v| v.album_ref)
            .expect("the staged album has a durable ref");
        (h, album_ref, dir)
    }

    #[test]
    fn side_bytes_reads_a_local_side_image_and_reports_its_mime() {
        let (host, album, _dir) = host_with_one_album_and_a_front_image();
        let views = host.album_side_views(album);
        let front = views
            .iter()
            .find(|v| v.name.ends_with("front.jpg"))
            .expect("front.jpg is listed");

        let got = host
            .side_bytes(album, front.index)
            .expect("front image bytes");
        assert_eq!(got.mime, "image/jpeg");
        assert!(!got.bytes.is_empty());
        assert_eq!(
            got.bytes, b"\xff\xd8\xff\xe0 tiny jpeg",
            "the exact on-disk bytes are returned"
        );

        // The mime hint tracks the side file's container (here, its extension).
        let back = views
            .iter()
            .find(|v| v.name.ends_with("back.png"))
            .expect("back.png is listed");
        assert_eq!(
            host.side_bytes(album, back.index).unwrap().mime,
            "image/png"
        );
    }

    #[test]
    fn side_bytes_errs_for_an_out_of_range_index() {
        let (host, album, _dir) = host_with_one_album_and_a_front_image();
        assert!(host.side_bytes(album, 999).is_err());
    }

    #[test]
    fn side_thumb_is_remote_only_for_a_local_album() {
        let (host, album, _dir) = host_with_one_album_and_a_front_image();
        let views = host.album_side_views(album);
        let front = views
            .iter()
            .find(|v| v.name.ends_with("front.jpg"))
            .expect("front.jpg is listed");
        // A local album has no server to render a thumbnail: side_thumb is a clean Err,
        // so the decode worker falls back to side_bytes + a local decode.
        let err = host
            .side_thumb(album, front.index, 256)
            .expect_err("side_thumb has no local source");
        assert!(
            format!("{err:#}").contains("remote-only"),
            "rejected as remote-only, got: {err:#}"
        );
        // The local byte reader still works for the same side (no regression).
        assert!(host.side_bytes(album, front.index).is_ok());
    }

    #[test]
    fn cover_thumb_is_remote_only_for_a_local_album() {
        let (host, album, _dir) = host_with_one_album_and_a_front_image();
        // A local album's cover is read from the file / a folder image, not a server:
        // cover_thumb is a clean Err, so the album card falls back to the embedded /
        // generated cover path.
        let err = host
            .cover_thumb(album, 256)
            .expect_err("cover_thumb has no local source");
        assert!(
            format!("{err:#}").contains("remote-only"),
            "rejected as remote-only, got: {err:#}"
        );
    }

    #[test]
    fn side_bytes_errs_when_a_side_file_exceeds_the_cap_without_reading_it() {
        let dir = tempfile::Builder::new()
            .prefix("host_side_cap")
            .tempdir()
            .unwrap();
        let album = dir.path().join("Album");
        std::fs::create_dir(&album).unwrap();
        std::fs::write(album.join("a.wav"), wav(48_000, 48_000)).unwrap();
        // An oversized side file: its logical size is set just past the cap via
        // `set_len`, so the test writes no gigabytes, and `side_bytes` must reject it
        // on the index-recorded size BEFORE ever reading the bytes.
        let big = std::fs::File::create(album.join("big.jpg")).unwrap();
        big.set_len(MAX_SIDE_BYTES + 1).unwrap();
        drop(big);

        let h = PlayerHandle::offline();
        h.set_sources(&[(dir.path().to_path_buf(), true)]).unwrap();
        let album_ref = h
            .views()
            .into_iter()
            .find_map(|v| v.album_ref)
            .expect("the staged album has a durable ref");
        let idx = h
            .album_side_views(album_ref)
            .into_iter()
            .find(|v| v.name.ends_with("big.jpg"))
            .expect("big.jpg is listed")
            .index;

        let err = h
            .side_bytes(album_ref, idx)
            .expect_err("an over-cap side file is rejected");
        assert!(
            format!("{err:#}").contains("too large"),
            "rejected by the size cap, not a read error: {err:#}"
        );
    }

    /// A rescan whose `cfg` snapshot is stale (a source was removed after the scan
    /// started, so the live `folders` no longer match) must NOT commit its result,
    /// or it would resurrect the removed source. The config-change rescan owns the
    /// commit; the stale one bails.
    #[test]
    fn a_rescan_whose_config_changed_mid_scan_does_not_commit_stale_sources() {
        let a = folder_with("src_a", &["a1.wav"]);
        let x = folder_with("src_x", &["x1.wav"]);

        let h = PlayerHandle::offline();
        // Live, committed config: just [a].
        h.set_folders(&[a.path().to_path_buf()]).unwrap();
        assert_eq!(
            h.views().len(),
            1,
            "the committed library holds only a's track"
        );

        // A scan whose snapshot still held x (as if x was removed mid-scan). The
        // live folders are now just [a], so committing x's bytes would resurrect
        // the removed source. The staleness guard must skip the commit.
        let stale_cfg = vec![
            FolderConfig {
                source: SourceRef::Path(a.path().to_path_buf()),
                enabled: true,
            },
            FolderConfig {
                source: SourceRef::Path(x.path().to_path_buf()),
                enabled: true,
            },
        ];
        let report = h.rescan_build(stale_cfg, None, None).unwrap();

        assert_eq!(
            h.views().len(),
            1,
            "the stale scan did not commit x: the live library still holds only a"
        );
        assert_eq!(
            h.watched_folders(),
            vec![a.path().to_path_buf()],
            "the configured set is untouched by the stale scan"
        );
        assert_eq!(
            report.update.views.len(),
            1,
            "the report reflects the current committed state, not the stale scan"
        );
    }

    #[test]
    fn set_folders_skips_unavailable_and_keeps_them_for_self_heal() {
        let a = folder_with("src_ok", &["a.wav"]);
        let missing = a.path().join("does-not-exist");

        let h = PlayerHandle::offline();
        let up = h
            .set_folders(&[a.path().to_path_buf(), missing.clone()])
            .unwrap();
        assert_eq!(up.views.len(), 1, "only the reachable folder scanned");
        assert_eq!(
            unavailable_of(&up),
            vec![missing.clone()],
            "the missing root is reported"
        );
        // Kept in the set so it re-aggregates when it returns, never dropped.
        assert_eq!(h.watched_folders(), vec![a.path().to_path_buf(), missing]);
    }

    #[test]
    fn all_unavailable_yields_empty_library_not_error() {
        let base = tempfile::tempdir().unwrap();
        let m1 = base.path().join("gone1");
        let m2 = base.path().join("gone2");
        let h = PlayerHandle::offline();
        let up = h.set_folders(&[m1.clone(), m2.clone()]).unwrap();
        assert!(up.views.is_empty());
        assert_eq!(unavailable_of(&up), vec![m1.clone(), m2.clone()]);
        assert_eq!(h.watched_folders(), vec![m1, m2]);
    }

    #[test]
    fn caches_snapshot_and_seed_round_trip_for_warm_startup() {
        let a = folder_with("warm_a", &["a1.wav", "a2.wav"]);
        let aroot = a.path().to_path_buf();

        // A cold scan populates the per-source cache; the snapshot holds it.
        let h = PlayerHandle::offline();
        let up = h.set_sources(&[(aroot.clone(), true)]).unwrap();
        assert_eq!(up.views.len(), 2);
        let snap = h.caches_snapshot();
        assert_eq!(
            snap.get(&aroot).map(super::ScanCache::len),
            Some(2),
            "snapshot carries the scanned root's warm cache (both files)"
        );

        // A fresh handle SEEDED with that snapshot scans the same tree → identical
        // views (the persistence → warm-startup round trip), and keeps the cache.
        let h2 = PlayerHandle::offline();
        h2.seed_caches(snap);
        let up2 = h2.set_sources(&[(aroot.clone(), true)]).unwrap();
        assert_eq!(
            up2.views.iter().map(|v| v.id).collect::<Vec<_>>(),
            up.views.iter().map(|v| v.id).collect::<Vec<_>>(),
            "warm rescan from a seeded cache lists the same tracks"
        );
        assert_eq!(
            h2.caches_snapshot().get(&aroot).map(super::ScanCache::len),
            Some(2),
            "seeded cache survives the rescan and stays warm"
        );
    }

    /// Warm-start: `publish_index_bytes` makes the restored library browsable from the
    /// persisted `.soulidx` bytes WITHOUT reading any audio files, so the next launch can
    /// show it before the rescan runs. Proven by DELETING the files first: a genuine read
    /// would now find nothing, so the three tracks can only come from the persisted bytes.
    #[test]
    fn publish_index_bytes_shows_the_library_without_scanning() {
        let a = folder_with("warm_publish", &["a1.wav", "a2.wav", "a3.wav"]);
        let aroot = a.path().to_path_buf();

        let h = PlayerHandle::offline();
        let up = h.set_sources(&[(aroot.clone(), true)]).unwrap();
        assert_eq!(up.views.len(), 3);
        let bytes = h.local_index_bytes();
        assert_eq!(bytes.len(), 1, "one local root's baked index");

        // Delete the audio: a warm publish reads NOTHING from disk.
        for f in &["a1.wav", "a2.wav", "a3.wav"] {
            std::fs::remove_file(aroot.join(f)).unwrap();
        }

        let h2 = PlayerHandle::offline();
        h2.configure_sources(&[(aroot, true)]);
        let views = h2.publish_index_bytes(bytes);
        assert_eq!(
            views.iter().map(|v| v.id).collect::<Vec<_>>(),
            up.views.iter().map(|v| v.id).collect::<Vec<_>>(),
            "warm publish lists the same tracks a scan did, reading no audio files"
        );
        assert_eq!(
            h2.views().len(),
            3,
            "the published library is live for browsing"
        );
    }

    /// An unreadable / wrong-version blob (e.g. a cache from before an app format bump) is
    /// skipped, never published as an empty catalog that would blank the source on screen.
    #[test]
    fn publish_index_bytes_skips_an_unreadable_stale_blob() {
        let h = PlayerHandle::offline();
        let views =
            h.publish_index_bytes(vec![(PathBuf::from("/does/not/matter"), vec![1, 2, 3, 4])]);
        assert!(
            views.is_empty(),
            "an unreadable blob yields no published library"
        );
        assert!(h.views().is_empty(), "nothing was published");
    }

    #[test]
    fn configure_sources_seeds_the_set_without_scanning() {
        let a = folder_with("cfg_a", &["a1.wav", "a2.wav"]);
        let aroot = a.path().to_path_buf();
        let h = PlayerHandle::offline();

        // Configure WITHOUT scanning: the source is listed (available, count 0) so the
        // window can paint the Sources list immediately, but no library is built yet.
        h.configure_sources(&[(aroot.clone(), true)]);
        let srcs = h.sources();
        assert_eq!(srcs.len(), 1, "the configured source is listed at once");
        assert_eq!(srcs[0].path, aroot);
        assert!(srcs[0].enabled && srcs[0].available);
        assert_eq!(srcs[0].track_count, 0, "no scan yet → count 0 (loading)");
        assert!(
            h.views().is_empty(),
            "configure_sources does NOT scan, the library stays empty until rescan"
        );
        assert_eq!(h.watched_folders(), vec![aroot]);

        // The deferred (off-thread) scan then folds in the real tracks + counts.
        let up = h.rescan_sources().expect("rescan");
        assert_eq!(up.views.len(), 2, "the deferred scan folds the tracks in");
        assert_eq!(up.sources.len(), 1);
        assert_eq!(up.sources[0].track_count, 2);
    }

    #[test]
    fn configure_sources_dedups_by_path_preserving_order() {
        let a = folder_with("cfg_dedup", &["a.wav"]);
        let aroot = a.path().to_path_buf();
        let h = PlayerHandle::offline();
        // Duplicate path (second disabled) must not create a second entry; first wins.
        h.configure_sources(&[(aroot.clone(), true), (aroot.clone(), false)]);
        assert_eq!(h.watched_folders(), vec![aroot]);
        let srcs = h.sources();
        assert_eq!(srcs.len(), 1);
        assert!(srcs[0].enabled, "first occurrence wins the enabled flag");
    }

    #[test]
    fn is_noise_flags_junk_but_never_audio_art_or_dirs() {
        use super::is_noise;
        // Confirmed junk → noise (a batch of only these skips the rescan).
        assert!(is_noise(Path::new("/music/.DS_Store")));
        assert!(is_noise(Path::new("/music/Thumbs.db")));
        assert!(is_noise(Path::new("/music/desktop.ini")));
        assert!(
            is_noise(Path::new("/music/._song.flac")),
            "AppleDouble sidecar"
        );
        assert!(
            is_noise(Path::new("/music/track.flac.part")),
            "partial download"
        );
        assert!(is_noise(Path::new("/music/x.crdownload")));
        assert!(is_noise(Path::new("/music/.song.flac.swp")), "vim swap");
        assert!(is_noise(Path::new("/music/album.tmp")));
        // Real, library-relevant changes → NOT noise (never skip these).
        assert!(!is_noise(Path::new("/music/album/track.flac")));
        assert!(
            !is_noise(Path::new("/music/album/cover.jpg")),
            "art can matter"
        );
        assert!(!is_noise(Path::new("/music/album")), "a directory");
    }

    #[test]
    fn affected_roots_scopes_to_the_containing_roots() {
        use super::affected_roots;
        let r1 = PathBuf::from("/music/rock");
        let r2 = PathBuf::from("/music/jazz");
        let roots = vec![r1.clone(), r2];
        // A change under rock affects only rock.
        assert_eq!(
            affected_roots(&[PathBuf::from("/music/rock/album/x.flac")], &roots),
            std::iter::once(r1.clone()).collect()
        );
        // Changes under both affect both.
        assert_eq!(
            affected_roots(
                &[
                    PathBuf::from("/music/rock/x.flac"),
                    PathBuf::from("/music/jazz/y.flac"),
                ],
                &roots,
            )
            .len(),
            2
        );
        // A change outside every root affects none (→ nothing to re-read).
        assert!(affected_roots(&[PathBuf::from("/other/z.flac")], &roots).is_empty());
        // The root path itself (e.g. the folder deleted) counts as affecting it.
        assert_eq!(
            affected_roots(std::slice::from_ref(&r1), &roots),
            std::iter::once(r1).collect()
        );
        // A sibling that merely shares a name PREFIX is not "under" the root.
        assert!(affected_roots(&[PathBuf::from("/music/rockabilly/x.flac")], &roots).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn affected_roots_is_case_insensitive_on_windows() {
        use super::affected_roots;
        let r = PathBuf::from(r"C:\Music\Rock");
        assert_eq!(
            affected_roots(
                &[PathBuf::from(r"c:\music\ROCK\album\x.flac")],
                std::slice::from_ref(&r),
            ),
            std::iter::once(r).collect(),
            "a casing difference must not hide a real change"
        );
    }

    #[test]
    fn scoped_rescan_reuses_unaffected_roots_and_matches_a_full_rescan() {
        let a = folder_with("scoped_host_a", &["a1.wav"]);
        let b = folder_with("scoped_host_b", &["b1.wav", "b2.wav"]);
        let (aroot, broot) = (a.path().to_path_buf(), b.path().to_path_buf());
        let h = PlayerHandle::offline();

        // A full scan populates both roots (and the per-root byte cache a scoped
        // rescan reuses).
        let up = h.set_folders(&[aroot.clone(), broot.clone()]).unwrap();
        assert_eq!(up.views.len(), 3, "a1 + b1 + b2");

        // Change root A only, then rescan SCOPED to just A: B is rebuilt from its
        // cached bytes (not re-read), and the result still lists B's tracks, exactly
        // what a full rescan would produce.
        std::fs::write(aroot.join("a2.wav"), wav(48_000, 96_000)).unwrap();
        let affected: std::collections::HashSet<PathBuf> = std::iter::once(aroot.clone()).collect();
        let report = h.rescan_scoped(&affected).expect("scoped rescan");
        let (scoped, scan_events) = (report.update, report.scan_events);
        assert_eq!(
            scoped.views.len(),
            4,
            "A's new a2 folds in AND B's two tracks are kept (reused, not dropped)"
        );
        assert!(
            scan_events.is_empty(),
            "nothing deleted, moved, or relinked"
        );
        // Per-source counts match a full rescan of the same trees.
        let full = PlayerHandle::offline();
        let up_full = full.set_folders(&[aroot, broot]).unwrap();
        assert_eq!(
            scoped.views.len(),
            up_full.views.len(),
            "scoped == full track total"
        );
        assert_eq!(
            scoped
                .sources
                .iter()
                .map(|s| s.track_count)
                .collect::<Vec<_>>(),
            up_full
                .sources
                .iter()
                .map(|s| s.track_count)
                .collect::<Vec<_>>(),
            "scoped per-source counts == a full rescan"
        );
    }

    #[test]
    fn dropping_a_source_drops_its_cache() {
        let a = folder_with("drop_a", &["a.wav"]);
        let b = folder_with("drop_b", &["b.wav"]);
        let (aroot, broot) = (a.path().to_path_buf(), b.path().to_path_buf());

        let h = PlayerHandle::offline();
        h.set_folders(&[aroot.clone(), broot.clone()]).unwrap();
        assert_eq!(h.caches_snapshot().len(), 2, "both sources cached");

        // Remove b from the configured set → its cache is pruned; a stays warm.
        h.set_folders(std::slice::from_ref(&aroot)).unwrap();
        let snap = h.caches_snapshot();
        assert!(snap.contains_key(&aroot), "kept source stays cached");
        assert!(
            !snap.contains_key(&broot),
            "dropped source's cache is pruned"
        );
    }

    /// A scan that passes over files the build cannot decode must SAY so, with
    /// the reason, through the same event channel the deletion warning uses.
    ///
    /// The silent alternative is the actual user-facing bug: `.aac` rips that
    /// never appear look identical to a broken scan. A count alone is not enough
    /// either, the two reasons differ in what the user can do about them, so the
    /// per-extension reason has to survive the trip to the UI.
    #[test]
    fn a_scan_reports_the_files_it_skipped_with_the_reason() {
        let a = folder_with("warn_skip", &["a.wav"]);
        let aroot = a.path().to_path_buf();
        // A gated-decoder format (AAC, behind an opt-in feature, patent) and one
        // this build does not decode at all, so BOTH reasons are exercised.
        std::fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/tone.aac"),
            aroot.join("gated.aac"),
        )
        .expect("copy tone.aac");
        std::fs::write(aroot.join("old.wma"), b"not really wma").expect("write wma");
        // Not audio: must never be reported, or any library with cover art shows
        // a "skip" notice the user cannot act on.
        std::fs::write(aroot.join("cover.jpg"), b"jpeg").expect("write jpg");

        let h = PlayerHandle::offline();
        let events = Arc::new(Mutex::new(Vec::new()));
        {
            let ev = Arc::clone(&events);
            h.subscribe(move |e| ev.lock().expect("ev mutex").push(e));
        }
        h.set_sources(&[(aroot.clone(), true)]).unwrap();

        let skips: Vec<(PathBuf, Vec<SkippedGroup>)> = events
            .lock()
            .expect("ev mutex")
            .iter()
            .filter_map(|e| match e {
                Event::TracksSkipped { root, groups } => Some((root.clone(), groups.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(skips.len(), 1, "one notice for the one affected root");
        let (root, groups) = &skips[0];
        assert_eq!(root, &aroot);

        let by_ext = |ext: &str| groups.iter().find(|g| g.extension == ext);
        assert_eq!(
            by_ext("aac").map(|g| (g.count, g.reason)),
            Some((1, SkipReason::DecoderDisabled)),
            "AAC is skipped because this build's decoder is gated off, a \
             different build would play it, and the notice must say so"
        );
        assert_eq!(
            by_ext("wma").map(|g| (g.count, g.reason)),
            Some((1, SkipReason::UnsupportedFormat))
        );
        assert!(
            by_ext("jpg").is_none(),
            "a cover image is not audio and must never be reported"
        );
    }

    /// The complement: a library this build fully decodes must emit NO skip
    /// notice at all. Without this, a notice that fires unconditionally (or on an
    /// empty group list) would still pass the test above while nagging every user.
    #[test]
    fn a_fully_decodable_library_reports_no_skips() {
        let a = folder_with("warn_noskip", &["a.wav", "b.wav"]);
        let h = PlayerHandle::offline();
        let events = Arc::new(Mutex::new(Vec::new()));
        {
            let ev = Arc::clone(&events);
            h.subscribe(move |e| ev.lock().expect("ev mutex").push(e));
        }
        h.set_sources(&[(a.path().to_path_buf(), true)]).unwrap();
        assert!(
            events
                .lock()
                .expect("ev mutex")
                .iter()
                .all(|e| !matches!(e, Event::TracksSkipped { .. })),
            "nothing was skipped, so nothing should be reported"
        );
    }

    /// Collect every `(root, count)` for one `Event` variant from the capture.
    fn events_of(
        events: &Arc<Mutex<Vec<Event>>>,
        pick: impl Fn(&Event) -> Option<(PathBuf, usize)>,
    ) -> Vec<(PathBuf, usize)> {
        events
            .lock()
            .expect("ev mutex")
            .iter()
            .filter_map(pick)
            .collect()
    }

    #[test]
    #[allow(non_snake_case, reason = "the test name mirrors the Event variant")]
    fn a_delete_emits_TracksMissing() {
        let a = folder_with("warn_del", &["a.wav", "b.wav"]);
        let aroot = a.path().to_path_buf();
        let h = PlayerHandle::offline();
        let events = Arc::new(Mutex::new(Vec::new()));
        {
            let ev = Arc::clone(&events);
            h.subscribe(move |e| ev.lock().expect("ev mutex").push(e));
        }

        // A cold first scan caches both files and reports nothing missing.
        h.set_sources(&[(aroot.clone(), true)]).unwrap();
        assert!(
            events
                .lock()
                .expect("ev mutex")
                .iter()
                .all(|e| !matches!(e, Event::TracksMissing { .. })),
            "a cold first scan (no prior cache) reports nothing missing"
        );

        // Delete one file, rescan warm → exactly one TracksMissing for the root.
        std::fs::remove_file(a.path().join("a.wav")).unwrap();
        h.set_sources(&[(aroot.clone(), true)]).unwrap();
        let missing = events_of(&events, |e| match e {
            Event::TracksMissing { root, count } => Some((root.clone(), *count)),
            _ => None,
        });
        assert_eq!(
            missing,
            vec![(aroot, 1)],
            "exactly one missing-files notice, carrying the right root and count"
        );
    }

    #[test]
    #[allow(non_snake_case, reason = "the test name mirrors the Event variant")]
    fn a_rename_emits_TracksMoved_not_TracksMissing() {
        let a = folder_with("warn_move", &["a.wav", "b.wav"]);
        let aroot = a.path().to_path_buf();
        let h = PlayerHandle::offline();
        let events = Arc::new(Mutex::new(Vec::new()));
        {
            let ev = Arc::clone(&events);
            h.subscribe(move |e| ev.lock().expect("ev mutex").push(e));
        }
        h.set_sources(&[(aroot.clone(), true)]).unwrap();
        // Rename a file in place: same content, new path → a MOVE (uid carried), not
        // a deletion. The scan matches it by content and keeps its uid.
        std::fs::rename(a.path().join("a.wav"), a.path().join("renamed.wav")).unwrap();
        h.set_sources(&[(aroot.clone(), true)]).unwrap();
        let moved = events_of(&events, |e| match e {
            Event::TracksMoved { root, count } => Some((root.clone(), *count)),
            _ => None,
        });
        assert_eq!(
            moved,
            vec![(aroot, 1)],
            "the rename is reported as one move"
        );
        assert!(
            events
                .lock()
                .expect("ev mutex")
                .iter()
                .all(|e| !matches!(e, Event::TracksMissing { .. })),
            "a rename must NOT report the file as missing"
        );
    }

    #[test]
    #[allow(non_snake_case, reason = "the test name mirrors the Event variant")]
    fn a_restore_emits_TracksRelinked() {
        let a = folder_with("warn_relink", &["a.wav", "b.wav"]);
        let aroot = a.path().to_path_buf();
        let bytes = std::fs::read(a.path().join("a.wav")).unwrap();
        let h = PlayerHandle::offline();
        let events = Arc::new(Mutex::new(Vec::new()));
        {
            let ev = Arc::clone(&events);
            h.subscribe(move |e| ev.lock().expect("ev mutex").push(e));
        }
        // Scan, delete a.wav (it ghosts), scan again.
        h.set_sources(&[(aroot.clone(), true)]).unwrap();
        std::fs::remove_file(a.path().join("a.wav")).unwrap();
        h.set_sources(&[(aroot.clone(), true)]).unwrap();
        // Restore the SAME file (same content) and rescan → the ghost is relinked.
        std::fs::write(a.path().join("a.wav"), &bytes).unwrap();
        h.set_sources(&[(aroot.clone(), true)]).unwrap();
        let relinked = events_of(&events, |e| match e {
            Event::TracksRelinked { root, count } => Some((root.clone(), *count)),
            _ => None,
        });
        assert_eq!(
            relinked,
            vec![(aroot, 1)],
            "the restored file relinks its ghost"
        );
    }

    /// Build the paired-rename debounced event a `notify-debouncer-full` backend
    /// emits for a move it could stitch (Windows `RENAMED_OLD/NEW_NAME`, inotify
    /// cookie, macOS file-id): one `Modify(Name(Both))` carrying `[from, to]`.
    fn rename_both(from: &Path, to: &Path) -> DebouncedEvent {
        let ev = notify_debouncer_full::notify::Event::new(EventKind::Modify(ModifyKind::Name(
            RenameMode::Both,
        )))
        .add_path(from.to_path_buf())
        .add_path(to.to_path_buf());
        DebouncedEvent::new(ev, std::time::Instant::now())
    }

    /// Build the bare remove / create a watcher backend WITHOUT rename stitching
    /// reports for the two halves of a move (no `Both` event to pair them).
    fn fs_remove(path: &Path) -> DebouncedEvent {
        let ev = notify_debouncer_full::notify::Event::new(EventKind::Remove(
            notify_debouncer_full::notify::event::RemoveKind::File,
        ))
        .add_path(path.to_path_buf());
        DebouncedEvent::new(ev, std::time::Instant::now())
    }
    fn fs_create(path: &Path) -> DebouncedEvent {
        let ev = notify_debouncer_full::notify::Event::new(EventKind::Create(
            notify_debouncer_full::notify::event::CreateKind::File,
        ))
        .add_path(path.to_path_buf());
        DebouncedEvent::new(ev, std::time::Instant::now())
    }

    /// Live track count a `sources()` snapshot reports for one configured root.
    fn count_in(sources: &[SourceStatus], root: &Path) -> usize {
        sources
            .iter()
            .find(|s| s.path == *root)
            .map_or(0, |s| s.track_count)
    }

    /// A cross-root rename (a file dragged from root A into root B) reaches the
    /// debouncer as ONE `Modify(Name(Both))` carrying both paths. Distilling it must
    /// fold EACH end into the changed set so the scoped rescan re-reads A (which
    /// loses the file) AND B (which gains it); a hint that kept only one end would
    /// leave the other root stale.
    #[test]
    fn a_cross_root_rename_burst_scopes_both_roots() {
        let a = folder_with("xroot_a", &["a1.wav"]);
        let b = folder_with("xroot_b", &["b1.wav"]);
        let (aroot, broot) = (a.path().to_path_buf(), b.path().to_path_buf());
        let h = PlayerHandle::offline();
        h.set_folders(&[aroot.clone(), broot.clone()]).unwrap();
        let before = h.sources();
        assert_eq!(count_in(&before, &aroot), 1, "A starts with a1");
        assert_eq!(count_in(&before, &broot), 1, "B starts with b1");

        // Move a1 from A into B on disk, then hand the watcher the paired rename.
        let to = broot.join("a1.wav");
        std::fs::rename(aroot.join("a1.wav"), &to).unwrap();
        let events = [rename_both(&aroot.join("a1.wav"), &to)];
        let (changed, hint) = distill_burst(&events);

        // Distilling keeps BOTH ends and records the pair, so the scope spans A + B.
        assert!(
            changed.iter().any(|p| path_under(p, &aroot)),
            "the A end of the rename is in the changed set"
        );
        assert!(
            changed.iter().any(|p| path_under(p, &broot)),
            "the B end of the rename is in the changed set"
        );
        assert_eq!(hint.pairs.len(), 1, "one rename pair recorded");
        let want: std::collections::HashSet<PathBuf> =
            [aroot.clone(), broot.clone()].into_iter().collect();
        assert_eq!(
            affected_roots(&changed, &[aroot.clone(), broot.clone()]),
            want,
            "a cross-root rename scopes BOTH roots"
        );

        // Reacting to the burst rescans both: A drops the file, B picks it up.
        h.on_watch_burst(&changed, &hint);
        let after = h.sources();
        assert_eq!(count_in(&after, &aroot), 0, "A was rescanned: a1 left it");
        assert_eq!(count_in(&after, &broot), 2, "B was rescanned: it gained a1");
    }

    /// A rename WITHIN a root the rescan reconciles as a move (its ghost set comes
    /// back empty) is a non-event for the user: the library quietly follows the
    /// file, so the move/missing notice is suppressed. The suppression is a
    /// hint-driven calm on the TOAST only; the rescan still ran its full identity
    /// reconciliation (no file is lost, no ghost left behind).
    #[test]
    fn a_rename_only_burst_fully_matched_suppresses_the_missing_toast() {
        let a = folder_with("rename_calm", &["a.wav", "b.wav"]);
        let aroot = a.path().to_path_buf();
        let h = PlayerHandle::offline();
        let log = Arc::new(Mutex::new(Vec::new()));
        {
            let ev = Arc::clone(&log);
            h.subscribe(move |e| ev.lock().expect("ev mutex").push(e));
        }
        h.set_sources(&[(aroot.clone(), true)]).unwrap();

        // Rename a.wav -> renamed.wav in place; hand the watcher the paired rename.
        let from = aroot.join("a.wav");
        let to = aroot.join("renamed.wav");
        std::fs::rename(&from, &to).unwrap();
        let burst = [rename_both(&from, &to)];
        let (changed, hint) = distill_burst(&burst);
        assert!(hint.rename_only, "a pure rename burst is rename-only");
        h.on_watch_burst(&changed, &hint);

        // The rescan matched the rename fully: no ghost, library still two tracks.
        assert!(h.ghosts().is_empty(), "the rename left no ghost");
        assert_eq!(
            h.views().len(),
            2,
            "the track followed its rename, none lost"
        );
        // ...and because it matched fully, neither a moved nor a missing notice fired.
        let moved = events_of(&log, |e| match e {
            Event::TracksMoved { root, count } => Some((root.clone(), *count)),
            _ => None,
        });
        let missing = events_of(&log, |e| match e {
            Event::TracksMissing { root, count } => Some((root.clone(), *count)),
            _ => None,
        });
        assert!(
            moved.is_empty(),
            "a fully-matched rename raises no moved notice: {moved:?}"
        );
        assert!(
            missing.is_empty(),
            "a rename is not a loss, so no missing notice: {missing:?}"
        );
    }

    /// Without rename pairing from the watcher backend (the two halves of a move
    /// arrive as a bare remove + create, no `Both` event), the burst is not
    /// rename-only, so nothing is suppressed and correctness falls to the rescan's
    /// identity matching: it still recognizes the move (uid carried, reported once,
    /// nothing missing). The hint is an optimization, never the source of truth.
    #[test]
    fn without_rename_support_everything_still_works_via_matching() {
        let a = folder_with("no_rename_support", &["a.wav", "b.wav"]);
        let aroot = a.path().to_path_buf();
        let h = PlayerHandle::offline();
        let log = Arc::new(Mutex::new(Vec::new()));
        {
            let ev = Arc::clone(&log);
            h.subscribe(move |e| ev.lock().expect("ev mutex").push(e));
        }
        h.set_sources(&[(aroot.clone(), true)]).unwrap();

        let from = aroot.join("a.wav");
        let to = aroot.join("renamed.wav");
        std::fs::rename(&from, &to).unwrap();
        // No `Both` event: a backend without rename stitching reports a bare remove
        // + create, which carries no rename hint.
        let burst = [fs_remove(&from), fs_create(&to)];
        let (changed, hint) = distill_burst(&burst);
        assert!(
            !hint.rename_only,
            "an unpaired remove + create is not a rename hint"
        );
        assert!(
            hint.pairs.is_empty(),
            "no pair to record without a Both event"
        );
        h.on_watch_burst(&changed, &hint);

        // The rescan still matched the move by content: one moved notice, nothing
        // missing, no ghost, both tracks still present.
        assert!(
            h.ghosts().is_empty(),
            "matching recovered the move, no ghost"
        );
        assert_eq!(h.views().len(), 2, "no track lost");
        let moved = events_of(&log, |e| match e {
            Event::TracksMoved { root, count } => Some((root.clone(), *count)),
            _ => None,
        });
        let missing = events_of(&log, |e| match e {
            Event::TracksMissing { root, count } => Some((root.clone(), *count)),
            _ => None,
        });
        assert_eq!(
            moved,
            vec![(aroot, 1)],
            "the move is reported via matching, not via the (absent) hint"
        );
        assert!(missing.is_empty(), "no file was lost: {missing:?}");
    }

    /// Scan `root`, note the single track, then add a file that sorts before it so
    /// the next scan renumbers its id; returns `(handle, old_id, new_id)` for the
    /// SAME track (matched by its stable uid across the two bakes).
    fn renumbered_single_track(h: &PlayerHandle, root: &Path) -> (u32, u32) {
        std::fs::write(root.join("m.wav"), wav(48_000, 48_000)).unwrap();
        h.set_sources(&[(root.to_path_buf(), true)]).unwrap();
        let before = h.views();
        assert_eq!(before.len(), 1, "one track to start");
        let (old_id, old_uid) = (before[0].id, before[0].uid.expect("a stable uid"));
        // A file that sorts before "m.wav" renumbers m's volatile id.
        std::fs::write(root.join("a.wav"), wav(48_000, 24_000)).unwrap();
        h.set_sources(&[(root.to_path_buf(), true)]).unwrap();
        let new_id = h
            .views()
            .iter()
            .find(|v| v.uid == Some(old_uid))
            .expect("m is still present")
            .id;
        assert_ne!(new_id, old_id, "the insert must renumber m");
        (old_id, new_id)
    }

    #[test]
    fn a_library_swap_sends_a_remap_that_follows_the_song() {
        let dir = tempfile::Builder::new()
            .prefix("remap_wire")
            .tempdir()
            .unwrap();
        let root = dir.path().to_path_buf();
        // A recording handle captures the commands the swap sends (no live actor).
        let h = PlayerHandle::recording();
        let (old_id, new_id) = renumbered_single_track(&h, &root);
        let remap = h
            .recorded_commands()
            .into_iter()
            .rev()
            .find_map(|c| match c {
                Command::RemapIds(r) => Some(r),
                _ => None,
            })
            .expect("the swap sent a RemapIds command");
        assert_eq!(
            remap.get(old_id),
            Some(new_id),
            "[ADR 0013: docs/adr/0013-soulidx-durable-identity-and-remap.md] the remap follows \
             the song, not the stale id"
        );
    }

    #[test]
    fn remap_ids_translates_held_ids_across_a_swap() {
        let dir = tempfile::Builder::new()
            .prefix("remap_ids")
            .tempdir()
            .unwrap();
        let root = dir.path().to_path_buf();
        let h = PlayerHandle::offline();
        let (old_id, new_id) = renumbered_single_track(&h, &root);
        let map = h.remap_ids(&[old_id]);
        assert_eq!(
            map.get(&old_id),
            Some(&new_id),
            "remap_ids translates a held id to the new one for the same song"
        );
    }

    #[test]
    fn adding_a_source_while_playing_preserves_the_playing_tracks_id() {
        let dir_a = tempfile::Builder::new().prefix("scan_a").tempdir().unwrap();
        let dir_b = tempfile::Builder::new().prefix("scan_b").tempdir().unwrap();
        let a = dir_a.path().to_path_buf();
        let b = dir_b.path().to_path_buf();
        std::fs::write(a.join("song.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(b.join("other.wav"), wav(48_000, 24_000)).unwrap();

        let h = PlayerHandle::recording();
        h.set_sources(&[(a, true)]).unwrap();
        let id = h.views()[0].id;
        // Mark the song current (a real actor would be mid-stream on this id).
        h.send(Command::PlayContext {
            ids: vec![id],
            start: 0,
        });

        // Add a SECOND source while that song plays.
        h.add_folder(&b).unwrap();

        // The add's library swap sent a RemapIds; adding a source at a new source
        // index must NOT move the playing track's id -> it maps to itself.
        let remap = h
            .recorded_commands()
            .into_iter()
            .rev()
            .find_map(|c| match c {
                Command::RemapIds(r) => Some(r),
                _ => None,
            })
            .expect("the add-source swap sent a RemapIds");
        assert_eq!(
            remap.get(id),
            Some(id),
            "adding a source leaves the playing track's id untouched (same song)"
        );
        assert_eq!(
            h.views().len(),
            2,
            "both sources' tracks are present after the add"
        );
    }

    #[test]
    fn a_rescan_that_appends_after_the_playing_track_preserves_its_id() {
        let dir = tempfile::Builder::new()
            .prefix("scan_append")
            .tempdir()
            .unwrap();
        let root = dir.path().to_path_buf();
        // "a.wav" sorts first; it is the playing track.
        std::fs::write(root.join("a.wav"), wav(48_000, 48_000)).unwrap();

        let h = PlayerHandle::recording();
        h.set_sources(&[(root.clone(), true)]).unwrap();
        let id = h.views()[0].id;
        h.send(Command::PlayContext {
            ids: vec![id],
            start: 0,
        });

        // A rescan that adds a file sorting AFTER the playing track: the playing
        // track keeps its position (and id), the new file lands after it.
        std::fs::write(root.join("z.wav"), wav(48_000, 24_000)).unwrap();
        h.set_sources(&[(root, true)]).unwrap();

        let remap = h
            .recorded_commands()
            .into_iter()
            .rev()
            .find_map(|c| match c {
                Command::RemapIds(r) => Some(r),
                _ => None,
            })
            .expect("the rescan swap sent a RemapIds");
        assert_eq!(
            remap.get(id),
            Some(id),
            "appending a track after the playing one preserves its id (same song)"
        );
        assert_eq!(h.views().len(), 2, "the appended track is present");
    }

    /// A [`ScanStatePersister`] whose identity write ALWAYS fails, to exercise
    /// persist-before-publish: a bake that could not have its identity durably
    /// saved must not be published.
    struct FailingPersister;
    impl ScanStatePersister for FailingPersister {
        fn persist_identity(&self, _root: &Path, _identity: &Identity) -> std::io::Result<()> {
            Err(std::io::Error::other("disk full (test)"))
        }
        fn persist_metadata(&self, _root: &Path, _metadata: &Metadata) {}
    }

    /// The number of tracks the published library exposes: a published bake carries
    /// its tracks, a suppressed one shows empty.
    fn library_track_count(h: &PlayerHandle) -> usize {
        h.views().len()
    }

    /// Whether `root`'s move journal still holds lines (not truncated).
    fn journal_has_pending_lines(root: &Path) -> bool {
        std::fs::read(journal::path(root))
            .map(|b| !b.is_empty())
            .unwrap_or(false)
    }

    /// Whether `root`'s move journal records the `old/01.wav -> new/01.wav` pair.
    fn journal_records_the_move(root: &Path) -> bool {
        std::fs::read_to_string(journal::path(root))
            .map(|s| s.contains("old/01.wav\tnew/01.wav"))
            .unwrap_or(false)
    }

    /// A one-track library staged for an organizer in-root move: `old/01.wav`
    /// scanned into its own warm cache (so a uid is minted and preserved across the
    /// move). Returns the handle and the live tempdir (kept for the test's life).
    fn staged_library() -> (PlayerHandle, tempfile::TempDir) {
        let dir = tempfile::Builder::new()
            .prefix("staged_lib")
            .tempdir()
            .unwrap();
        let root = dir.path().to_path_buf();
        std::fs::create_dir_all(root.join("old")).unwrap();
        std::fs::write(root.join("old/01.wav"), wav(48_000, 96_000)).unwrap();
        let h = PlayerHandle::offline();
        h.set_sources(&[(root, true)]).unwrap();
        (h, dir)
    }

    /// Simulate the app's organizer applying an in-root move of `old/01.wav` to
    /// `new/01.wav`: hold the watcher's rescans for the duration, rename on disk,
    /// and record the move in the journal BEFORE the next scan reconciles it.
    fn organize_move_within_root(host: &PlayerHandle, root: &Path) {
        let roots = host.watched_folders();
        let _hold = host.hold_rescans(&roots);
        std::fs::create_dir_all(root.join("new")).unwrap();
        std::fs::rename(root.join("old/01.wav"), root.join("new/01.wav")).unwrap();
        journal::record(root, &[("old/01.wav", "new/01.wav")]).unwrap();
        // `_hold` drops here: no watcher is armed in this test, so it collected
        // nothing and the drop is a no-op (the explicit rescan below reconciles).
    }

    /// Poll `cond` for up to ~2 s (the journal truncate runs on a detached worker).
    fn wait_until(mut cond: impl FnMut() -> bool) -> bool {
        for _ in 0..200 {
            if cond() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        cond()
    }

    /// An in-root organizer move records the journal, and the next scan reconciles
    /// it so the track keeps its uid (no ghost + new uid churn), then truncates the
    /// journal once the identity is durable.
    #[test]
    fn an_in_root_move_records_the_journal_then_truncates_and_keeps_the_uid() {
        let (host, dir) = staged_library();
        let root = dir.path().to_path_buf();
        let uid = host
            .persistent_ref_of_path(&root.join("old/01.wav"))
            .expect("the staged track has a uid");

        organize_move_within_root(&host, &root);
        assert!(
            journal_records_the_move(&root),
            "the journal records (old, new) before the rescan"
        );

        host.rescan_sources().unwrap(); // consumes the journal + truncates it

        assert_eq!(
            host.persistent_ref_of_path(&root.join("new/01.wav")),
            Some(uid),
            "the moved track keeps its uid (journal reconciliation, not a fresh ghost+uid)"
        );
        assert!(
            host.persistent_ref_of_path(&root.join("old/01.wav"))
                .is_none(),
            "the old path no longer resolves"
        );
        assert!(
            wait_until(|| !journal_has_pending_lines(&root)),
            "the journal is truncated once the identity is persisted"
        );
    }

    /// Whether the active hold's dirty set holds `root`.
    fn hold_dirty_has(h: &PlayerHandle, root: &Path) -> bool {
        h.inner
            .rescan_hold
            .lock()
            .expect("rescan_hold mutex")
            .as_ref()
            .is_some_and(|s| s.dirty.contains(root))
    }

    /// Whether the active hold's dirty set is empty.
    fn hold_dirty_empty(h: &PlayerHandle) -> bool {
        h.inner
            .rescan_hold
            .lock()
            .expect("rescan_hold mutex")
            .as_ref()
            .is_some_and(|s| s.dirty.is_empty())
    }

    /// The core guarantee of [`PlayerHandle::hold_rescans`]: while held, a
    /// watcher-triggered rescan is DEFERRED (recorded as dirty, not run), and the
    /// guard's drop reconciles the deferred roots in exactly ONE scoped rescan,
    /// unless a committed rescan already cleared them (then the drop is a no-op).
    #[test]
    fn hold_rescans_defers_watcher_rescans_and_reconciles_once_on_drop() {
        let dir = folder_with("hold_rescans", &["a.wav"]);
        let root = dir.path().to_path_buf();
        let h = PlayerHandle::offline();
        h.set_sources(&[(root.clone(), true)]).unwrap();

        // Count the background-rescan broadcasts the drop fans out (as the watcher
        // would), so "exactly one scoped rescan on drop" is observable.
        let broadcasts = Arc::new(AtomicUsize::new(0));
        {
            let b = Arc::clone(&broadcasts);
            h.on_watch_update(move |_up| {
                b.fetch_add(1, Ordering::SeqCst);
            });
        }
        let affected: std::collections::HashSet<PathBuf> = std::iter::once(root.clone()).collect();

        // A hold is up: a watcher event is deferred (recorded dirty), not rescanned.
        {
            let _hold = h.hold_rescans(std::slice::from_ref(&root));
            assert!(
                h.defer_watch_if_held(&affected),
                "a watcher rescan is deferred while held"
            );
            assert!(
                hold_dirty_has(&h, &root),
                "the deferred root is recorded as dirty"
            );
            assert_eq!(
                broadcasts.load(Ordering::SeqCst),
                0,
                "nothing is rescanned or broadcast while held"
            );
        } // drop reconciles
        assert_eq!(
            broadcasts.load(Ordering::SeqCst),
            1,
            "the guard's drop runs exactly one scoped rescan for the deferred root"
        );

        // A committed rescan WHILE held clears the dirty set, so the drop is a no-op
        // (the organizer's own add_folder reconcile takes this path).
        let before = broadcasts.load(Ordering::SeqCst);
        {
            let _hold = h.hold_rescans(std::slice::from_ref(&root));
            assert!(h.defer_watch_if_held(&affected));
            assert!(hold_dirty_has(&h, &root), "deferred before the commit");
            h.rescan_sources().unwrap(); // a committed rescan_build clears dirty
            assert!(
                hold_dirty_empty(&h),
                "a committed rescan clears the hold's dirty set"
            );
        } // drop sees nothing dirty
        assert_eq!(
            broadcasts.load(Ordering::SeqCst),
            before,
            "with the dirty set cleared, the drop runs no redundant second rescan"
        );
    }

    #[test]
    fn a_failing_persister_keeps_old_bytes_and_leaves_the_journal() {
        let a = folder_with("persist_fail", &["a.wav"]);
        let root = a.path().to_path_buf();
        let h = PlayerHandle::offline().with_persister(Arc::new(FailingPersister));
        let events = Arc::new(Mutex::new(Vec::new()));
        {
            let ev = Arc::clone(&events);
            h.subscribe(move |e| ev.lock().expect("ev mutex").push(e));
        }

        // A move was recorded in the journal (as the organizer would), so the scan
        // reads it and produces a non-empty mark to (conditionally) truncate.
        journal::record(&root, &[("old/01.wav", "new/01.wav")]).unwrap();

        // First scan: the bake carries a's track + freshly minted uids, but the
        // identity write fails, so it is NOT published, the root shows empty.
        h.set_sources(&[(root.clone(), true)]).unwrap();
        let before = library_track_count(&h);
        assert_eq!(
            before, 0,
            "a failed-persist first scan publishes empty, not the unpersisted bake"
        );

        // Add another file and rescan: the identity write fails again.
        std::fs::write(root.join("b.wav"), wav(48_000, 96_000)).unwrap();
        h.rescan_sources().unwrap();

        assert_eq!(
            library_track_count(&h),
            before,
            "[ADR 0014: docs/adr/0014-persist-identity-before-publishing-a-bake.md] a bake \
             carrying unpersisted uids is NOT published"
        );
        assert!(
            events
                .lock()
                .expect("ev mutex")
                .iter()
                .any(|e| matches!(e, Event::LibraryStateNotSaved { .. })),
            "the UI is warned that the library state was not saved"
        );
        assert!(
            journal_has_pending_lines(&root),
            "the move journal is not truncated while the identity is unsaved"
        );
    }

    /// A [`ScanStatePersister`] that models an identity reset: a root is on record
    /// with a stale `source_uid` (as `roots.toml` keeps it after its `.identity`
    /// file is quarantined), but no durable identity remains ([`load_prior`] is the
    /// default `None`), so the host cold-scans it into a fresh namespace. Once a
    /// scan persists, it records that root's new uid, so a later (warm) rescan with
    /// the same uid is NOT a reset, exactly as the real `FileScanState` behaves via
    /// `roots.toml`.
    #[derive(Default)]
    struct ResetPersister {
        stale: u64,
        recorded: Mutex<std::collections::HashMap<PathBuf, u64>>,
    }
    impl ScanStatePersister for ResetPersister {
        fn persist_identity(&self, root: &Path, identity: &Identity) -> std::io::Result<()> {
            self.recorded
                .lock()
                .expect("recorded mutex")
                .insert(root.to_path_buf(), identity.source_uid());
            Ok(())
        }
        fn persist_metadata(&self, _root: &Path, _metadata: &Metadata) {}
        fn recorded_source_uid(&self, root: &Path) -> Option<u64> {
            Some(
                self.recorded
                    .lock()
                    .expect("recorded mutex")
                    .get(root)
                    .copied()
                    .unwrap_or(self.stale),
            )
        }
    }

    #[test]
    fn a_changed_source_uid_for_a_known_root_is_detected() {
        let a = folder_with("identity_reset", &["a.wav"]);
        let root = a.path().to_path_buf();
        // The persister still records an OLD source_uid for this root (its
        // `roots.toml` entry survived the identity being quarantined), but a cold
        // scan mints a fresh one.
        let h = PlayerHandle::offline().with_persister(Arc::new(ResetPersister {
            stale: 0xABCD_0000_0000_0001,
            ..Default::default()
        }));
        let events = Arc::new(Mutex::new(Vec::new()));
        {
            let ev = Arc::clone(&events);
            h.subscribe(move |e| ev.lock().expect("ev mutex").push(e));
        }

        // Cold scan: the fresh source_uid differs from the one on record -> reset.
        h.set_sources(&[(root.clone(), true)]).unwrap();
        let rebuilt = |events: &Arc<Mutex<Vec<Event>>>| -> usize {
            events
                .lock()
                .expect("ev mutex")
                .iter()
                .filter(|e| matches!(e, Event::LibraryIdentityRebuilt { root: r } if *r == root))
                .count()
        };
        assert_eq!(
            rebuilt(&events),
            1,
            "a scan whose source_uid differs from the record emits LibraryIdentityRebuilt"
        );

        // A plain warm rescan (the record now holds the fresh uid, so the scan's
        // uid matches it) is NOT a reset: no second notice.
        std::fs::write(root.join("b.wav"), wav(48_000, 96_000)).unwrap();
        h.rescan_sources().unwrap();
        assert_eq!(
            rebuilt(&events),
            1,
            "a normal rescan with an unchanged source_uid fires no further rebuild"
        );
    }

    #[test]
    fn on_scan_progress_reports_determinate_ticks_during_a_rescan() {
        let dir = folder_with("scanprog", &["a.wav", "b.wav", "c.wav"]);
        let root = dir.path().to_path_buf();
        let h = PlayerHandle::offline();

        let ticks: Arc<Mutex<Vec<Option<ScanProgress>>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let t = Arc::clone(&ticks);
            h.on_scan_progress(move |p| t.lock().expect("ticks mutex").push(p));
        }

        // A synchronous cold scan: progress fires on this thread during the call.
        h.set_sources(&[(root, true)]).unwrap();
        assert_eq!(h.views().len(), 3, "three tracks scanned");

        let ticks = ticks.lock().expect("ticks mutex");
        // The stream ends with exactly one terminal `None` (scan done).
        assert!(
            ticks.last().expect("at least one update").is_none(),
            "the stream ends with a terminal None"
        );
        assert_eq!(
            ticks.iter().filter(|p| p.is_none()).count(),
            1,
            "exactly one terminal None per rescan"
        );
        let extracting: Vec<ScanProgress> = ticks
            .iter()
            .filter_map(|p| *p)
            .filter(|p| p.phase == ScanPhase::Extracting)
            .collect();
        assert!(
            !extracting.is_empty(),
            "the rescan broadcast Extracting progress to the subscriber"
        );
        for p in &extracting {
            assert!(p.done <= p.total, "done {} <= total {}", p.done, p.total);
            assert_eq!(p.total, 3, "total is the extract count");
        }
        assert_eq!(
            extracting.last().map(|p| p.done),
            Some(3),
            "extraction finishes at done == total"
        );
    }

    #[test]
    fn watcher_reindexes_and_broadcasts_on_a_new_file() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let dir = folder_with("watch_live", &["a.wav"]);
        let root = dir.path().to_path_buf();
        let h = PlayerHandle::offline();
        let (tx, rx) = mpsc::channel();
        h.on_watch_update(move |up| {
            let _ = tx.send(up.views.len());
        });
        h.set_sources(&[(root.clone(), true)]).unwrap();
        assert_eq!(h.views().len(), 1, "one track before the change");

        h.start_watching();
        // Let the platform watcher arm (FSEvents/inotify setup) before the change,
        // so the create event isn't dropped on the floor.
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(root.join("b.wav"), wav(48_000, 96_000)).unwrap();

        // The debounced watcher should rescan and broadcast a 2-track library. Drain
        // any intermediate broadcast until the final count arrives (or time out).
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "watcher did not broadcast the new file within 20s"
            );
            match rx.recv_timeout(remaining) {
                Ok(2) => break,
                Ok(_) => continue, // an earlier broadcast in the burst, keep waiting
                Err(mpsc::RecvTimeoutError::Timeout) => panic!("watcher broadcast timed out"),
                Err(mpsc::RecvTimeoutError::Disconnected) => panic!("watch channel closed"),
            }
        }
        assert_eq!(h.views().len(), 2, "the live library now has both tracks");
    }

    #[test]
    fn start_watching_is_safe_with_no_or_unavailable_sources() {
        let h = PlayerHandle::offline();
        h.start_watching(); // no sources configured, must not panic
        let missing =
            std::env::temp_dir().join(format!("sas_watch_missing_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&missing);
        h.set_sources(&[(missing, true)]).unwrap();
        h.start_watching(); // an unavailable root, nothing to watch, must not panic
    }

    #[test]
    fn indexing_mode_resolves_bounded_thread_counts() {
        assert_eq!(
            IndexingMode::Gentle.resolve_threads(),
            2,
            "gentle is minimal parallelism"
        );
        let max = IndexingMode::Maximum.resolve_threads();
        assert!(
            (4..=32).contains(&max),
            "maximum oversubscribes but stays capped: {max}"
        );
        // Automatic samples live CPU load; whatever the load, it stays in range and
        // never above its ceiling.
        let auto = IndexingMode::Automatic.resolve_threads();
        assert!(
            (2..=32).contains(&auto),
            "automatic stays in [2, 32]: {auto}"
        );
        assert!(auto <= IndexingMode::Automatic.ceiling());
        assert_eq!(IndexingMode::Gentle.ceiling(), 2);
        assert!((4..=32).contains(&IndexingMode::Maximum.ceiling()));
    }

    #[test]
    fn threads_for_idle_is_bounded_and_monotonic() {
        // Always in [2, MAX_SCAN_THREADS], whatever the inputs (incl. out-of-range).
        for &cores in &[1usize, 2, 4, 8, 16, 64] {
            for &idle in &[-1.0_f32, 0.0, 0.25, 0.5, 0.75, 1.0, 2.0] {
                let t = threads_for_idle(cores, idle);
                assert!(
                    (2..=MAX_SCAN_THREADS).contains(&t),
                    "cores={cores} idle={idle} -> {t}"
                );
            }
        }
        // More idle headroom never means FEWER threads (monotonic non-decreasing).
        let busy = threads_for_idle(8, 0.0);
        let mid = threads_for_idle(8, 0.5);
        let idle = threads_for_idle(8, 1.0);
        assert!(
            busy <= mid && mid <= idle,
            "busy={busy} mid={mid} idle={idle}"
        );
        assert!(
            idle > busy,
            "a fully idle machine runs more threads than a pegged one"
        );
    }

    #[test]
    fn load_sampler_updates_the_target_then_stops_on_drop() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Instant;
        let ceiling = 16;
        let target = Arc::new(AtomicUsize::new(999)); // deliberately out-of-range
        {
            let _sampler = LoadSampler::spawn(Arc::clone(&target), ceiling);
            // Poll for the first real write: the ~200 ms sample interval plus thread
            // scheduling under parallel-test CPU load make a fixed sleep flaky, a
            // generous deadline doesn't.
            let deadline = Instant::now() + Duration::from_secs(5);
            let t = loop {
                let v = target.load(Ordering::Relaxed);
                if v != 999 {
                    break v;
                }
                assert!(
                    Instant::now() < deadline,
                    "the sampler never updated the target within 5s"
                );
                std::thread::sleep(Duration::from_millis(25));
            };
            assert!(
                (2..=ceiling).contains(&t),
                "the sampler wrote a bounded live target (<= ceiling), got {t}"
            );
        } // dropped here → stops + joins
        // After the sampler is gone the value is frozen (no further writes).
        let frozen = target.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            target.load(Ordering::Relaxed),
            frozen,
            "a dropped sampler stops writing the target"
        );
    }

    #[test]
    fn indexing_mode_config_tokens_round_trip() {
        for m in [
            IndexingMode::Automatic,
            IndexingMode::Maximum,
            IndexingMode::Gentle,
        ] {
            assert_eq!(
                IndexingMode::from_config(m.as_config()),
                m,
                "{m:?} round-trips"
            );
        }
        assert_eq!(
            IndexingMode::from_config("nonsense"),
            IndexingMode::Automatic,
            "an unknown/missing token defaults to Automatic"
        );
        assert_eq!(IndexingMode::default(), IndexingMode::Automatic);
    }

    #[test]
    fn set_indexing_mode_round_trips_on_the_handle() {
        let h = PlayerHandle::offline();
        assert_eq!(
            h.indexing_mode(),
            IndexingMode::Maximum,
            "the handle's own default is Maximum until the app restores the user's choice"
        );
        h.set_indexing_mode(IndexingMode::Gentle);
        assert_eq!(h.indexing_mode(), IndexingMode::Gentle);
    }

    #[test]
    fn add_and_remove_folder_reaggregate() {
        let a = folder_with("add_a", &["a.wav"]);
        let b = folder_with("add_b", &["b.wav"]);

        let h = PlayerHandle::offline();
        h.set_folders(&[a.path().to_path_buf()]).unwrap();
        assert_eq!(h.views().len(), 1);

        let up = h.add_folder(b.path()).unwrap();
        assert_eq!(up.views.len(), 2, "b's track added");
        assert_eq!(h.watched_folders().len(), 2);

        let up = h.remove_folder(a.path()).unwrap();
        assert_eq!(up.views.len(), 1, "only b remains");
        assert_eq!(h.watched_folders(), vec![b.path().to_path_buf()]);
    }

    #[test]
    fn track_ids_for_paths_finds_library_files_by_canonical_path() {
        let a = folder_with("open_paths", &["a.wav", "b.wav"]);
        let h = PlayerHandle::offline();
        h.set_folders(&[a.path().to_path_buf()]).unwrap();
        let a_wav = a.path().join("a.wav");
        // The same file through a `..` detour still resolves (Finder hands over real paths,
        // a launch argument may not be canonical).
        let detour = a
            .path()
            .join("..")
            .join(a.path().file_name().unwrap())
            .join("b.wav");
        let ids = h.track_ids_for_paths(&[a_wav, detour, a.path().join("missing.wav")]);
        assert!(ids[0].is_some() && ids[1].is_some(), "{ids:?}");
        assert_ne!(ids[0], ids[1], "two files, two ids");
        assert_eq!(ids[2], None, "not in the library");
    }

    #[test]
    fn set_folders_dedups_repeated_roots() {
        let a = folder_with("dedup", &["a.wav"]);
        let h = PlayerHandle::offline();
        let up = h
            .set_folders(&[a.path().to_path_buf(), a.path().to_path_buf()])
            .unwrap();
        assert_eq!(up.views.len(), 1, "a duplicate root is not scanned twice");
        assert_eq!(h.watched_folders(), vec![a.path().to_path_buf()]);
    }

    #[test]
    fn plays_a_track_located_on_a_second_source() {
        use std::sync::mpsc;
        use std::time::Duration;

        // Two sources; the 2nd track in the aggregated order belongs to source b
        // (untagged WAVs tie on sort key, so order is (source, local): a then b).
        let a = folder_with("play_a", &["a.wav"]);
        let b = folder_with("play_b", &["b.wav"]);

        let h = PlayerHandle::offline();
        let (tx, rx) = mpsc::channel::<Event>();
        h.subscribe(move |ev| {
            let _ = tx.send(ev);
        });

        let up = h
            .set_folders(&[a.path().to_path_buf(), b.path().to_path_buf()])
            .unwrap();
        assert_eq!(up.views.len(), 2);
        let ids: Vec<u32> = up.views.iter().map(|v| v.id).collect();
        let second = ids[1];
        // Start at index 1 → play the source-b track: the actor's loader must
        // resolve its compound id back to source b's root and decode the file.
        h.send(Command::PlayContext { ids, start: 1 });

        let deadline = Duration::from_secs(5);
        let mut saw = false;
        while let Ok(ev) = rx.recv_timeout(deadline) {
            if let Event::Tick(t) = ev
                && t.now_playing_id == Some(second)
                && t.state == PlayState::Playing
            {
                saw = true;
                break;
            }
        }
        assert!(
            saw,
            "never observed the second-source track play (cross-source locate+decode)"
        );
    }

    // --- per-source status (enabled / available / track_count) ---

    #[test]
    fn source_status_reports_counts_available_and_enabled() {
        // A real root with two tracks + a missing path, seeded together as enabled
        // sources: the real one is available with its exact count, the missing one
        // is still listed (enabled) but unavailable with zero tracks.
        let a = folder_with("stat_real", &["a1.wav", "a2.wav"]);
        let real = a.path().to_path_buf();
        let missing = a.path().join("does-not-exist");

        let h = PlayerHandle::offline();
        let up = h
            .set_sources(&[(real.clone(), true), (missing.clone(), true)])
            .unwrap();
        assert_eq!(up.sources.len(), 2, "both sources are listed");

        let sa = up
            .sources
            .iter()
            .find(|s| s.path == real)
            .expect("real source listed");
        assert!(sa.enabled, "real source is enabled");
        assert!(sa.available, "real source is a readable dir");
        assert_eq!(sa.track_count, 2, "real source contributed its two tracks");

        let sm = up
            .sources
            .iter()
            .find(|s| s.path == missing)
            .expect("missing source listed");
        assert!(sm.enabled, "missing source stays enabled");
        assert!(!sm.available, "missing source is unavailable");
        assert_eq!(
            sm.track_count, 0,
            "an unavailable source contributes nothing"
        );
    }

    #[test]
    fn sources_reports_cached_counts_after_a_scan() {
        // After a scan, the cheap `sources()` listing (used to seed UI state at
        // startup) must carry the real per-source counts, not a 0 placeholder,
        // otherwise a fresh launch shows "0 tracks" until the first rescan.
        let a = folder_with("stat_cache", &["a1.wav", "a2.wav"]);
        let h = PlayerHandle::offline();
        h.set_sources(&[(a.path().to_path_buf(), true)]).unwrap();

        let got = h.sources();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].track_count, 2, "cached count, not 0");
        assert!(got[0].enabled && got[0].available);
    }

    #[test]
    fn disabled_source_contributes_no_tracks_but_stays_listed() {
        // Seed one enabled source, then disable it: the library empties, but the
        // source is never dropped, it stays listed as disabled with zero tracks.
        let a = folder_with("stat_disable", &["a1.wav", "a2.wav"]);
        let real = a.path().to_path_buf();

        let h = PlayerHandle::offline();
        h.set_sources(&[(real.clone(), true)]).unwrap();

        let up = h.set_folder_enabled(&real, false).unwrap();
        assert!(up.views.is_empty(), "a disabled source yields no views");

        let sa = up
            .sources
            .iter()
            .find(|s| s.path == real)
            .expect("source still listed");
        assert!(!sa.enabled, "the source is now disabled");
        assert_eq!(sa.track_count, 0, "a disabled source contributes no tracks");
        assert_eq!(h.sources().len(), 1, "the source is kept in the set");
    }

    #[test]
    fn set_remote_enabled_on_an_unconfigured_url_is_a_noop() {
        // Mirrors `set_folder_enabled`'s no-op-on-absent shape: toggling a url
        // that was never added via `add_remote_source*` touches nothing and
        // never panics (the full add -> disable -> re-enable round trip, with
        // a real connected remote, is `remote_e2e`'s
        // `remote_disable_drops_its_tracks_and_reenable_restores_them`).
        let h = PlayerHandle::offline();
        h.set_remote_enabled("http://never-added.example", false)
            .expect("toggling an unconfigured remote must not error");
        assert!(h.sources().is_empty());
        assert!(h.views().is_empty());
    }

    #[test]
    fn set_dsp_chain_round_trips_truncates_bands_and_bumps_generation() {
        let h = PlayerHandle::offline();
        let gen0 = h.dsp_chain().generation;

        // An EQ unit carrying MORE than MAX_BANDS bands is truncated on apply (the
        // sink's fixed-size `Equalizer<MAX_BANDS>` can hold no more).
        let bands: Vec<Band> = default_bands()
            .iter()
            .cloned()
            .cycle()
            .take(MAX_BANDS + 3)
            .collect();
        let unit = EqUnit {
            bands,
            ..EqUnit::default()
        };
        h.set_dsp_chain(vec![DspUnit::Eq(unit)]);

        let chain = h.dsp_chain();
        assert_eq!(
            chain.units.len(),
            1,
            "the set chain round-trips through the handle"
        );
        assert_eq!(
            chain.generation,
            gen0.wrapping_add(1),
            "applying a chain bumps the generation the sink re-designs on"
        );
        let eq = chain.units[0]
            .as_eq()
            .expect("the round-tripped unit is the EQ");
        assert_eq!(
            eq.bands.len(),
            MAX_BANDS,
            "an over-long band list is truncated to MAX_BANDS on apply"
        );

        // A second apply (an empty passthrough chain) bumps the generation again.
        h.set_dsp_chain(Vec::new());
        let chain2 = h.dsp_chain();
        assert_eq!(
            chain2.generation,
            gen0.wrapping_add(2),
            "each apply increments the generation"
        );
        assert!(
            chain2.units.is_empty(),
            "an empty chain round-trips as a bit-exact passthrough"
        );
    }

    #[test]
    fn set_folders_preserves_enabled_flags() {
        // Disable `a`, then reconcile to `[a, b]` via the flag-agnostic
        // `set_folders`: `a` keeps its disabled flag; the new `b` defaults enabled.
        let a = folder_with("pres_a", &["a.wav"]);
        let b = folder_with("pres_b", &["b.wav"]);

        let h = PlayerHandle::offline();
        h.set_sources(&[(a.path().to_path_buf(), true)]).unwrap();
        h.set_folder_enabled(a.path(), false).unwrap();

        let up = h
            .set_folders(&[a.path().to_path_buf(), b.path().to_path_buf()])
            .unwrap();
        assert!(
            !up.sources
                .iter()
                .find(|s| s.path == a.path())
                .expect("a listed")
                .enabled,
            "a keeps its disabled flag across set_folders"
        );
        assert!(
            up.sources
                .iter()
                .find(|s| s.path == b.path())
                .expect("b listed")
                .enabled,
            "a newly-added source defaults to enabled"
        );
    }

    #[test]
    fn views_overlay_live_seeded_loudness_onto_the_track_rows() {
        // mark_loudness: a loudness value seeded/analyzed THIS session (keyed by the
        // track's retag-stable AUDIO KEY) must surface on views()/views_by() without
        // waiting for a rebake, the library DR/LUFS column lighting up for a
        // just-analyzed track. `seed_loudness_v2_populates_the_live_map_by_audio_key`
        // proves the seed lands in the map; this proves views() actually overlays it
        // onto the row (the audio_key join).
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.wav"), wav(48_000, 96_000)).unwrap();

        let h = PlayerHandle::offline();
        h.open_folder(dir.path()).expect("open_folder");
        assert!(
            h.views()[0].loudness.is_none(),
            "an untagged WAV has no loudness before any analysis"
        );

        // Seed loudness for this track's AUDIO KEY (content-derived, so it overlays the
        // right row even if the file were later moved/renamed).
        let keys = h.library_audio_keys();
        assert_eq!(keys.len(), 1, "one live, keyed track");
        let key = keys[0].1;
        assert_ne!(key, 0, "a full scan gives the track a content key");
        h.seed_loudness_v2(vec![(key, test_loudness(-9.5))]);

        // views() overlays the live-seeded loudness onto the row, fresher than the bake.
        assert_eq!(
            h.views()[0].loudness,
            Some(test_loudness(-9.5)),
            "views() overlays the live-seeded loudness"
        );
        // views_by() takes the same overlay path.
        assert_eq!(
            h.views_by(BrowseAxis::ArtistAlbumTrack)[0].loudness,
            Some(test_loudness(-9.5)),
            "views_by() overlays loudness too"
        );
    }

    /// Regression (CRITICAL): an Embed apply arrives with an EMPTY path (the app keys
    /// edits on audio_key and leaves `path` unset), so the host MUST resolve the real
    /// file from audio_key before writing. Without that resolution every embed write
    /// failed `guard_target("")` and nothing was ever stamped into the files. A WAV
    /// carries RIFF INFO tags, enough to prove the path resolved and the write landed.
    #[test]
    fn embed_apply_resolves_the_file_path_from_audio_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        std::fs::write(root.join("t.wav"), wav(48_000, 48_000)).unwrap();

        let h = PlayerHandle::offline();
        h.set_sources(&[(root, true)]).unwrap();
        let key = h.views_by(BrowseAxis::ArtistAlbumTrack)[0].audio_key;
        assert_ne!(key, 0, "a real PCM track carries a stable audio key");

        let report = h
            .apply_metadata_edits(
                &[TrackEdit {
                    audio_key: key,
                    path: PathBuf::new(), // empty, exactly as the app sends it
                    fields: vec![(MetaField::Title, Some("Embedded Title".to_owned()))],
                }],
                MetaDest::Embed,
                true,
            )
            .expect("the embed apply runs");
        assert_eq!(
            report.applied, 1,
            "the host resolved the path from audio_key and the write landed: {:?}",
            report.failed
        );
        assert!(report.failed.is_empty(), "{:?}", report.failed);
    }

    // ---- Metadata overlay: host-owned merge + apply_metadata_edits write path ----
    //
    // These assert the HOST-side overlay merge (relocated from the backend
    // `Library::views_by` merge B2 built, which moved up to the host): an override
    // applied via `apply_metadata_edits(Overlay)` shows up on `views_by`, persists
    // to the sidecar, survives a reload, reverts on `None`, and is scoped by
    // `audio_key`. The `OverlayStore`/`EmbedWriter` unit tests stay in the backend.

    /// An artist override applied through [`PlayerHandle::apply_metadata_edits`] on
    /// the host-owned overlay WINS over the scanned artist in `views_by`, groups by
    /// the new name (its stale scanned entity key cleared), persists to the sidecar,
    /// and survives a reload by a fresh handle over the same root. A WAV (real PCM)
    /// gives the track a non-zero stable `audio_key` to key the override on.
    #[test]
    fn apply_metadata_edits_overlay_overrides_artist_persists_and_survives_reload() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        std::fs::create_dir_all(root.join("Scanned Artist/Scanned Album")).unwrap();
        std::fs::write(
            root.join("Scanned Artist/Scanned Album/t.wav"),
            wav(48_000, 48_000),
        )
        .unwrap();

        let h = PlayerHandle::offline();
        h.set_sources(&[(root.clone(), true)]).unwrap();

        let before = h.views_by(BrowseAxis::ArtistAlbumTrack);
        assert_eq!(before.len(), 1);
        let key = before[0].audio_key;
        assert_ne!(
            key, 0,
            "a real PCM track carries a non-zero audio key on its view"
        );
        let scanned_artist = before[0].artist.clone();

        let report = h
            .apply_metadata_edits(
                &[TrackEdit {
                    audio_key: key,
                    path: PathBuf::new(),
                    fields: vec![(MetaField::Artist, Some("Overridden Artist".to_owned()))],
                }],
                MetaDest::Overlay,
                true,
            )
            .expect("the overlay apply persists");
        assert_eq!(report.applied, 1);
        assert!(report.failed.is_empty(), "{:?}", report.failed);

        // views_by reflects the override with no library rebuild.
        let after = h.views_by(BrowseAxis::ArtistAlbumTrack);
        assert_eq!(
            after[0].artist.as_deref(),
            Some("Overridden Artist"),
            "the host overlay override wins over the scanned artist"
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

        // Persisted to the first root's `.soul/metadata/` sidecar.
        assert!(
            root.join(".soul")
                .join("metadata")
                .join("overrides.toml")
                .exists(),
            "the override persists to the sidecar"
        );

        // Survives a reload: a fresh handle over the same root loads it from disk.
        let h2 = PlayerHandle::offline();
        h2.set_sources(&[(root, true)]).unwrap();
        let reloaded = h2.views_by(BrowseAxis::ArtistAlbumTrack);
        assert_eq!(
            reloaded[0].artist.as_deref(),
            Some("Overridden Artist"),
            "the override survives a reload from the sidecar (host-owned, persisted)"
        );
    }

    /// Clearing a field's override with a `None` value reverts `views_by` to the
    /// scanned value for that field.
    #[test]
    fn apply_metadata_edits_overlay_none_reverts_to_the_scanned_value() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        std::fs::write(root.join("t.wav"), wav(48_000, 48_000)).unwrap();

        let h = PlayerHandle::offline();
        h.set_sources(&[(root, true)]).unwrap();
        let before = h.views_by(BrowseAxis::ArtistAlbumTrack);
        let key = before[0].audio_key;
        assert_ne!(key, 0, "content key");
        let scanned_title = before[0].title.clone();

        h.apply_metadata_edits(
            &[TrackEdit {
                audio_key: key,
                path: PathBuf::new(),
                fields: vec![(MetaField::Title, Some("A New Title".to_owned()))],
            }],
            MetaDest::Overlay,
            true,
        )
        .unwrap();
        assert_eq!(
            h.views_by(BrowseAxis::ArtistAlbumTrack)[0].title.as_deref(),
            Some("A New Title"),
        );

        // A `None` value clears the override: the field reverts to the scanned one.
        h.apply_metadata_edits(
            &[TrackEdit {
                audio_key: key,
                path: PathBuf::new(),
                fields: vec![(MetaField::Title, None)],
            }],
            MetaDest::Overlay,
            true,
        )
        .unwrap();
        assert_eq!(
            h.views_by(BrowseAxis::ArtistAlbumTrack)[0].title,
            scanned_title,
            "clearing the override reverts to the scanned title"
        );
    }

    /// An override keyed by one track's `audio_key` changes only THAT track; a
    /// second track (a different audio key) is untouched (stable-key correctness).
    #[test]
    fn apply_metadata_edits_overlay_is_scoped_to_its_audio_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        // Distinct lengths -> distinct content -> distinct audio keys.
        std::fs::write(root.join("one.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("two.wav"), wav(48_000, 24_000)).unwrap();

        let h = PlayerHandle::offline();
        h.set_sources(&[(root, true)]).unwrap();

        let before = h.views_by(BrowseAxis::ArtistAlbumTrack);
        assert_eq!(before.len(), 2);
        // Identify the two views by their resolved audio keys (distinct, non-zero).
        let one_key = before.iter().map(|v| v.audio_key).min().unwrap();
        let two_key = before.iter().map(|v| v.audio_key).max().unwrap();
        assert_ne!(one_key, 0);
        assert_ne!(one_key, two_key, "the two tracks have distinct audio keys");
        let two_artist_before = before
            .iter()
            .find(|v| v.audio_key == two_key)
            .unwrap()
            .artist
            .clone();

        h.apply_metadata_edits(
            &[TrackEdit {
                audio_key: one_key,
                path: PathBuf::new(),
                fields: vec![(MetaField::Artist, Some("Only One".to_owned()))],
            }],
            MetaDest::Overlay,
            true,
        )
        .unwrap();

        let views = h.views_by(BrowseAxis::ArtistAlbumTrack);
        let v_one = views.iter().find(|v| v.audio_key == one_key).unwrap();
        let v_two = views.iter().find(|v| v.audio_key == two_key).unwrap();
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
    /// through the `Unknown Artist` -> `None` suppression the backend applies.
    #[test]
    fn apply_metadata_edits_overlay_overridden_artist_is_not_suppressed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        std::fs::write(root.join("notags.wav"), wav(48_000, 48_000)).unwrap();

        let h = PlayerHandle::offline();
        h.set_sources(&[(root, true)]).unwrap();
        let before = h.views_by(BrowseAxis::ArtistAlbumTrack);
        let key = before[0].audio_key;
        assert_ne!(key, 0, "content key");
        assert_eq!(
            before[0].artist, None,
            "the untagged track's scanned artist is suppressed to None"
        );

        h.apply_metadata_edits(
            &[TrackEdit {
                audio_key: key,
                path: PathBuf::new(),
                fields: vec![(MetaField::Artist, Some("Carries Through".to_owned()))],
            }],
            MetaDest::Overlay,
            true,
        )
        .unwrap();

        assert_eq!(
            h.views_by(BrowseAxis::ArtistAlbumTrack)[0]
                .artist
                .as_deref(),
            Some("Carries Through"),
            "the override is a real string, not suppressed back to None"
        );
    }

    /// [`MetaDest::Embed`] dispatches to the destructive [`EmbedWriter`]: the batch
    /// runs and reports per-file outcomes (a missing file is a per-file failure,
    /// keyed by `audio_key`), never a panic and never a batch error. With no
    /// configured sources the post-embed rescan is a safe no-op (nothing to refresh,
    /// and no library is wiped). The real file-tag round-trips live in the backend
    /// `EmbedWriter` tests (which own the audio fixtures).
    #[test]
    fn apply_metadata_edits_embed_dispatches_to_the_embed_writer() {
        let h = PlayerHandle::offline();
        let missing = std::env::temp_dir().join(format!(
            "sas_host_embed_missing_{}.flac",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&missing);

        let report = h
            .apply_metadata_edits(
                &[TrackEdit {
                    audio_key: 0x1234,
                    path: missing,
                    fields: vec![(MetaField::Title, Some("X".to_owned()))],
                }],
                MetaDest::Embed,
                true,
            )
            .expect("the embed batch runs (per-file outcomes ride in the report)");
        assert_eq!(report.applied, 0, "a missing file cannot be embedded");
        assert_eq!(
            report.failed.len(),
            1,
            "the missing file is a per-file failure"
        );
        assert_eq!(report.failed[0].0, 0x1234, "failure is keyed by audio_key");
        // The library (there is none configured) was not disturbed into emptiness.
        assert!(
            h.views().is_empty(),
            "no spurious library publish from the embed rescan"
        );
    }

    // ---- Missing files: ghosts / relink / purge (Task 9) ----

    /// A durable one-source handle over `root` holding two tracks of distinct
    /// content (`keep.wav`, `gone.wav`); `gone.wav` is deleted and the source
    /// rescanned so it becomes a ghost. Returns the handle and `gone.wav`'s uid.
    fn handle_with_one_ghost(root: &Path) -> (PlayerHandle, u32) {
        std::fs::write(root.join("keep.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("gone.wav"), wav(44_100, 90_000)).unwrap();
        let h = PlayerHandle::offline();
        h.set_sources(&[(root.to_path_buf(), true)]).unwrap();
        let gone_uid = h
            .persistent_ref_of_path(&root.join("gone.wav"))
            .expect("gone.wav has a uid before it vanishes")
            .uid;
        std::fs::remove_file(root.join("gone.wav")).unwrap();
        h.set_sources(&[(root.to_path_buf(), true)]).unwrap(); // rescan → it ghosts
        (h, gone_uid)
    }

    /// A [`ScanStatePersister`] whose identity write can be switched to fail at
    /// runtime: it succeeds during setup scans, then fails to exercise the
    /// relink rollback.
    struct TogglePersister {
        fail: Arc<AtomicBool>,
    }
    impl ScanStatePersister for TogglePersister {
        fn persist_identity(&self, _root: &Path, _identity: &Identity) -> std::io::Result<()> {
            if self.fail.load(Ordering::SeqCst) {
                Err(std::io::Error::other("disk full (test)"))
            } else {
                Ok(())
            }
        }
        fn persist_metadata(&self, _root: &Path, _metadata: &Metadata) {}
    }

    #[test]
    fn ghosts_lists_vanished_tracks_with_their_root_and_snapshot() {
        let dir = tempfile::Builder::new()
            .prefix("ghost_list")
            .tempdir()
            .unwrap();
        let root = dir.path().to_path_buf();
        let (h, gone_uid) = handle_with_one_ghost(&root);

        let ghosts = h.ghosts();
        assert_eq!(ghosts.len(), 1, "exactly the deleted track is a ghost");
        let g = &ghosts[0];
        assert_eq!(
            g.uid, gone_uid,
            "the ghost carries the vanished track's uid"
        );
        assert_eq!(g.root, root, "tagged with the source root it belongs to");
        assert_eq!(
            g.last_path,
            root.join("gone.wav"),
            "the ghost remembers its last absolute path"
        );
        assert_eq!(
            g.reason,
            GhostReason::Missing,
            "a deleted file reads as Missing"
        );
        assert_ne!(g.source_uid, 0, "a durable source stamps a real source_uid");
    }

    #[test]
    fn relink_ghost_rebakes_so_the_chosen_file_is_live_under_the_ghost_uid() {
        let dir = tempfile::Builder::new()
            .prefix("relink_ok")
            .tempdir()
            .unwrap();
        let root = dir.path().to_path_buf();
        let (h, gone_uid) = handle_with_one_ghost(&root);

        // The user locates the track as a DIFFERENTLY encoded file (distinct
        // content, so core's automatic reconcile does not claim it) and it scans in
        // as a fresh, separate track.
        std::fs::write(root.join("found.wav"), wav(32_000, 70_000)).unwrap();
        h.set_sources(&[(root.clone(), true)]).unwrap();
        let found_fresh = h
            .persistent_ref_of_path(&root.join("found.wav"))
            .expect("found.wav scanned in");
        assert_ne!(
            found_fresh.uid, gone_uid,
            "auto-scan gave it its own uid, not the ghost's"
        );

        let outcome = h
            .relink_ghost(&root, gone_uid, &root.join("found.wav"))
            .expect("relink succeeds");
        assert_eq!(
            outcome.uid, gone_uid,
            "the file now carries the ghost's uid"
        );
        assert_eq!(
            outcome.displaced,
            Some(found_fresh.uid),
            "the file's own prior identity was displaced to a new ghost"
        );

        // Published: the file resolves live under the GHOST's uid, and the ghost is
        // gone from the list.
        let now = h
            .persistent_ref_of_path(&root.join("found.wav"))
            .expect("still live after the rebake");
        assert_eq!(
            now.uid, gone_uid,
            "the relinked file is published under the ghost's uid"
        );
        assert!(
            !h.ghosts().iter().any(|g| g.uid == gone_uid),
            "the relinked ghost left the missing list"
        );
    }

    #[test]
    fn relink_ghost_scans_an_unscanned_target_before_relinking() {
        let dir = tempfile::Builder::new()
            .prefix("relink_prescan")
            .tempdir()
            .unwrap();
        let root = dir.path().to_path_buf();
        let (h, gone_uid) = handle_with_one_ghost(&root);

        // A file the watcher has NOT scanned (no rescan after writing it).
        std::fs::write(root.join("fresh.wav"), wav(22_050, 60_000)).unwrap();
        assert!(
            h.persistent_ref_of_path(&root.join("fresh.wav")).is_none(),
            "the new file is not in the library yet"
        );

        let outcome = h
            .relink_ghost(&root, gone_uid, &root.join("fresh.wav"))
            .expect("relink scans the file in, then succeeds");
        assert_eq!(outcome.uid, gone_uid);
        let now = h
            .persistent_ref_of_path(&root.join("fresh.wav"))
            .expect("now live");
        assert_eq!(
            now.uid, gone_uid,
            "the unscanned target was scanned in, then relinked"
        );
    }

    #[test]
    fn relink_ghost_rolls_back_to_the_pre_clone_when_the_identity_is_not_saved() {
        let dir = tempfile::Builder::new()
            .prefix("relink_notsaved")
            .tempdir()
            .unwrap();
        let root = dir.path().to_path_buf();
        let fail = Arc::new(AtomicBool::new(false));
        let h = PlayerHandle::offline().with_persister(Arc::new(TogglePersister {
            fail: Arc::clone(&fail),
        }));
        // Setup (persister succeeds): two tracks, one ghost, plus a located file.
        std::fs::write(root.join("keep.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("gone.wav"), wav(44_100, 90_000)).unwrap();
        h.set_sources(&[(root.clone(), true)]).unwrap();
        let gone_uid = h
            .persistent_ref_of_path(&root.join("gone.wav"))
            .expect("gone uid")
            .uid;
        std::fs::remove_file(root.join("gone.wav")).unwrap();
        std::fs::write(root.join("found.wav"), wav(32_000, 70_000)).unwrap();
        h.set_sources(&[(root.clone(), true)]).unwrap();
        let found_fresh = h
            .persistent_ref_of_path(&root.join("found.wav"))
            .expect("found uid");

        // Now the identity write fails: the relink must roll back.
        fail.store(true, Ordering::SeqCst);
        let err = h
            .relink_ghost(&root, gone_uid, &root.join("found.wav"))
            .expect_err("a failed persist is reported, not applied");
        assert!(
            matches!(err, RelinkFailure::NotSaved(_)),
            "a persist failure maps to NotSaved, got {err:?}"
        );
        assert!(
            h.ghosts().iter().any(|g| g.uid == gone_uid),
            "the ghost is restored (cache rolled back) after a failed save"
        );
        let still = h
            .persistent_ref_of_path(&root.join("found.wav"))
            .expect("found.wav still live");
        assert_eq!(
            still.uid, found_fresh.uid,
            "found.wav keeps its own uid; the un-saved relink did not take"
        );
    }

    #[test]
    fn relink_ghost_refuses_an_unknown_ghost_an_outside_file_and_a_dead_path() {
        let dir = tempfile::Builder::new()
            .prefix("relink_errs")
            .tempdir()
            .unwrap();
        let root = dir.path().to_path_buf();
        let (h, gone_uid) = handle_with_one_ghost(&root);

        // No such ghost (the list the UI held is stale).
        let e = h
            .relink_ghost(&root, gone_uid.wrapping_add(777), &root.join("keep.wav"))
            .expect_err("unknown ghost");
        assert!(matches!(e, RelinkFailure::UnknownGhost(_)), "got {e:?}");

        // A file outside the source root.
        let outside = tempfile::Builder::new()
            .prefix("relink_outside")
            .tempdir()
            .unwrap();
        std::fs::write(outside.path().join("x.wav"), wav(48_000, 50_000)).unwrap();
        let e = h
            .relink_ghost(&root, gone_uid, &outside.path().join("x.wav"))
            .expect_err("outside the root");
        assert!(matches!(e, RelinkFailure::OutsideRoot(_)), "got {e:?}");

        // A path under the root that is not (and never was) a live track.
        let e = h
            .relink_ghost(&root, gone_uid, &root.join("nope.wav"))
            .expect_err("no live track there");
        assert!(matches!(e, RelinkFailure::UnknownPath(_)), "got {e:?}");

        // None of the above touched the ghost.
        assert!(
            h.ghosts().iter().any(|g| g.uid == gone_uid),
            "a refused relink leaves the ghost listed"
        );
    }

    #[test]
    fn purge_ghosts_forgets_only_the_selected_ghosts() {
        let dir = tempfile::Builder::new()
            .prefix("purge_sel")
            .tempdir()
            .unwrap();
        let root = dir.path().to_path_buf();
        std::fs::write(root.join("keep.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("g1.wav"), wav(44_100, 90_000)).unwrap();
        std::fs::write(root.join("g2.wav"), wav(32_000, 70_000)).unwrap();
        let h = PlayerHandle::offline();
        h.set_sources(&[(root.clone(), true)]).unwrap();
        let g1 = h
            .persistent_ref_of_path(&root.join("g1.wav"))
            .expect("g1 uid")
            .uid;
        let g2 = h
            .persistent_ref_of_path(&root.join("g2.wav"))
            .expect("g2 uid")
            .uid;
        std::fs::remove_file(root.join("g1.wav")).unwrap();
        std::fs::remove_file(root.join("g2.wav")).unwrap();
        h.set_sources(&[(root.clone(), true)]).unwrap(); // both ghost
        assert_eq!(h.ghosts().len(), 2, "both deleted tracks are ghosts");

        let purged = h.purge_ghosts(&root, &[g1]).expect("purge persists");
        assert_eq!(
            purged, 1,
            "[ADR 0015: docs/adr/0015-ghost-lifecycle-and-content-reattach.md] exactly the \
             selected ghost is forgotten"
        );
        let remaining: Vec<u32> = h.ghosts().iter().map(|g| g.uid).collect();
        assert_eq!(remaining, vec![g2], "only the unselected ghost remains");
    }

    #[test]
    fn purge_ghosts_rolls_back_and_reports_when_the_identity_is_not_saved() {
        let dir = tempfile::Builder::new()
            .prefix("purge_notsaved")
            .tempdir()
            .unwrap();
        let root = dir.path().to_path_buf();
        let fail = Arc::new(AtomicBool::new(false));
        let h = PlayerHandle::offline().with_persister(Arc::new(TogglePersister {
            fail: Arc::clone(&fail),
        }));
        // Setup (persister succeeds): one track, deleted, so it ghosts.
        std::fs::write(root.join("keep.wav"), wav(48_000, 48_000)).unwrap();
        std::fs::write(root.join("gone.wav"), wav(44_100, 90_000)).unwrap();
        h.set_sources(&[(root.clone(), true)]).unwrap();
        let gone_uid = h
            .persistent_ref_of_path(&root.join("gone.wav"))
            .expect("gone uid")
            .uid;
        std::fs::remove_file(root.join("gone.wav")).unwrap();
        h.set_sources(&[(root.clone(), true)]).unwrap();
        assert_eq!(h.ghosts().len(), 1, "the deleted track is a ghost");

        // Now the identity write fails: the purge must roll back and report it.
        fail.store(true, Ordering::SeqCst);
        let err = h
            .purge_ghosts(&root, &[gone_uid])
            .expect_err("a failed persist is reported, not applied");
        assert!(
            matches!(err, RelinkFailure::NotSaved(_)),
            "a purge persist failure maps to NotSaved, got {err:?}"
        );
        assert!(
            h.ghosts().iter().any(|g| g.uid == gone_uid),
            "the ghost is restored (cache rolled back) after a failed save, not silently forgotten"
        );
    }

    #[test]
    fn relink_failure_maps_core_relink_errors() {
        // The exact conversion `relink_ghost` performs via `?`. `UidInUse` cannot be
        // produced through the public scan/relink flow (relink consumes the ghost and
        // uids stay unique; core's own test crafts the private identity directly), so
        // its wiring is verified here on the conversion the host relies on.
        let p = PathBuf::from("/music/x.flac");
        assert_eq!(
            RelinkFailure::from(RelinkError::UnknownGhost(7)),
            RelinkFailure::UnknownGhost(7)
        );
        assert_eq!(
            RelinkFailure::from(RelinkError::UnknownPath(p.clone())),
            RelinkFailure::UnknownPath(p.clone())
        );
        assert_eq!(
            RelinkFailure::from(RelinkError::UidInUse(p.clone())),
            RelinkFailure::UidInUse(p)
        );
    }

    /// READ-ONLY end-to-end check against a real on-disk library. `#[ignore]`d; run
    /// manually with (default root `E:\audio-library`, override via the env var):
    ///
    /// ```text
    /// SOUL_AUDIO_PLAYER_FOLDER=E:/audio-library \
    ///   CARGO_TARGET_DIR=E:/cargo-target/ng-phase0b CARGO_BUILD_JOBS=4 \
    ///   cargo test --manifest-path crates/soul-player-host/Cargo.toml \
    ///     real_library_v9_cold_then_warm -- --ignored --nocapture
    /// ```
    ///
    /// Drives the real backend scan + bake path the host runs internally (the
    /// persist-identity-before-publish sequence), using the backend `Library` for the
    /// aggregate (so the stack's catalog, not just a raw outcome, is exercised) and the
    /// core scan directly for the warm `files_opened` stat the `PlayerHandle` boundary
    /// does not surface. It asserts:
    ///  - the library comes up (2047 tracks, 52 albums),
    ///  - a warm rescan opens **0** files and reissues no uid (identical `Identity`),
    ///  - the identity encodes to bytes that live in the (temp) config dir, not the library,
    ///  - and the library is **byte-for-byte unchanged** (no path / size / mtime change,
    ///    and no `.soulidx/` lock or journal appears, since nothing is recorded).
    ///
    /// It never writes under the library root. Cold / warm timing is printed, not gated.
    #[test]
    #[ignore]
    fn real_library_v9_cold_then_warm() {
        use std::collections::{BTreeMap, BTreeSet};
        use std::sync::atomic::AtomicUsize;
        use std::time::{Instant, SystemTime};

        let lib_dir = std::env::var_os("SOUL_AUDIO_PLAYER_FOLDER")
            .map_or_else(|| PathBuf::from("E:/audio-library"), PathBuf::from);
        if !lib_dir.is_dir() {
            eprintln!(
                "SKIP real_library_v9_cold_then_warm: {} is absent \
                 (set SOUL_AUDIO_PLAYER_FOLDER to a real library to run it)",
                lib_dir.display()
            );
            return;
        }

        // A recursive snapshot of the library tree: path -> (len, mtime). Deterministic
        // (BTreeMap), so `before == after` is a byte-for-byte unchanged assertion.
        fn snapshot(root: &Path) -> BTreeMap<PathBuf, (u64, Option<SystemTime>)> {
            let mut out = BTreeMap::new();
            let mut stack = vec![root.to_path_buf()];
            while let Some(dir) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for e in rd.flatten() {
                    let p = e.path();
                    let Ok(md) = e.metadata() else { continue };
                    if md.is_dir() {
                        stack.push(p);
                    } else {
                        out.insert(p, (md.len(), md.modified().ok()));
                    }
                }
            }
            out
        }

        let before = snapshot(&lib_dir);
        assert!(!before.is_empty(), "the library snapshot is non-empty");
        let soulidx_before = lib_dir.join(soul_audio_import::INDEX_DIR).exists();

        // A temp config dir stands in for the app's config dir: the identity bytes are
        // written here, never under the library.
        let cfg = tempfile::Builder::new()
            .prefix("real_lib_cfg")
            .tempdir()
            .unwrap();

        let roots = vec![lib_dir.clone()];
        let no_loudness: HashMap<u64, TrackLoudness> = HashMap::new();
        let target = AtomicUsize::new(4);
        let mut noprog = |_p: ScanProgress| {};

        // --- COLD scan + bake through the backend Library (the host's scan engine) ---
        let t = Instant::now();
        let cold = Library::scan_many_incremental(
            &roots,
            &[ScanCache::default()],
            4,
            &target,
            &mut noprog,
            &no_loudness,
        )
        .expect("cold scan+bake of the real library");
        let cold_elapsed = t.elapsed();

        let tracks = cold.library.len();
        let albums: BTreeSet<(u64, u32)> = cold
            .library
            .views_by(BrowseAxis::Album)
            .iter()
            .filter_map(|v| v.album_ref.as_ref().map(|a| (a.source_uid, a.album_uid)))
            .collect();
        let album_count = albums.len();
        let album_cover_candidates = cold.roots[0]
            .covers
            .iter()
            .filter(|c| !c.is_empty())
            .count();
        eprintln!(
            "cold: {tracks} tracks, {album_count} albums, {album_cover_candidates} albums with a \
             cover/side candidate, in {cold_elapsed:?}"
        );
        assert_eq!(tracks, 2047, "expected real-library track count");
        assert_eq!(album_count, 52, "expected real-library album count");
        assert_eq!(
            album_cover_candidates, 52,
            "every album has a cover/side candidate attributed from the scan"
        );

        // Every track resolves to a durable ref (the stable uid namespace).
        let cold_refs: BTreeSet<(u64, u32)> = cold
            .library
            .all_track_ids()
            .into_iter()
            .filter_map(|id| {
                cold.library
                    .persistent_ref(id)
                    .map(|r| (r.source_uid, r.uid))
            })
            .collect();
        assert_eq!(
            cold_refs.len(),
            tracks,
            "every track has a persistent (source_uid, uid) ref"
        );

        // persist-identity-before-publish: the identity is encoded and written to the
        // CONFIG dir (what `ScanStatePersister::persist_identity` does), never under the
        // library. Record its size.
        let cold_identity = cold.roots[0].cache.identity().clone();
        let identity_bytes = cold_identity.encode();
        let id_path = cfg.path().join("root-0.identity");
        std::fs::write(&id_path, &identity_bytes).unwrap();
        let identity_size = std::fs::metadata(&id_path).unwrap().len();
        eprintln!(
            "identity: {identity_size} bytes at {} (source_uid {:#018x})",
            id_path.display(),
            cold_identity.source_uid()
        );
        assert!(identity_size > 0, "the identity encodes to non-empty bytes");
        assert!(
            std::fs::read(&id_path).unwrap() == identity_bytes,
            "the identity round-trips from the config dir"
        );

        // --- WARM rescan (the warm cache as prior; nothing changed on disk) ---
        let warm_prior = cold.caches[0].clone();
        let t = Instant::now();
        let warm = soul_audio_import::scan_incremental_throttled(
            &lib_dir,
            &warm_prior,
            4,
            &target,
            &std::sync::atomic::AtomicBool::new(false),
            &mut noprog,
        )
        .expect("warm rescan of the real library");
        let warm_elapsed = t.elapsed();
        eprintln!(
            "warm: files_opened={}, side_headers_read={}, dirs_listed={}, \
             added={}, changed={}, removed={} in {warm_elapsed:?}",
            warm.stats.files_opened,
            warm.stats.side_headers_read,
            warm.stats.dirs_listed,
            warm.added.len(),
            warm.changed.len(),
            warm.removed.len(),
        );
        assert_eq!(
            warm.stats.files_opened, 0,
            "a warm rescan of an unchanged library opens no files"
        );
        assert!(
            warm.added.is_empty() && warm.changed.is_empty() && warm.removed.is_empty(),
            "a warm rescan reconciles nothing (no added/changed/removed)"
        );
        assert!(
            warm.ghosts.is_empty() && warm.moves.is_empty() && warm.relinked.is_empty(),
            "a warm rescan ghosts/moves/relinks nothing"
        );
        // The warm scan reissues no uid: its identity equals the cold one (order-
        // independent `PartialEq`, stronger than a raw byte compare).
        assert_eq!(
            cold_identity,
            *warm.cache.identity(),
            "the warm rescan reuses the exact uid namespace (no reissue)"
        );
        assert!(
            warm.journal_mark.is_empty(),
            "no journal was read, so nothing would be truncated (an empty mark)"
        );

        // --- The library is byte-for-byte unchanged, and no scan-state leaked into it ---
        let after = snapshot(&lib_dir);
        let created_or_changed: Vec<&PathBuf> = after
            .iter()
            .filter(|(p, m)| before.get(*p) != Some(*m))
            .map(|(p, _)| p)
            .collect();
        assert!(
            created_or_changed.is_empty(),
            "paths were created or modified under the read-only library: {created_or_changed:?}"
        );
        let removed: Vec<&PathBuf> = before.keys().filter(|p| !after.contains_key(*p)).collect();
        assert!(
            removed.is_empty(),
            "paths disappeared from the read-only library: {removed:?}"
        );
        assert_eq!(before, after, "the library is byte-for-byte unchanged");
        // No `.soulidx/` lock or journal appeared (identity/scan state is the app's, in
        // the config dir): either it was already there, or (the normal case) it is absent.
        let soulidx_after = lib_dir.join(soul_audio_import::INDEX_DIR).exists();
        assert_eq!(
            soulidx_before, soulidx_after,
            "a .soulidx scan-state artifact must not appear under the library (none is recorded)"
        );
        assert!(
            !soulidx_after,
            "the read-only library has no .soulidx directory (scan state lives in the config dir)"
        );

        eprintln!(
            "PASS real_library_v9_cold_then_warm: {tracks} tracks / {album_count} albums; \
             warm files_opened=0; identity {identity_size} B in the config dir; library unchanged. \
             cold {cold_elapsed:?}, warm {warm_elapsed:?}"
        );
    }
}
