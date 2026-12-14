//! Off-UI-thread builder for the one-time, O(library) browse models: the album and
//! artist groupings (plus durable-identity stamping), a playlist's whole-catalog
//! resolution, and an album's scan (side-image) model. These are the cold first-visit
//! costs (F-P1): on the real library each blows the 16 ms frame budget when built
//! synchronously on the UI thread, so the first visit stalls before first paint.
//!
//! This mirrors the media slice's worker + mailbox + pump discipline (it does NOT
//! invent a second threading model): a heavy build runs on a small worker pool, its
//! `Send` result lands in a mailbox, and [`crate::State::pump_warm`] moves it into the
//! matching memo cache on the UI thread (wrapping the owned `Vec` in an `Rc`). The view
//! paints a skeleton until the result lands. Like the media cache, an UNWIRED warmer
//! (no pool) does nothing here and the `*_ready` accessors fall back to a synchronous
//! build, so headless tests and command handlers keep their existing behaviour; only a
//! WIRED warmer (the running app + the benches) takes the async skeleton-first path.
#![forbid(unsafe_code)]

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use rune::AppHandle;
use soul_player_host::{
    AlbumUidRef, PlayerHandle, PlaylistEntry, PlaylistId, ResolvedPlaylist, TrackView,
};

use crate::State;
use crate::media::pool::{PoolHandle, Priority};
use crate::scans::ScanModel;
use crate::views::albums::Album;
use crate::views::artists::Artist;
use crate::views::genres::Genre;

/// Workers for the warm pool. Builds are infrequent (once per library / playlist /
/// album change) and heavy, so a small pool suffices and leaves the larger media
/// decode pool free; two lets the album + artist groupings build in parallel.
const WARM_WORKERS: usize = 2;

/// A dedup key for an in-flight build, so a view re-requesting a pending model each
/// frame schedules the build only once.
#[derive(Clone, PartialEq, Eq, Hash)]
enum WarmKey {
    Albums(u64),
    Artists(u64),
    Genres(u64),
    Playlist(u64, PlaylistId, u64),
    // (album source_uid, album_uid): `AlbumUidRef` is not `Hash`, so its fields ride the key
    // directly. Deduped per album (NOT per side-set digest), so repeated visits that
    // re-validate the same album while a build runs collapse to one in-flight job.
    Scan(u64, u32),
}

/// A finished build, waiting in the mailbox to be pumped into its memo cache on the UI
/// thread. Carries the keys the build was scheduled for so the pump drops a stale
/// result (the library changed under it) rather than caching it.
pub(crate) enum WarmResult {
    Albums {
        fp: u64,
        albums: Vec<Album>,
    },
    Artists {
        fp: u64,
        artists: Vec<Artist>,
    },
    Genres {
        fp: u64,
        genres: Vec<Genre>,
    },
    Playlist {
        lib_fp: u64,
        id: PlaylistId,
        ent_fp: u64,
        resolved: ResolvedPlaylist,
    },
    Scan {
        album: AlbumUidRef,
        /// The album's side-set digest the build observed (`scans::side_set_digest`), stored
        /// so a later visit can tell whether the side set moved without the UI thread ever
        /// listing side files.
        digest: u64,
        build: ScanBuild,
    },
}

/// The outcome of an off-thread scan (re-)validation (the F-P1 staleness fix): the album's
/// side-set digest either matched the cached one (`Unchanged`, keep the cached model) or moved
/// (`Rebuilt`, swap in the freshly built model; `None` = the album has no browsable image sides).
pub(crate) enum ScanBuild {
    Unchanged,
    Rebuilt(Option<ScanModel>),
}

impl WarmResult {
    fn key(&self) -> WarmKey {
        match self {
            WarmResult::Albums { fp, .. } => WarmKey::Albums(*fp),
            WarmResult::Artists { fp, .. } => WarmKey::Artists(*fp),
            WarmResult::Genres { fp, .. } => WarmKey::Genres(*fp),
            WarmResult::Playlist {
                lib_fp, id, ent_fp, ..
            } => WarmKey::Playlist(*lib_fp, *id, *ent_fp),
            WarmResult::Scan { album, .. } => WarmKey::Scan(album.source_uid, album.album_uid),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn token(key: &WarmKey) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

/// The off-UI-thread model builder. One per [`State`]; its mailbox is drained by
/// [`State::pump_warm`] each frame (and poked by a worker via `AppHandle::update` the
/// moment a build lands, so an idle app still repaints when the data arrives).
pub(crate) struct Warmer {
    /// `None` until [`wire`](Self::wire): an unwired warmer schedules nothing and the
    /// `*_ready` accessors build synchronously instead (headless tests / command
    /// handlers), exactly as the media cache decodes inline when its pool is unwired.
    pool: Option<PoolHandle>,
    /// Finished builds land here (thread-safe); `State::pump_warm` moves them into the
    /// memo caches on the UI thread.
    done: Arc<Mutex<VecDeque<WarmResult>>>,
    /// Keys with a build currently scheduled or running, so a pending model is built
    /// once however many frames re-request it. Cleared on the UI thread by `drain`.
    inflight: Arc<Mutex<HashSet<WarmKey>>>,
}

impl Default for Warmer {
    fn default() -> Self {
        Self::new()
    }
}

impl Warmer {
    pub(crate) fn new() -> Self {
        Self {
            pool: None,
            done: Arc::new(Mutex::new(VecDeque::new())),
            inflight: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Spin up the worker pool (idempotent). Called once from `setup_art` (the running
    /// app) and from the benches; until then the warmer is a no-op and the `*_ready`
    /// accessors build synchronously.
    pub(crate) fn wire(&mut self) {
        if self.pool.is_none() {
            self.pool = Some(PoolHandle::new(WARM_WORKERS));
        }
    }

    /// Whether an off-thread build is possible. The `*_ready` accessors gate on this:
    /// wired -> schedule + paint a skeleton; unwired -> build synchronously and return
    /// the real model (so existing headless tests see unchanged behaviour).
    pub(crate) fn is_wired(&self) -> bool {
        self.pool.is_some()
    }

    /// Schedule `job` on the pool under `key` (deduped), poking a repaint + pump when it
    /// lands. A no-op when unwired (callers take the synchronous path instead).
    fn spawn(
        &self,
        key: WarmKey,
        ah: Option<AppHandle<State>>,
        job: impl FnOnce() + Send + 'static,
    ) {
        let Some(pool) = self.pool.as_ref() else {
            return;
        };
        if !lock(&self.inflight).insert(key.clone()) {
            return; // already building for this key
        }
        let tok = token(&key);
        let inflight = self.inflight.clone();
        pool.submit(
            tok,
            Priority::Visible,
            Box::new(move || {
                // A panicking build pushes NO result, so `drain` would never clear its
                // in-flight mark and a `settle_warm` loop would spin forever. Recover the
                // unwind and clear the mark here, leaving the cache cold (the view keeps its
                // skeleton; a later request retries), exactly as the media pool recovers a
                // panicking decode.
                let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err();
                if panicked {
                    lock(&inflight).remove(&key);
                }
                // Pump on the UI thread (which also repaints), so a build that lands while
                // the app is idle still appears. A headless caller has no handle and drives
                // `pump_warm` / `settle_warm` itself.
                if let Some(ah) = ah {
                    ah.update(|s: &mut State, _tx: &mut rune::Tx| s.pump_warm());
                }
            }),
        );
    }

    pub(crate) fn ensure_albums(
        &self,
        fp: u64,
        host: &PlayerHandle,
        lib: Arc<[TrackView]>,
        ah: Option<AppHandle<State>>,
    ) {
        let host = host.clone();
        let done = self.done.clone();
        self.spawn(WarmKey::Albums(fp), ah, move || {
            let albums = crate::build_grouped_albums(&lib, &host);
            lock(&done).push_back(WarmResult::Albums { fp, albums });
        });
    }

    pub(crate) fn ensure_artists(
        &self,
        fp: u64,
        view: crate::config::ArtistCreditView,
        lib: Arc<[TrackView]>,
        ah: Option<AppHandle<State>>,
    ) {
        let done = self.done.clone();
        // `fp` is the caller's `artists_fingerprint` (library fingerprint salted by the
        // credit view), so each view gets a distinct `WarmKey` and cache slot; the worker
        // still needs the view itself to pick the grouping.
        self.spawn(WarmKey::Artists(fp), ah, move || {
            let artists = crate::build_grouped_artists(&lib, view);
            lock(&done).push_back(WarmResult::Artists { fp, artists });
        });
    }

    pub(crate) fn ensure_genres(
        &self,
        fp: u64,
        lib: Arc<[TrackView]>,
        ah: Option<AppHandle<State>>,
    ) {
        let done = self.done.clone();
        // Genres group purely from the track views (no host, no identity stamping), so the
        // worker just needs the library snapshot.
        self.spawn(WarmKey::Genres(fp), ah, move || {
            let genres = crate::views::genres::group_genres(&lib);
            lock(&done).push_back(WarmResult::Genres { fp, genres });
        });
    }

    pub(crate) fn ensure_playlist(
        &self,
        lib_fp: u64,
        id: PlaylistId,
        ent_fp: u64,
        host: &PlayerHandle,
        entries: Vec<PlaylistEntry>,
        ah: Option<AppHandle<State>>,
    ) {
        let host = host.clone();
        let done = self.done.clone();
        self.spawn(WarmKey::Playlist(lib_fp, id, ent_fp), ah, move || {
            let resolved = crate::build_resolved_playlist(&host, &entries);
            lock(&done).push_back(WarmResult::Playlist {
                lib_fp,
                id,
                ent_fp,
                resolved,
            });
        });
    }

    pub(crate) fn ensure_scan(
        &self,
        album: AlbumUidRef,
        prev_digest: Option<u64>,
        host: &PlayerHandle,
        ah: Option<AppHandle<State>>,
    ) {
        let host = host.clone();
        let done = self.done.clone();
        let key = WarmKey::Scan(album.source_uid, album.album_uid);
        self.spawn(key, ah, move || {
            // List the album's side set ONCE, off the UI thread, and digest it. The model is
            // rebuilt only when that digest moved (a side-file-only change the track-only
            // `library_fingerprint` never reflects); an unchanged digest keeps the cached
            // model, so a revisit never rebuilds needlessly.
            let views = host.album_side_views(album);
            let digest = crate::scans::side_set_digest(&views);
            let build = if prev_digest == Some(digest) {
                ScanBuild::Unchanged
            } else {
                ScanBuild::Rebuilt(crate::scan_model_from_views(&host, album, &views))
            };
            lock(&done).push_back(WarmResult::Scan {
                album,
                digest,
                build,
            });
        });
    }

    /// Drain every finished build, clearing its in-flight mark so a later change can
    /// re-schedule it. The caller ([`State::pump_warm`]) caches each result if it is
    /// still fresh (its fingerprint still current).
    pub(crate) fn drain(&self) -> Vec<WarmResult> {
        let mut out = Vec::new();
        {
            let mut q = lock(&self.done);
            while let Some(r) = q.pop_front() {
                out.push(r);
            }
        }
        if !out.is_empty() {
            let mut ifl = lock(&self.inflight);
            for r in &out {
                ifl.remove(&r.key());
            }
        }
        out
    }

    /// No build scheduled, running, or waiting to be pumped. The `settle_warm` loop ends
    /// when this holds. Test-only (the running app never blocks on the warmer).
    #[cfg(test)]
    pub(crate) fn idle(&self) -> bool {
        lock(&self.inflight).is_empty() && lock(&self.done).is_empty()
    }
}
