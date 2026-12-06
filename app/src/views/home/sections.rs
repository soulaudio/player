//! Home full-width sections: the genre-discovery pick and the crate-digging band.
#![forbid(unsafe_code)]

use rune::{El, col, el, row};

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
pub(crate) const GENRE_DISC_MAX: usize = 10;

/// How many album tiles the crate-digging band shows. `pub(crate)` (not
/// `pub(super)`): re-exported crate-wide from `views::home` so
/// [`State::home_picks`](crate::State::home_picks) can size its rediscovery pick
/// without reaching into this module directly; a re-export cannot widen an
/// item's own visibility, so the item itself must already be `pub(crate)`.
pub(crate) const CRATE_TILES: usize = 10;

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

/// Each shelf card's fixed width (and the resolution its cover is decoded at). The
/// genre, crate, and recents sections are Spotify-style horizontal filmstrips
/// (`scroll_x`) whose cards keep one comfortable size, close to the featured band's
/// own tiles, and the row scrolls when they overflow the pane. Fixed via
/// [`shelf_tile`]: `media_card` cards otherwise `grow` to fill (see its `max_w`), and
/// a grown card upscales its cover (decoded at this width) to the grown size, which
/// is exactly why the covers read soft before this cap.
const SHELF_CARD_W: f32 = 200.0;

/// Pin a shelf card to exactly [`SHELF_CARD_W`]. `media_card` cards carry a `grow`,
/// so inside a `scroll_x` row (whose content fills at least the viewport) they
/// stretch and then upscale their cover. `max_w` is the hard cap `.w()` alone is
/// not: it holds the card at its native, cover-sharp size. `slot` keys the wrapper
/// uniquely across the three shelves.
fn shelf_tile(slot: usize, card: El) -> El {
    el().key(format!("home-shelf-tile-{slot}"))
        .w(SHELF_CARD_W)
        .max_w(SHELF_CARD_W)
        .child(card)
}

/// How many recently-played tracks the Recents shelf shows at most.
const RECENTS_TILES: usize = 12;

/// [`shelf_tile`] wrapper-key base for the Recents shelf, clear of the crate shelf's
/// (`CRATE_SLOT_BASE`) and the genre shelf's (`GENRE_DISC_SLOT_BASE`) so no two
/// wrappers in one Home build share a key (a duplicate crashes Rune).
const RECENTS_SLOT_BASE: usize = 3000;

/// The Home "Recently played" shelf: a horizontal filmstrip of the ALBUMS you
/// recently played from, newest-first and deduped, the Spotify jump-back-in row
/// above the discovery sections. Shows the context (albums), not individual tracks,
/// and counts quick samples too (an album is "recent" if you opened it), so a
/// browse session fills it rather than only the handful of scrobble-qualified
/// tracks. Driven by listening history: renders NOTHING when history is off or
/// nothing has been played (the featured band already carries the enable-history
/// nudge, so an empty shelf would just be noise).
pub(super) fn recently_played_section(s: &State, p: &Palette, scale: f32) -> El {
    let albums = s.recently_played_albums(RECENTS_TILES);
    if albums.is_empty() {
        return col().key("home-recents");
    }

    let mut strip = row()
        .key("home-recents-shelf")
        .gap(space::GUTTER)
        .scroll_x();
    for (i, a) in albums.iter().enumerate() {
        let n = RECENTS_SLOT_BASE + i;
        let card = super::card_drag_scroll(
            album_card(s, p, n, a, SHELF_CARD_W, scale),
            "home-recents-shelf",
        );
        strip = strip.child(shelf_tile(n, card));
    }
    let strip = super::drag_scroll_x(strip, "home-recents-shelf");

    col()
        .key("home-recents")
        .gap(space::MD)
        .child(super::section_header(
            &t!("home.recentlyPlayed"),
            Some(super::SeeAll {
                route: crate::Route::Library,
                open_genre: None,
            }),
            p,
        ))
        .child(strip)
}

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

    // A horizontal filmstrip (`scroll_x`): the chosen genre's albums at a fixed tile
    // width, scrolling when they overflow the pane rather than wrapping. Pannable by
    // mouse drag (`drag_scroll_x`), not only wheel/trackpad.
    let mut strip = row().key("home-genre-shelf").gap(space::GUTTER).scroll_x();
    for (slot, &i) in disc.albums.iter().take(GENRE_DISC_MAX).enumerate() {
        let n = GENRE_DISC_SLOT_BASE + slot;
        let card = super::card_drag_scroll(
            album_card(s, p, n, &albums[i], SHELF_CARD_W, scale),
            "home-genre-shelf",
        );
        strip = strip.child(shelf_tile(n, card));
    }
    let strip = super::drag_scroll_x(strip, "home-genre-shelf");

    col()
        .key("home-genre-disc")
        .gap(space::MD)
        .child(super::section_header(
            &t!("home.moreFrom", genre => disc.genre.clone()),
            // "See all" opens THIS genre's own page, not the generic Genres list.
            Some(super::SeeAll {
                route: crate::Route::Genre,
                open_genre: Some(disc.genre.clone()),
            }),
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
    let mut strip = row().key("home-crate-shelf").gap(space::GUTTER).scroll_x();
    for (slot, &i) in picks.iter().take(CRATE_TILES).enumerate() {
        let n = CRATE_SLOT_BASE + slot;
        let card = super::card_drag_scroll(
            album_card(s, p, n, &albums[i], SHELF_CARD_W, scale),
            "home-crate-shelf",
        );
        strip = strip.child(shelf_tile(n, card));
    }
    let strip = super::drag_scroll_x(strip, "home-crate-shelf");

    col()
        .key("home-crate")
        .gap(space::MD)
        .child(super::section_header(
            &t!("home.crateDigging"),
            Some(super::SeeAll {
                route: crate::Route::Albums,
                open_genre: None,
            }),
            p,
        ))
        .child(strip)
}
