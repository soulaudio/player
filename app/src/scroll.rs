//! Scroll-position helpers: the route -> list-viewport-key map and a per-viewport
//! offset registry. rune drops a viewport's scroll offset the moment it unmounts
//! (the content pane renders one route per frame), so a list loses its place when
//! you open a detail page. These let navigation save the offset before it unmounts
//! and restore it on the way back. See docs/adr and the preserve-list-scroll spec.
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;

use crate::Route;

/// The scroll viewport key for a route's primary list/grid, or None for a route with
/// no single list to remember (Home, Settings). Keys match each view's scroll
/// container (albums_page "albums-scroll", library "tracks", etc.).
pub(crate) fn scroll_key_for(route: Route) -> Option<&'static str> {
    Some(match route {
        Route::Albums => "albums-scroll",
        Route::Artists => "artists-scroll",
        Route::Library => "tracks",
        Route::Genres => "genres-scroll",
        Route::Genre => "genre-tracks-scroll",
        Route::Playlists => "playlists-scroll",
        Route::Playlist => "playlist-tracks-scroll",
        Route::Album => "album-detail-content",
        Route::Artist => "artist-detail-content",
        Route::Lyrics => "lyrics-page-scroll",
        Route::NowPlaying => "np-content",
        // Metadata review keeps no cross-navigation scroll memory (like Home /
        // Settings): a fresh review session always opens at the top.
        Route::Home | Route::Settings | Route::Metadata => return None,
    })
}

thread_local! {
    /// The last offset each tracked viewport reported through `on_scroll_offset`,
    /// keyed by viewport key. UI-thread only (rune runs the view on one thread), so a
    /// thread_local is sufficient and needs no lock. Survives a viewport unmount (rune
    /// drops ITS copy; this one is what navigation reads to save the position).
    static OFFSETS: RefCell<HashMap<String, f32>> = RefCell::new(HashMap::new());
}

/// Record a viewport's current vertical scroll offset (called from `on_scroll_offset`).
pub(crate) fn record(key: &str, y: f32) {
    OFFSETS.with(|m| {
        m.borrow_mut().insert(key.to_string(), y);
    });
}

/// The last recorded offset for `key`, or None if it has never scrolled.
pub(crate) fn offset(key: &str) -> Option<f32> {
    OFFSETS.with(|m| m.borrow().get(key).copied())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Route;

    #[test]
    fn scroll_key_covers_every_list_route_and_skips_the_rest() {
        assert_eq!(scroll_key_for(Route::Albums), Some("albums-scroll"));
        assert_eq!(scroll_key_for(Route::Artists), Some("artists-scroll"));
        assert_eq!(scroll_key_for(Route::Library), Some("tracks"));
        assert_eq!(scroll_key_for(Route::Genres), Some("genres-scroll"));
        assert_eq!(scroll_key_for(Route::Genre), Some("genre-tracks-scroll"));
        assert_eq!(scroll_key_for(Route::Playlists), Some("playlists-scroll"));
        assert_eq!(
            scroll_key_for(Route::Playlist),
            Some("playlist-tracks-scroll")
        );
        assert_eq!(scroll_key_for(Route::Album), Some("album-detail-content"));
        assert_eq!(scroll_key_for(Route::Artist), Some("artist-detail-content"));
        assert_eq!(scroll_key_for(Route::Lyrics), Some("lyrics-page-scroll"));
        assert_eq!(scroll_key_for(Route::NowPlaying), Some("np-content"));
        assert_eq!(scroll_key_for(Route::Home), None);
        assert_eq!(scroll_key_for(Route::Settings), None);
    }

    #[test]
    fn record_then_offset_round_trips_per_key() {
        record("albums-scroll", 1234.0);
        record("tracks", 7.0);
        assert_eq!(offset("albums-scroll"), Some(1234.0));
        assert_eq!(offset("tracks"), Some(7.0));
        assert_eq!(offset("never-recorded"), None);
    }
}
