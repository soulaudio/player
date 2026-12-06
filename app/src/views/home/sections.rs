//! Home full-width sections: Genres and the crate-digging band.
#![forbid(unsafe_code)]

use rune::{Cursor, El, col, el, icon, row};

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

/// How many album tiles the crate-digging band shows. `pub(crate)` (not
/// `pub(super)`): re-exported crate-wide from `views::home` so
/// [`State::home_picks`](crate::State::home_picks) can size its rediscovery pick
/// without reaching into this module directly; a re-export cannot widen an
/// item's own visibility, so the item itself must already be `pub(crate)`.
pub(crate) const CRATE_TILES: usize = 8;

/// `album_card`'s element key is fixed as `"album-{slot}"`; offset the crate band's
/// slots well past the featured band's own `0..=BIG_ALBUM_SLOT` range (see
/// `band.rs`'s `BIG_ALBUM_SLOT`) so the two sections, both on the Home page in the
/// same view build, never share a key. A duplicate key crashes Rune, the same
/// reason `discography_body` namespaces its own keys.
const CRATE_SLOT_BASE: usize = 1000;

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

    // The rediscovery-biased pick, memoized (with the featured band's picks) by
    // (library fingerprint, Home seed): see `State::home_picks`.
    let home_picks = s.home_picks();
    let picks = &home_picks.crate_albums;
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
