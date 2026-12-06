//! Home full-width sections: the genre-discovery pick and the crate-digging band.
#![forbid(unsafe_code)]

use rune::{El, col, row};

use crate::State;
use crate::theme::Palette;
use crate::ui::space;
use crate::views::albums::album_card;

/// How many of the genre-discovery section's matching albums
/// [`State::home_genre_pick`](crate::State::home_genre_pick) samples (Task 2): a
/// comfortable one-row max, since the view below shows only
/// `min(cols, picks.len())` of them anyway (so the row stays perfectly aligned,
/// never a ragged partial second row). `pub(crate)` (not `pub(super)`):
/// re-exported crate-wide from `views::home` so `home_genre_pick` can size its
/// sample without reaching into this module directly, the same reason
/// [`CRATE_TILES`] is.
pub(crate) const GENRE_DISC_MAX: usize = 8;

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

/// `album_card`'s element key is fixed as `"album-{slot}"`; offset the
/// genre-discovery section's slots well past the featured band's
/// (`0..=BIG_ALBUM_SLOT`) and the crate-digging band's (`CRATE_SLOT_BASE..`) so
/// all three Home sections, built in the same view, never share a key. See
/// `CRATE_SLOT_BASE`'s doc for why a collision crashes Rune.
const GENRE_DISC_SLOT_BASE: usize = 2000;

/// Each shelf tile's BASE width. The genre + crate sections are Spotify-style
/// horizontal filmstrips (`scroll_x`): the row scrolls when its cards overflow a
/// narrow pane, and the cards share any extra room so a wide pane fills instead of
/// trailing off, rather than reflowing to the responsive column count the featured
/// band uses. A touch above [`grid::MIN_CARD`](crate::views::grid::MIN_CARD) so the
/// covers read clearly even on the narrowest window.
const SHELF_CARD_W: f32 = 168.0;

/// The Home genre-discovery section: a random genre's header ("More from
/// {genre}") over a horizontal shelf (`scroll_x`) of up to [`GENRE_DISC_MAX`] of
/// its albums, re-rolling to a fresh genre on its own ~3-minute timer (the
/// `Event::Tick` arm of `State::apply`) or on the Home page's single global
/// refresh control (`crate::refresh_home_all`). Replaces the former static
/// Genres preview (Task 2): a genre tile with no play surface was a dead end,
/// while a handful of its actual albums is browsable and playable like the
/// rest of the bento. An empty library, or a chosen genre whose albums didn't
/// survive into [`Album::genres`](crate::views::albums::Album::genres),
/// renders nothing.
pub(super) fn genre_discovery_section(s: &State, p: &Palette, scale: f32) -> El {
    let disc = s.home_genre_pick();
    if disc.albums.is_empty() {
        return col().key("home-genre-disc");
    }
    let Some(albums) = s.grouped_albums_ready() else {
        return col().key("home-genre-disc");
    };

    // A horizontal filmstrip (`scroll_x`): the chosen genre's albums at a fixed
    // tile width, scrolling when they overflow the pane rather than wrapping. The
    // `scroll_edge_fade` softens the left/right edges so a half-tile at the margin
    // reads as "more this way", the Spotify shelf cue.
    let mut strip = row()
        .key("home-genre-shelf")
        .gap(space::GUTTER)
        .scroll_x()
        .scroll_edge_fade(space::XL);
    for (slot, &i) in disc.albums.iter().take(GENRE_DISC_MAX).enumerate() {
        strip = strip.child(album_card(
            s,
            p,
            GENRE_DISC_SLOT_BASE + slot,
            &albums[i],
            SHELF_CARD_W,
            scale,
        ));
    }

    col()
        .key("home-genre-disc")
        .gap(space::MD)
        .child(super::section_header(
            &t!("home.moreFrom", genre => disc.genre.clone()),
            Some(crate::Route::Genres),
            p,
        ))
        .child(strip)
}

/// The crate-digging band: a re-rollable, visually distinct strip of album
/// tiles that skews away from recently played albums, rerolled by the Home
/// page's single global refresh control (`crate::refresh_home_all`); an empty
/// or not-yet-ready library renders nothing.
pub(super) fn crate_digging(s: &State, p: &Palette, scale: f32) -> El {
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

    // The rediscovery picks as a horizontal filmstrip, like the genre shelf above.
    let mut strip = row()
        .key("home-crate-shelf")
        .gap(space::GUTTER)
        .scroll_x()
        .scroll_edge_fade(space::XL);
    for (slot, &i) in picks.iter().take(CRATE_TILES).enumerate() {
        strip = strip.child(album_card(
            s,
            p,
            CRATE_SLOT_BASE + slot,
            &albums[i],
            SHELF_CARD_W,
            scale,
        ));
    }

    col()
        .key("home-crate")
        .gap(space::MD)
        .child(super::section_header(
            &t!("home.crateDigging"),
            Some(crate::Route::Albums),
            p,
        ))
        .child(strip)
}
