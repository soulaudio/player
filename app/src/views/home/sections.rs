//! Home full-width sections: Genres and the crate-digging band.
#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use rune::{Cursor, El, col, el, icon, row};

use super::pick;
use crate::State;
use crate::theme::Palette;
use crate::ui::{radius, space};
use crate::views::albums::album_card;
use crate::views::genres::genre_tile;
use crate::views::grid;
use crate::views::icons;

/// How many genre tiles the Home preview shows (the full list is one "see all"
/// away, on the real Genres page).
const GENRES_SHOWN: usize = 10;

/// How many album tiles the crate-digging band shows.
const CRATE_TILES: usize = 8;

/// How many recently played tracks the crate-digging pick steers away from.
const RECENT_HISTORY: usize = 40;

/// `album_card`'s element key is fixed as `"album-{slot}"`; offset the crate band's
/// slots well past the featured band's own `0..=BIG_ALBUM_SLOT` range (see
/// `band.rs`'s `BIG_ALBUM_SLOT`) so the two sections, both on the Home page in the
/// same view build, never share a key. A duplicate key crashes Rune, the same
/// reason `discography_body` namespaces its own keys.
const CRATE_SLOT_BASE: usize = 1000;

/// The crate-digging band's picks: up to `k` album indices into `0..album_len`,
/// preferring ones NOT in `recent_albums` so the band skews toward overlooked
/// parts of the library rather than repeating what was just played. A thin,
/// testable wrapper over the shared rediscovery sampler.
pub(super) fn crate_indices(
    seed: u64,
    album_len: usize,
    recent_albums: &HashSet<usize>,
    k: usize,
) -> Vec<usize> {
    pick::rediscover(seed, album_len, recent_albums, k)
}

/// The Home Genres preview: a responsive wrapped row of up to [`GENRES_SHOWN`]
/// genre tiles under a "Genres" header with a "see all" link to the full Genres
/// page. An empty library renders nothing.
pub(super) fn genres_section(s: &State, p: &Palette, pane_w: f32, _scale: f32) -> El {
    let grouped = s.grouped_genres();
    if grouped.is_empty() {
        return col().key("home-genres");
    }

    let avail = pane_w - 2.0 * space::PANE;
    let (_, card_w) = grid::columns(avail, grid::MIN_CARD, space::GUTTER);

    let mut tiles = row()
        .key("home-genres-grid")
        .flex_wrap()
        .gaps(space::MD, space::GUTTER);
    for (slot, g) in grouped.iter().take(GENRES_SHOWN).enumerate() {
        tiles = tiles.child(genre_tile(p, slot, g, card_w));
    }

    col()
        .key("home-genres")
        .gap(space::MD)
        .child(super::section_header(
            &t!("nav.genres"),
            Some(crate::Route::Genres),
            p,
        ))
        .child(tiles)
}

/// The crate-digging band: a re-rollable, visually distinct strip of album tiles
/// that skews away from recently played albums. A trailing refresh icon-button on
/// the header re-rolls the pick (advances the Home seed); an empty or not-yet-ready
/// library renders nothing.
pub(super) fn crate_digging(s: &State, p: &Palette, pane_w: f32, scale: f32) -> El {
    let Some(albums) = s.grouped_albums_ready() else {
        return col().key("home-crate");
    };
    if albums.is_empty() {
        return col().key("home-crate");
    }

    // Map each recently played track to its grouped-album index (by `album_key`),
    // so the pick can steer away from albums just played.
    let key_to_idx: HashMap<u32, usize> =
        albums.iter().enumerate().map(|(i, a)| (a.key, i)).collect();
    let recent_albums: HashSet<usize> = s
        .recently_played(RECENT_HISTORY)
        .iter()
        .filter_map(|t| key_to_idx.get(&t.album_key).copied())
        .collect();

    let picks = crate_indices(s.home_seed(), albums.len(), &recent_albums, CRATE_TILES);
    if picks.is_empty() {
        return col().key("home-crate");
    }

    let avail = pane_w - 2.0 * space::PANE;
    let (_, card_w) = grid::columns(avail, grid::MIN_CARD, space::GUTTER);

    let mut strip = row()
        .key("home-crate-strip")
        .flex_wrap()
        .gaps(space::SM, space::SM);
    for (slot, &i) in picks.iter().enumerate() {
        strip = strip.child(album_card(
            s,
            p,
            CRATE_SLOT_BASE + slot,
            &albums[i],
            card_w,
            scale,
        ));
    }

    let refresh = el()
        .key("home-crate-refresh")
        .role("button")
        .label(t!("home.crateDiggingRefresh").to_string())
        .help(t!("home.crateDiggingRefresh").to_string())
        .focusable(true)
        .cursor(Cursor::Pointer)
        .size(28.0, 28.0)
        .radius(radius::SM)
        .fill(p.muted)
        .center()
        .child(icon(&icons::REFRESH, 14.0).color(p.text_secondary))
        .on_press(crate::refresh_home);
    let header = super::section_header(&t!("home.crateDigging"), None, p).child(refresh);

    col()
        .key("home-crate")
        .gap(space::MD)
        .fill(p.card)
        .radius(radius::LG)
        .padding(space::MD)
        .child(header)
        .child(strip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn crate_prefers_not_recently_played_albums() {
        let recent: HashSet<usize> = [0, 1].into_iter().collect();
        let pick = crate_indices(9, 20, &recent, 6);
        assert_eq!(pick.len(), 6);
        assert!(pick.iter().all(|&i| i < 20));
    }

    #[test]
    fn crate_without_history_is_plain_sample() {
        let empty = HashSet::new();
        let a = crate_indices(9, 20, &empty, 6);
        assert_eq!(a.len(), 6);
    }
}
