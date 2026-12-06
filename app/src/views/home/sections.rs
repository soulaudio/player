//! Home full-width sections: the genre-discovery pick and the crate-digging band.
#![forbid(unsafe_code)]

use rune::{Cursor, El, col, el, icon, row};

use crate::State;
use crate::theme::Palette;
use crate::ui::{radius, space};
use crate::views::albums::album_card;
use crate::views::grid;
use crate::views::icons;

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

/// The Home genre-discovery section: a random genre's header ("More from
/// {genre}") over a single aligned row of up to [`GENRE_DISC_MAX`] of its
/// albums, re-rolling to a fresh genre on its own ~3-minute timer (the
/// `Event::Tick` arm of `State::apply`), distinct from the crate-digging band's
/// manually-refreshed pick. Replaces the former static Genres preview (Task 2):
/// a genre tile with no play surface was a dead end, while a handful of its
/// actual albums is browsable and playable like the rest of the bento. An empty
/// library, or a chosen genre whose albums didn't survive into
/// [`Album::genres`](crate::views::albums::Album::genres), renders nothing.
pub(super) fn genre_discovery_section(s: &State, p: &Palette, pane_w: f32, scale: f32) -> El {
    let disc = s.home_genre_pick();
    if disc.albums.is_empty() {
        return col().key("home-genre-disc");
    }
    let Some(albums) = s.grouped_albums_ready() else {
        return col().key("home-genre-disc");
    };

    let avail = pane_w - 2.0 * space::PANE;
    let (cols, card_w) = grid::columns(avail, grid::MIN_CARD, space::GUTTER);

    let mut tiles = row()
        .key("home-genre-disc-grid")
        .flex_wrap()
        .gaps(space::MD, space::GUTTER);
    for (slot, &i) in disc.albums.iter().take(cols).enumerate() {
        tiles = tiles.child(album_card(
            s,
            p,
            GENRE_DISC_SLOT_BASE + slot,
            &albums[i],
            card_w,
            scale,
        ));
    }

    col()
        .key("home-genre-disc")
        .gap(space::MD)
        .child(super::section_header(
            &t!("home.moreFrom", genre => disc.genre.clone()),
            None,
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
        .gaps(space::MD, space::GUTTER);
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
        .child(header)
        .child(strip)
}
