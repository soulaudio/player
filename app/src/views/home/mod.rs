//! Home: a bento landing page. A hero (greeting, one-line summary, and a
//! Play-all button) sits over a responsive featured band (today's Time
//! Capsule or a Recently-Played/Random mix, falling back to a random album
//! when the library has no history match, with a nudge to enable history
//! when it's off), an auto-rotating genre-discovery section, and a
//! re-rollable crate-digging band. Our focused take on the original's Home tab.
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
/// Re-exported so [`State::home_genre_pick`] can size its genre-discovery sample
/// without reaching into the private `sections` submodule.
pub(crate) use sections::GENRE_DISC_MAX;

use rune::{Cursor, Cx, Drag, El, Phase, ScrollPos, ScrollSpec, Tx, col, el, icon, row, text};
use soul_player_host::{Command, TrackView};

use std::cell::RefCell;
use std::collections::HashMap;

use crate::State;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::icons;
use crate::views::media_card::{CardSpec, media_card};

/// Width of the Home skeleton's small placeholder tile: one of the band's 2x2
/// smalls, or one genre placeholder. Close to `grid::MIN_CARD` so the preview
/// reads at roughly the real grid's density without the skeleton needing a
/// live pane width.
const SMALL_TILE: f32 = 130.0;
/// Width of the Home skeleton's big placeholder tile: on desktop the real
/// band's big tile sits beside a 2x2 of smalls (see `band::desktop_band`), so
/// it spans two smalls plus the gap between them.
const BIG_TILE: f32 = 2.0 * SMALL_TILE + space::GUTTER;
/// How many genre placeholder tiles the skeleton's genre row shows. A skeleton
/// only needs to read as a row, not preview the exact tile count the real
/// genre-discovery section ends up showing.
const GENRE_SLOTS: usize = 5;
/// Height of the Home skeleton's crate-digging placeholder band.
const CRATE_HEIGHT: f32 = 160.0;
/// Generous breathing room below the last bento section so the final row never
/// sits flush against the window bottom, a comfortable page end in the spirit of
/// Spotify's Home. Noticeably deeper than the section gap (a single XXL read as
/// tight once the page scrolled).
const HOME_BOTTOM_PAD: f32 = 3.0 * space::XXL;

/// Home's cold-first-visit SKELETON (F-P1): the greeting over a muted summary bar and
/// muted placeholders shaped like the real bento (a big tile beside a 2x2 of small
/// tiles, a row of genre tiles, and a wide crate-digging band), shown while the album +
/// artist groupings build off the UI thread. Home is the DEFAULT landing route, so its
/// first paint must never stall on the O(library) grouping; the real hero + sections
/// stream in the frame the groupings land. Reuses the muted fill only, so no new copy.
/// Keeps the `home` / `home-content` / `home-hero` keys so the swap to the real page is
/// seamless.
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

    let mut smalls = col().key("home-skeleton-band-smalls").gap(space::GUTTER);
    for row_idx in 0..2 {
        let first = row_idx * 2;
        smalls = smalls.child(
            row()
                .key(format!("home-skeleton-band-smalls-row-{row_idx}"))
                .gap(space::GUTTER)
                .child(
                    el().key(format!("home-skeleton-band-small-{first}"))
                        .size(SMALL_TILE, SMALL_TILE)
                        .radius(radius::MD)
                        .fill(p.muted),
                )
                .child(
                    el().key(format!("home-skeleton-band-small-{}", first + 1))
                        .size(SMALL_TILE, SMALL_TILE)
                        .radius(radius::MD)
                        .fill(p.muted),
                ),
        );
    }
    let band = row()
        .key("home-skeleton-band")
        .gap(space::GUTTER)
        .child(
            el().key("home-skeleton-band-big")
                .size(BIG_TILE, BIG_TILE)
                .radius(radius::LG)
                .fill(p.muted),
        )
        .child(smalls);

    let mut genres = row()
        .key("home-skeleton-genres")
        .flex_wrap()
        .gaps(space::MD, space::GUTTER);
    for slot in 0..GENRE_SLOTS {
        genres = genres.child(
            el().key(format!("home-skeleton-genre-{slot}"))
                .size(SMALL_TILE, SMALL_TILE)
                .radius(radius::MD)
                .fill(p.muted),
        );
    }

    let crate_band = el()
        .key("home-skeleton-crate")
        .h(CRATE_HEIGHT)
        .radius(radius::LG)
        .fill(p.muted);

    col().key("home").grow(1.0).min_h(0.0).child(
        col()
            .key("home-content")
            .padding(space::PANE)
            .pb(HOME_BOTTOM_PAD)
            .gap(space::SECTION)
            .child(hero)
            .child(band)
            .child(genres)
            .child(crate_band)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .scroll_edge_fade(24.0)
            .grow(1.0)
            .min_h(0.0),
    )
}

/// The Home page: a hero (greeting + library summary + Play all) over the
/// featured band, a genre-discovery section, and a crate-digging band. Empty
/// libraries get a gentle "add a source" nudge instead of the bento sections.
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

    // The Home page's single global refresh control (top-right of the greeting
    // line): re-rolls every rotating pick at once (the random/crate-digging
    // picks AND the genre-discovery pick), replacing the former per-section
    // refresh buttons. Same icon/glyph + styling those used.
    let refresh = el()
        .key("home-refresh")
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
        .on_press(crate::refresh_home_all);
    let greeting = row()
        .key("home-greeting-row")
        // Home-content drops its RIGHT padding so the shelves bleed to the edge;
        // put it back HERE so the refresh button keeps its inset from the edge.
        .pr(space::PANE)
        .center_y()
        .child(
            text(t!("home.greeting").to_string())
                .font(type_::DISPLAY)
                .color(p.fg)
                .grow(1.0),
        )
        .child(refresh);

    let mut hero = col()
        .key("home-hero")
        .gap(space::MD)
        .child(greeting)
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
        // No RIGHT padding here, so the horizontal shelves bleed to the window edge
        // (a filmstrip, not a boxed row). The refresh button and the section "See
        // all" links add their own right inset back (greeting row + section_header),
        // so only the covers reach the edge. Left/top keep their inset; the bottom
        // spacer below adds the scroll breathing room.
        .pt(space::PANE)
        .pl(space::PANE)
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
            .child(sections::recently_played_section(s, p, scale))
            .child(sections::genre_discovery_section(s, p, scale))
            .child(sections::crate_digging(s, p, scale));
    }

    // A trailing spacer gives the last section real scrollable breathing room at
    // the bottom. A `.pb()` on the scroll viewport itself does NOT: taffy leaves a
    // scroll container's bottom padding out of the scrollable content size, so it
    // collapses the moment the page scrolls. A sized child always counts.
    content = content.child(el().key("home-bottom-spacer").h(HOME_BOTTOM_PAD));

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

/// Where a section's "See all" link goes: a [`crate::Route`], plus the genre name
/// to open when that route is [`crate::Route::Genre`]. The genre-discovery shelf's
/// link opens ITS OWN genre's page (not the generic Genres list), so the target
/// carries the name; the crate shelf just routes to Albums (no genre).
pub(super) struct SeeAll {
    pub(super) route: crate::Route,
    pub(super) open_genre: Option<String>,
}

/// A full-width section's title row, with an optional pressable "See all" link on
/// the trailing edge. Shared by the band, genre-discovery, and crate-digging
/// sections so their headers stay visually and behaviorally identical.
pub(super) fn section_header(title: &str, see_all: Option<SeeAll>, p: &Palette) -> El {
    // The RIGHT inset home-content drops (so the shelf below bleeds to the edge)
    // lives here instead, keeping the "See all" link clear of the window edge.
    let mut r = row()
        .key("home-section-header")
        .pr(space::PANE)
        .center_y()
        .child(
            text(title.to_string())
                .font(type_::HEADING)
                .color(p.fg)
                .grow(1.0),
        );
    if let Some(sa) = see_all {
        let route = sa.route;
        let open_genre = sa.open_genre;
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
                    crate::navigate_to(st, route, None, None, open_genre.clone(), None);
                }),
        );
    }
    r
}

/// A track tile: the track's cover, title, and artist. Unlike an album tile there
/// is no track detail page, so the body press plays it directly, same as the hover
/// overlay. Shared by the featured band (its Time-Capsule big tile and its
/// Recently-Played smalls) and the Recently-Played shelf.
pub(super) fn track_tile(
    s: &State,
    p: &Palette,
    key: String,
    t: &TrackView,
    card_w: f32,
    scale: f32,
) -> El {
    let title = t.title.clone().unwrap_or_default();
    let subtitle = t.artist.as_deref().map(str::to_string);
    let play_id = t.id;
    media_card(
        s,
        p,
        CardSpec {
            key,
            label: title.clone(),
            title,
            subtitle,
            subtitle_artist: None,
            cover_id: t.id,
            album: t.album_ref,
            cover_override: None,
            circular: false,
            play_ids: vec![t.id],
            remote_source: t.remote_source.clone(),
        },
        card_w,
        scale,
        move |st: &mut State| {
            st.host.send(Command::PlayContext {
                ids: vec![play_id],
                start: 0,
            });
        },
    )
}

thread_local! {
    /// Last reported scroll geometry per shelf key: bridges `on_scroll_offset`
    /// (which knows the live offset + max) to `on_drag_any` (which needs them to
    /// turn pointer travel into a scroll position). Mirrors `views::scrollbar`.
    static SHELF_GEOM: RefCell<HashMap<String, ScrollPos>> = RefCell::new(HashMap::new());
}

/// The shared drag->pan gesture for a shelf keyed `key`: anchors to the scroll
/// offset at the press ([`Drag::data`], read from [`SHELF_GEOM`]) and scrolls to
/// `anchor - travel` so the content follows the pointer. A plain click carries no
/// travel, so its Up leaves the offset where it was (the card's own `on_press`
/// plays it). Used by BOTH the viewport (empty-gap drags) and each card: rune
/// routes a press to the nearest element with `on_press`/`on_drag`, which is the
/// card, not the viewport, so a card that only wired the viewport would swallow the
/// drag. Giving the card the same handler lets a grab anywhere on the strip pan it.
fn drag_pan(key: &str) -> impl Fn(&mut Drag, &mut Tx) + 'static {
    let (kd, ks) = (key.to_string(), key.to_string());
    move |d: &mut Drag, tx: &mut Tx| {
        let Some(at) = SHELF_GEOM.with(|m| m.borrow().get(&kd).copied()) else {
            return;
        };
        let max_x = at.max[0];
        if max_x <= 0.5 {
            return; // nothing to scroll
        }
        match d.phase {
            Phase::Down => d.data = at.offset[0],
            Phase::Move | Phase::Up => {
                let x = (d.data - d.dx).clamp(0.0, max_x);
                tx.scroll_to_x(ks.clone(), x);
            }
        }
    }
}

/// The shelf viewport: record its live scroll geometry (for [`drag_pan`]) and pan
/// on a drag that lands in an empty gap between cards.
pub(super) fn drag_scroll_x(e: El, key: &str) -> El {
    let kg = key.to_string();
    e.on_scroll_offset(move |at| {
        SHELF_GEOM.with(|m| {
            m.borrow_mut().insert(kg.clone(), at);
        });
    })
    .on_drag_any(drag_pan(key))
}

/// Let a card inside shelf `shelf_key` pan the strip on drag (see [`drag_pan`] for
/// why the card, not just the viewport, needs this). The card keeps its `on_press`:
/// a click plays, a drag scrolls.
pub(super) fn card_drag_scroll(card: El, shelf_key: &str) -> El {
    card.on_drag_any(drag_pan(shelf_key))
}
