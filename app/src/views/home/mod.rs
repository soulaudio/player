//! Home: a bento landing page. A hero (greeting, one-line summary, and a
//! Play-all button) sits over a responsive featured band (today's Time
//! Capsule or a Recently-Played/Random mix, falling back to a random album
//! when the library has no history match, with a nudge to enable history
//! when it's off), a Genres section, and a re-rollable crate-digging band.
//! Our focused take on the original's Home tab.
#![forbid(unsafe_code)]

mod band;
// `pub(crate)` (not the plain-private default): `State::home_picks` (main.rs) calls
// `pick::rediscover` / `pick::sample_excluding` directly to build the memoized pick
// layer, so the module itself must be reachable from outside `home`, not just its
// `HOME_SEED_STEP` re-export below.
pub(crate) mod pick;
mod sections;

/// Re-exported so [`State::home_picks`] can size its band-pool sample without
/// reaching into the private `band` submodule.
pub(crate) use band::SMALL_TILES;
/// Re-exported so `State` can name the Home re-roll step without reaching into
/// the `pick` submodule directly.
pub(crate) use pick::HOME_SEED_STEP;
/// Re-exported so [`State::home_picks`] can size its crate-digging pick without
/// reaching into the private `sections` submodule.
pub(crate) use sections::CRATE_TILES;

use rune::{Cursor, Cx, El, ScrollSpec, col, el, icon, row, text};
use soul_player_host::Command;

use crate::State;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::icons;

/// Side of a Home album preview tile.
const TILE: f32 = 132.0;
/// How many album tiles the preview shows.
const PREVIEW: usize = 12;

/// Home's cold-first-visit SKELETON (F-P1): the greeting over a muted summary bar and a
/// preview grid of placeholder tiles, shown while the album + artist groupings build off the
/// UI thread. Home is the DEFAULT landing route, so its first paint must never stall on the
/// O(library) grouping; the real hero + tiles stream in the frame the groupings land. Reuses
/// the muted fill only, so no new copy. Mirrors the real page's layout keys (`home` /
/// `home-content` / `home-hero` / `home-albums-section` / `home-albums`) so the swap is seamless.
fn home_skeleton(p: &Palette) -> El {
    let hero = col()
        .key("home-hero")
        .gap(space::MD)
        .child(
            text(t!("home.greeting").to_string())
                .font(type_::DISPLAY)
                .color(p.fg),
        )
        .child(
            el().key("home-skeleton-summary")
                .h(type_::CAPTION.line_height)
                .w(280.0)
                .radius(radius::SM)
                .fill(p.muted),
        );

    let mut grid = row()
        .key("home-albums")
        .role("grid")
        .flex_wrap()
        .gaps(space::MD, space::GUTTER);
    for slot in 0..PREVIEW {
        grid = grid.child(
            col()
                .key(format!("home-album-{slot}"))
                .w(TILE)
                .gap(space::XS)
                .child(
                    el().key("home-tile-cover")
                        .size(TILE, TILE)
                        .radius(radius::MD)
                        .fill(p.muted),
                )
                .child(
                    el().key("skeleton-line")
                        .h(type_::ITEM.line_height)
                        .w(TILE * 0.7)
                        .radius(radius::SM)
                        .fill(p.muted),
                ),
        );
    }
    let section = col()
        .key("home-albums-section")
        .gap(space::MD)
        .child(
            text(t!("nav.albums").to_string())
                .font(type_::TITLE)
                .color(p.fg),
        )
        .child(grid);

    col().key("home").grow(1.0).min_h(0.0).child(
        col()
            .key("home-content")
            .padding(space::PANE)
            .gap(space::SECTION)
            .child(hero)
            .child(section)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .scroll_edge_fade(24.0)
            .grow(1.0)
            .min_h(0.0),
    )
}

/// The Home page: a hero (greeting + library summary + Play all) over the
/// featured band, a Genres section, and a crate-digging band. Empty libraries
/// get a gentle "add a source" nudge instead of the bento sections.
pub fn home_page(s: &State, p: &Palette, cx: &Cx<State>, scale: f32) -> El {
    let tracks = s.library.len();
    let empty = tracks == 0;
    // The album + artist groupings are MEMOIZED and built OFF the UI thread on a cold first
    // visit (F-P1). Home is the DEFAULT landing route, so its first paint must never stall on
    // the O(library) grouping (260-564 ms on the real library); until BOTH land, paint a
    // skeleton that streams the real hero + preview tiles in a frame or two later. An empty
    // library needs no grouping (no albums/artists), so it renders its nudge straight away.
    // Both `*_ready` calls run even when one is pending, so each schedules its own build.
    let grouped = if empty {
        None
    } else {
        let albums_ready = s.grouped_albums_ready();
        let artists_ready = s.grouped_artists_ready();
        match (albums_ready, artists_ready) {
            (Some(albums), Some(artists)) => Some((albums, artists.len())),
            _ => return home_skeleton(p),
        }
    };
    let album_count = grouped.as_ref().map_or(0, |(a, _)| a.len());
    let artists = grouped.as_ref().map_or(0, |(_, n)| *n);
    // The whole-library play context, memoized (shared `Rc`) rather than a fresh
    // full-library id Vec allocated every frame just to seed the Play-all closure.
    let play_ids = s.visible_tracks("").1;
    // The Home pane's measured width (from the PREVIOUS frame's layout, under the
    // `.key("home")` root below), read fresh each frame so the band/genres/crate
    // sections can lay out responsively. Falls back to a sane desktop width before
    // the first layout pass lands.
    let pane_w = cx.layout_size("home").map_or(820.0, |[w, _]| w);

    let summary = t!(
        "home.summary",
        tracks => tracks,
        albums => album_count,
        artists => artists,
    )
    .to_string();

    let mut hero = col()
        .key("home-hero")
        .gap(space::MD)
        .child(
            text(t!("home.greeting").to_string())
                .font(type_::DISPLAY)
                .color(p.fg),
        )
        .child(text(summary).font(type_::CAPTION).color(p.text_secondary));
    if !empty {
        // Wrap in a row so the pill takes its content width (left-aligned) rather
        // than stretching the full pane like a col child would.
        hero = hero.child(
            row().key("home-actions").child(
                // The same primary pill as the album/artist pages, plays the
                // whole library from the top.
                el().key("home-play-all")
                    .role("button")
                    .label(t!("album.playAll").to_string())
                    .focusable(true)
                    .px(space::XL)
                    .py(space::MD)
                    .radius(radius::FULL)
                    .fill(p.primary)
                    .cursor(Cursor::Pointer)
                    .hover(p.bg.alpha(fx::HOVER_FILL))
                    .press(p.bg.alpha(fx::PRESS_FILL))
                    .on_press(move |st: &mut State| {
                        st.host.send(Command::PlayContext {
                            ids: play_ids.to_vec(),
                            start: 0,
                        });
                    })
                    .child(
                        row()
                            .gap(space::SM)
                            .center_y()
                            .child(icon(&icons::PLAY, 20.0).color(p.bg))
                            .child(text(t!("album.playAll").to_string()).color(p.bg)),
                    ),
            ),
        );
    }

    let mut content = col()
        .key("home-content")
        .padding(space::PANE)
        .gap(space::SECTION)
        .child(hero);

    if empty {
        content = content.child(
            col()
                .key("home-empty")
                .gap(space::XS)
                .child(
                    text(t!("library.noMusic").to_string())
                        .font(type_::ITEM)
                        .color(p.text_secondary),
                )
                .child(
                    text(t!("library.noMusicHint").to_string())
                        .font(type_::CAPTION)
                        .color(p.text_secondary.alpha(0.7)),
                ),
        );
    } else {
        content = content
            .child(band::featured_band(s, p, pane_w, scale))
            .child(sections::genres_section(s, p, pane_w, scale))
            .child(sections::crate_digging(s, p, pane_w, scale));
    }

    col().key("home").grow(1.0).min_h(0.0).child(
        content
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .scroll_edge_fade(24.0)
            .grow(1.0)
            .min_h(0.0),
    )
}

/// A full-width section's title row, with an optional pressable "see all" link
/// on the trailing edge that navigates to `route`. Shared by the band, genres,
/// and crate-digging sections (Task 6) so their headers stay visually and
/// behaviorally identical.
pub(super) fn section_header(title: &str, see_all: Option<crate::Route>, p: &Palette) -> El {
    let mut r = row().key("home-section-header").center_y().child(
        text(title.to_string())
            .font(type_::TITLE)
            .color(p.fg)
            .grow(1.0),
    );
    if let Some(route) = see_all {
        r = r.child(
            el().key("home-see-all")
                .role("button")
                .label(t!("home.seeAll").to_string())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .child(
                    text(t!("home.seeAll").to_string())
                        .font(type_::CAPTION)
                        .color(p.text_secondary),
                )
                .on_press(move |st: &mut State| {
                    crate::navigate_to(st, route, None, None, None, None);
                }),
        );
    }
    r
}
