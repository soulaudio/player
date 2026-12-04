//! The single-slot lyrics cache: holds the parsed lyrics for the now-playing track
//! and nothing else. A now-playing change discards the old slot and kicks a fresh
//! off-thread fetch, because [`PlayerHandle::lyrics_for`] reads and parses a side
//! file off disk and must never run on the UI thread. The result lands back on the
//! UI thread via [`AppHandle::update`], the same shape the media and organize jobs
//! use.
//!
//! One slot is enough: the lyrics surfaces (the Now Playing bottom section and the
//! full-page `Route::Lyrics` view) only ever show the CURRENT track's lyrics, so
//! there is nothing to cache for other tracks.

use std::sync::Arc;

use rune::{AppHandle, Tx};
use soul_player_host::PlayerHandle;
use soul_player_host::lyrics::Lyrics;

use crate::State;

/// The state of the one cached slot.
enum Slot {
    /// A fetch is in flight for the slot's track.
    Loading,
    /// The track has lyrics (synced or plain).
    Loaded(Arc<Lyrics>),
    /// The track was checked and has no lyrics (no sidecar, no embedded tag).
    Absent,
}

/// A one-track lyrics cache, keyed by the now-playing id.
#[derive(Default)]
pub(crate) struct LyricsCache {
    /// The track id the current slot describes. `None` before the first sync (and
    /// whenever nothing is playing).
    track: Option<u32>,
    /// The slot's state, `None` in lock-step with `track == None`.
    slot: Option<Slot>,
}

impl LyricsCache {
    /// React to the now-playing track id. On a change (or first sight) drop the old
    /// slot, mark it `Loading`, and spawn a worker that fetches + parses off-thread
    /// and delivers the result via `app_handle`. A `None` id (nothing playing) clears
    /// the cache. With no handle (headless tests, or before the handle is wired) the
    /// change is NOT committed, so a later call retries once a handle exists.
    pub(crate) fn sync_now_playing(
        &mut self,
        id: Option<u32>,
        host: &PlayerHandle,
        app_handle: Option<&AppHandle<State>>,
    ) {
        if id == self.track {
            return;
        }
        // Clearing to "nothing playing" needs no worker and no handle.
        let Some(id) = id else {
            self.track = None;
            self.slot = None;
            return;
        };
        // A real fetch needs the handle to post its result back. Without one, leave
        // the slot untouched so the next call (once the handle is wired) retries.
        let Some(handle) = app_handle.cloned() else {
            return;
        };
        self.track = Some(id);
        self.slot = Some(Slot::Loading);
        let host = host.clone();
        std::thread::spawn(move || {
            let lyrics = host.lyrics_for(id);
            handle.update(move |s: &mut State, _tx: &mut Tx| {
                s.lyrics.deliver(id, lyrics);
            });
        });
    }

    /// Store a completed fetch, but only if the now-playing track has not moved on
    /// since it was kicked (a stale result for a track we already left is dropped).
    fn deliver(&mut self, id: u32, lyrics: Option<Lyrics>) {
        if self.track != Some(id) {
            return;
        }
        self.slot = Some(match lyrics {
            Some(l) => Slot::Loaded(Arc::new(l)),
            None => Slot::Absent,
        });
    }

    /// The loaded lyrics for the now-playing track, or `None` while loading or when
    /// the track has none.
    pub(crate) fn current(&self) -> Option<&Arc<Lyrics>> {
        match &self.slot {
            Some(Slot::Loaded(l)) => Some(l),
            _ => None,
        }
    }

    /// Whether a fetch is in flight (drives the brief loading state in the view).
    pub(crate) fn is_loading(&self) -> bool {
        matches!(self.slot, Some(Slot::Loading))
    }
}
