//! Genres browse: a responsive grid of card tiles (name + track count) that
//! drills into a genre's tracks. Genres carry no cover art, so each tile is a
//! flat card on the muted surface rather than the album-art square, matching
//! the original's genre card grid. Groups the flat library by genre; the backend's
//! `BrowseAxis::Genre` order already clusters a genre's tracks together, and the
//! importer's "Unknown Genre" is a real, keep-able bucket. The detail list reuses the
//! shared `views::track_row` (full Tracks-table parity: cover thumbnails, columns, sort),
//! and `grid::responsive_grid` so the tile grid columns the same as Albums/Artists.
#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use rune::{Cursor, Cx, El, GrowthSpec, ScrollSpec, col, el, row, text};
use soul_player_host::{TrackView, generated_cover};

use crate::State;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::albums::fmt_total_dur;
use crate::views::detail_page::{HeroArt, detail_actions, detail_hero};
use crate::views::grid;
use crate::views::icons;
use crate::views::player::{group_remote_source, remote_badge_for};
use crate::views::track_row::{
    TrackNumber, TrackRow, detail_is_mobile, detail_row_width, track_header_row, track_row,
};

/// One grouped genre: its display name, every track id (in library order) for
/// Play All / the detail list, and whether every one of its tracks streams from
/// the same remote host (`None` for a local or mixed-source genre, see
/// [`group_remote_source`]).
pub(crate) struct Genre {
    pub(crate) name: String,
    ids: Vec<u32>,
    /// Summed track duration (seconds), accumulated once at group time so the detail header
    /// doesn't re-sum (and re-hash the library fingerprint via `s.track`) over every member track
    /// on every frame. A dominant genre is ~O(library), so the per-frame sum was a real stall.
    total_secs: f64,
    remote_source: Option<String>,
}

/// Every genre a track belongs to, in order and de-duplicated: the full multi-genre
/// membership (`t.genres`, so a `Rock; Pop` track belongs under BOTH Rock and Pop),
/// falling back to the single primary `t.genre` (then the "Unknown" bucket) for a
/// single-genre track, where `t.genres` is empty. So a single-genre library groups
/// exactly as it did before multi-genre membership existed.
fn genre_names(t: &TrackView) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for g in &t.genres {
        let g = g.as_ref();
        if !g.is_empty() && !names.iter().any(|existing| existing == g) {
            names.push(g.to_string());
        }
    }
    if !names.is_empty() {
        return names;
    }
    // Empty multi-genre list (the common single-genre case): fall back to the primary.
    // A Fix-Tags edit collapses a multi-value genre to a single "; "-joined string and
    // clears `t.genres`, so split the primary the same way `attribution` splits a combined
    // artist: a "Rock; Pop" edit must still produce BOTH a Rock and a Pop page, not one
    // combined bucket. A plain single genre ("Rock") has no ';' and is returned unchanged,
    // so a single-genre library groups exactly as before.
    match t.genre.as_deref().filter(|g| !g.is_empty()) {
        Some(g) => {
            let mut parts: Vec<String> = Vec::new();
            for p in g.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                if !parts.iter().any(|existing| existing == p) {
                    parts.push(p.to_string());
                }
            }
            if parts.is_empty() {
                vec![t!("library.unknown").to_string()]
            } else {
                parts
            }
        }
        None => vec![t!("library.unknown").to_string()],
    }
}

/// Group the flat library by genre, preserving first-seen (library) order so the list
/// follows the baked `Genre` axis clustering. A track is attributed to every genre
/// [`genre_names`] yields for it (its full multi-genre membership), falling back to the
/// single primary / shared "Unknown" bucket for a single-genre track.
pub(crate) fn group_genres(library: &[TrackView]) -> Vec<Genre> {
    let mut genres: Vec<Genre> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for t in library {
        // `genre_names` already de-dupes within a track, so each (track, genre) pair
        // pushes the id at most once; a track's duration counts toward EACH genre it
        // belongs to (matching the multi-membership id push).
        for name in genre_names(t) {
            let i = *index.entry(name.clone()).or_insert_with(|| {
                genres.push(Genre {
                    name,
                    ids: Vec::new(),
                    total_secs: 0.0,
                    remote_source: None, // resolved below, once every member track is known
                });
                genres.len() - 1
            });
            genres[i].ids.push(t.id);
            genres[i].total_secs += t.duration_secs;
        }
    }
    // See `group_albums`' matching second pass: a track id -> remote_source map
    // avoids an O(n²) `library.iter().find` per id.
    let remote_by_id: HashMap<u32, &Option<String>> =
        library.iter().map(|t| (t.id, &t.remote_source)).collect();
    for genre in &mut genres {
        genre.remote_source = group_remote_source(
            genre
                .ids
                .iter()
                .filter_map(|id| remote_by_id.get(id).copied()),
        );
    }
    genres
}

/// The genre name to SHOW for `name`, localized to the current UI locale. Genre identity
/// and grouping key on the canonical English name (stable, from core canonicalization),
/// so this is pure presentation: a curated `genre.<slug>` translation (en/de/es/zh/cs/ja)
/// renders common genres in the settings language, and any genre without a translation
/// falls back to the English canonical name unchanged. Mirrors Apple Music's "stable id,
/// localized name": localization never regroups, re-sorts, or needs a rescan.
pub(crate) fn localize_genre(name: &str) -> String {
    let key = format!("genre.{}", genre_slug(name));
    let localized = t!(key.as_str());
    if localized.as_ref() == key.as_str() {
        // No translation for this genre; show the canonical English name as-is.
        name.to_string()
    } else {
        localized.into_owned()
    }
}

/// Slugify a canonical genre name into its `genre.<slug>` i18n key component: lowercase,
/// and each run of non-alphanumerics becomes a single `_` ("Hip-Hop" -> "hip_hop",
/// "Drum & Bass" -> "drum_bass", "R&B" -> "r_b", "Unknown Genre" -> "unknown_genre").
/// Deterministic so the key is stable across runs.
fn genre_slug(name: &str) -> String {
    let mut s = String::with_capacity(name.len());
    let mut prev_us = true; // start true so leading non-alnum never adds a leading '_'
    for c in name.chars() {
        if c.is_alphanumeric() {
            s.extend(c.to_lowercase());
            prev_us = false;
        } else if !prev_us {
            s.push('_');
            prev_us = true;
        }
    }
    while s.ends_with('_') {
        s.pop();
    }
    s
}

/// One genre tile: the genre name (bold) and its track count beneath, on a
/// card background (the original's genre card grid; genres carry no cover
/// art, so the tile is a flat card rather than an album-art square). Clicking
/// it opens the genre's detail page (its track list + Play All).
pub(crate) fn genre_tile(p: &Palette, slot: usize, g: &Genre, card_w: f32) -> El {
    // `name` drives navigation (open_genre keys on the canonical English name); the shown
    // text + a11y label are localized to the UI locale.
    let name = g.name.clone();
    let shown = localize_genre(&g.name);
    let title = text(shown.clone())
        .font(type_::ITEM_STRONG)
        .color(p.fg)
        .truncate();
    // A subtle cloud badge when every track in this genre streams from the same
    // remote host; nothing renders for a local/mixed genre, same unremarked
    // default as the album/artist cards and the track rows.
    let title_row: El = if let Some(host) = &g.remote_source {
        row()
            .key(format!("genre-tile-title-{slot}"))
            .gap(space::XS)
            .center_y()
            .min_w(0.0)
            .child(title.grow(1.0))
            .child(remote_badge_for(
                &format!("genre-tile-remote-{slot}"),
                host,
                p,
            ))
    } else {
        title
    };

    col()
        .key(format!("genre-tile-{slot}"))
        .role("button")
        .label(shown)
        .focusable(true)
        // Fixed to the computed column width (like the album/artist cards'
        // `size(card_w, ..)`), so every tile is exactly the same width and a
        // partial last row aligns left with the rows above rather than the last
        // tile stretching to fill the leftover space.
        .w(card_w)
        .fill(p.card)
        .radius(radius::MD)
        .padding(space::MD)
        .gap(space::XXS)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .child(title_row)
        .child(
            text(crate::views::library::tracks_label(g.ids.len()))
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
        .on_press(move |st: &mut State| {
            crate::navigate_to(
                st,
                crate::Route::Genre,
                None,
                None,
                Some(name.clone()),
                None,
            );
        })
}

/// The Genres page: a responsive grid of genre card tiles, scrolled vertically.
/// Mirrors the Albums/Artists grid (`grid::responsive_grid`), just without
/// cover art.
/// A genre tile's height (title + track-count + padding): its `virtual_grid` row
/// stride, since the tile has no cover.
const GENRE_TILE_H: f32 = 64.0;

/// A detail-page track row's estimated height, the stride the genre-detail track
/// list's `virtual_rows` windows by until rows are measured.
const DETAIL_ROW_EST_H: f32 = 40.0;

/// A neutral SKELETON for the Genres grid, shown while the off-thread genre grouping is still
/// building (F-P1) so the cold first visit appears instantly instead of stalling on the
/// O(library) grouping, exactly as the Albums/Artists grids do. Cover-LESS placeholder tiles
/// mirroring [`genre_tile`]'s shape (a flat card with a title bar + a count bar) on the same
/// responsive grid + virtualization + row stride, so the swap to the real tiles does not jump.
/// The Albums/Artists `grid::skeleton_grid` is cover-ful, so the genre grid builds its own.
fn genres_skeleton(s: &State, p: &Palette, pane: f32) -> El {
    let search = crate::views::library::search_box(
        &s.genre_search,
        "genres-search",
        t!("genres.searchPlaceholder", count => 0).to_string(),
        p,
        |st: &mut State| &mut st.genre_search,
    );
    let search_bar = crate::views::library::page_search_bar("genres", search, None);
    // Enough tiles to over-fill a tall viewport; `virtual_grid` builds only the on-screen window.
    let (cols, _) = grid::responsive_grid(pane, grid::MIN_CARD, space::GUTTER);
    let count = cols.max(1) * 8;
    let (fill, card) = (p.muted, p.card);
    let grid = grid::virtual_grid(
        "genres-grid",
        pane,
        count,
        0.0, // cover-less, like the real genre grid
        GENRE_TILE_H,
        Rc::new(move |_s: &State, _pos: usize, card_w: f32| {
            col()
                .key("genre-skeleton-tile")
                .w(card_w)
                .fill(card)
                .radius(radius::MD)
                .padding(space::MD)
                .gap(space::XXS)
                .child(
                    el().key("genre-skeleton-title")
                        .h(12.0)
                        .w(card_w * 0.6)
                        .radius(radius::SM)
                        .fill(fill),
                )
                .child(
                    el().key("genre-skeleton-count")
                        .h(10.0)
                        .w(card_w * 0.3)
                        .radius(radius::SM)
                        .fill(fill),
                )
        }),
    );
    col()
        .key("genres")
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(search_bar)
        .child(crate::views::scrollbar::attach_managed(
            col()
                .key("genres-scroll")
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(24.0)
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .child(grid),
            "genres-scroll",
            "genres-scrollbar",
            p,
        ))
}

pub fn genres_page(s: &State, p: &Palette, cx: &Cx<State>) -> El {
    // A per-page search box above the grid, matching the old app's Genres page (and the
    // Albums/Artists grids). `genre_search` is the GRID's own field, SEPARATE from the
    // genre-detail's `genre_detail_search`, so the list query never crosses into a genre's
    // track search; it persists across navigation (restored on return to the list).
    let q = s.genre_search.text.to_lowercase();
    // Read this page's own pane width (first frame has no prior layout → a
    // sensible desktop fallback), same rule the Albums/Artists grids use.
    let pane = cx.layout_size("genres").map_or(820.0, |[w, _]| w);
    // Grouping is MEMOIZED and, on a cold first visit, built OFF the UI thread (O(library), like
    // the album/artist groupings); until it lands, paint a skeleton grid so the page appears
    // instantly and fills in a frame or two later (the last browse grid to adopt skeleton-first).
    let Some(grouped) = s.grouped_genres_ready() else {
        return genres_skeleton(s, p, pane);
    };
    // Memoized on the State (see `State::visible_genres`): the search filter runs
    // only when the library or the query changes, not every frame.
    let visible: Rc<[usize]> = s.visible_genres(&q);

    let search = crate::views::library::search_box(
        &s.genre_search,
        "genres-search",
        t!("genres.searchPlaceholder", count => grouped.len()).to_string(),
        p,
        |st: &mut State| &mut st.genre_search,
    );
    let search_bar = crate::views::library::page_search_bar("genres", search, None);

    // Virtualized grid of cover-less tiles (cover_aspect 0.0); only the on-screen
    // window is built. The closure captures the memoized grouping + visible indices.
    let grouped_cards = grouped;
    let count = visible.len();
    let vis_cards = visible;
    let pal = *p;
    let grid = grid::virtual_grid(
        "genres-grid",
        pane,
        count,
        0.0, // no cover, the tile is just a title + count
        GENRE_TILE_H,
        Rc::new(move |_s: &State, pos: usize, card_w: f32| {
            genre_tile(&pal, pos, &grouped_cards[vis_cards[pos]], card_w)
        }),
    );
    col()
        .key("genres")
        .grow(1.0)
        .min_h(0.0)
        // `min_w(0)`: reflow the grid on resize-down instead of overflowing (see `albums_page`).
        .min_w(0.0)
        .child(search_bar)
        .child(crate::views::scrollbar::attach_managed(
            col()
                .key("genres-scroll")
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(24.0)
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .child(grid),
            "genres-scroll",
            "genres-scrollbar",
            p,
        ))
}

/// A genre's detail page: a back link, the shared hero using a muted music-note
/// tile in place of artwork ("GENRE" eyebrow, name, "{n} tracks · {duration}",
/// Play All), then the genre's track list. The genre is `State::open_genre`,
/// re-derived from the current library; if it has vanished we just offer the way
/// back.
pub fn genre_detail(s: &State, p: &Palette, cx: &Cx<State>, scale: f32) -> El {
    let grouped = s.grouped_genres();
    let Some(genre) = s
        .open_genre
        .as_deref()
        .and_then(|name| grouped.iter().find(|g| g.name == name))
    else {
        return col()
            .key("genre-detail")
            .grow(1.0)
            .min_h(0.0)
            .padding(space::PANE);
    };

    // `total_secs` is summed once at group time (memoized by library fingerprint), NOT re-summed
    // per frame over every member track (which also re-hashed the fingerprint via each `s.track`).
    let meta = format!(
        "{} · {}",
        crate::views::library::tracks_label(genre.ids.len()),
        fmt_total_dur(genre.total_secs)
    );

    // A deterministic generated cover seeded from the genre name (the same seed-art the
    // art-less album / artist covers use), replacing the old muted music-note tile. A
    // genre is a computed grouping, so its art is always derived, never user-settable
    // (hence no artwork target below).
    let seed = generated_cover::artist_seed(&genre.name).unwrap_or(0);
    let hero = detail_hero(
        s,
        p,
        scale,
        "genre",
        HeroArt::Generated { seed },
        t!("genre.eyebrow").to_uppercase(),
        localize_genre(&genre.name), // hero title localized; the seed above stays canonical
        genre.remote_source.clone(),
        None,
        None, // subtitle_artist: the genre hero has no subtitle
        meta,
        Some(&icons::CLOCK),
        detail_actions("genre-play-all", genre.ids.clone(), p),
        None, // genres have no editable artwork (derived cover)
        detail_is_mobile(cx, "genre-detail"),
    );

    let q = s.genre_detail_search.text.to_lowercase();
    // This genre's `(library indices, ids)`, filtered by `q` and ordered by the shared
    // Tracks sort, MEMOIZED by (library fingerprint, genre, query, loudness sort) so a
    // big genre ("Rock" can be most of the library) is not re-filtered and re-collected
    // every frame (see `State::visible_genre_tracks`); the virtual rows below index these
    // directly.
    let (idxs, ids) = s.visible_genre_tracks(&genre.name, &genre.ids, &q);
    // Full Tracks-table parity: the SAME shared row as the Library page (cover thumbnail,
    // running position, artist + album columns), column-gated by the detail pane's width.
    let width = detail_row_width(cx, "genre-detail");
    let spec = TrackRow {
        show_cover: true,
        number: TrackNumber::RowIndex,
        show_artist: true,
        show_album: true,
        width,
        album_hidden: None,
    };
    let search = crate::views::library::search_box(
        &s.genre_detail_search,
        "genre-search",
        t!("genre.searchPlaceholder").to_string(),
        p,
        |st: &mut State| &mut st.genre_detail_search,
    );
    // The search sits in the shared top bar beside the Sort toggle, exactly as the Tracks
    // page does, reusing the same `loudness_sort` state + pills so sorting is one control.
    let search_bar = row()
        .key("genre-search-bar")
        .center_y()
        .gap(space::SM)
        .child(search.grow(1.0).max_w(crate::views::library::SEARCH_MAX_W))
        .child(crate::views::library::sort_toggle(s, p));
    // Fixed top: the hero + search + (when open) the sort bar + (when there are rows) the
    // column header. These stay put while the track list scrolls below, which also lets
    // the list be the DIRECT child of its scroll viewport, as `virtual_rows` requires.
    let mut top = col()
        .key("genre-detail-top")
        .padding(space::PANE)
        .child(hero)
        .child(search_bar);
    if s.tracks_sort_open {
        top = top.child(crate::views::library::sort_bar(s, p));
    }
    if !ids.is_empty() {
        top = top.child(track_header_row(p, &spec, s.show_loudness_columns));
    }
    // The scrolled, VIRTUALIZED track list: a huge genre lays out only the on-screen
    // window of rows, not all of them. The row closures capture the memoized library
    // `Rc` + the shown tracks' indices (O(1) lookups) so they clone no track data.
    let body: El = if ids.is_empty() {
        col()
            .key("genre-tracks")
            .px(space::PANE)
            .py(space::SM)
            .child(
                text(t!("genre.noMatches").to_string())
                    .font(type_::ITEM)
                    .color(p.text_secondary),
            )
    } else {
        let lib = s.library_arc();
        let pal = *p;
        let count = idxs.len();
        let (key_lib, key_idxs) = (lib.clone(), idxs.clone());
        let (build_lib, build_idxs, build_ids) = (lib, idxs, ids);
        col()
            .key("genre-tracks")
            .role("list")
            .gap(space::XXS)
            .growth(GrowthSpec::default())
            .virtual_rows(
                count,
                DETAIL_ROW_EST_H,
                move |_s: &State, i: usize| {
                    // Key each row by its track id (the shared row's own key), so finders
                    // and tests resolve a genre row the same as a Tracks row.
                    Cow::Owned(format!("track-{}", key_lib[key_idxs[i]].id))
                },
                move |s: &State, i: usize| {
                    let t = &build_lib[build_idxs[i]];
                    track_row(
                        s,
                        &pal,
                        t,
                        &build_ids,
                        i,
                        &spec,
                        scale,
                        &format!("track-{}", t.id),
                    )
                },
            )
            // Keys change only when the visible genre tracks do: (library fingerprint,
            // genre, query, loudness sort), `visible_genre_tracks`' own cache key. The
            // loudness sort is in it because it re-orders the rows (so the i-th key maps
            // to a different track) without necessarily moving the fingerprint. Lets a
            // re-commit skip re-keying every row of a huge genre ("Rock" can be most of
            // the library).
            .virtual_rows_version((
                s.library_fingerprint(),
                genre.name.as_str(),
                q.as_str(),
                s.loudness_sort.map(|k| k as u8),
            ))
    };
    col()
        .key("genre-detail")
        .grow(1.0)
        .min_h(0.0)
        .child(top)
        .child(
            col()
                .key("genre-tracks-scroll")
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .on_scroll_offset(|at| crate::scroll::record("genre-tracks-scroll", at.offset[1]))
                .scroll_edge_fade(24.0)
                .grow(1.0)
                .min_h(0.0)
                .px(space::PANE)
                .child(body)
                // A bottom gutter so the last track clears the window edge instead of sitting
                // flush against it (matches album/artist detail). A fixed sibling, not a
                // virtual row, so it always mounts below the virtualized list; `virtual_rows`
                // explicitly supports sitting among other content in its scroll viewport.
                .child(el().key("genre-tracks-bottom-pad").h(space::XXL)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tv(id: u32, genre: Option<&str>) -> TrackView {
        TrackView {
            id,
            title: Some(format!("T{id}")),
            artist: Some("A".into()),
            album: Some("Alb".into()),
            genre: genre.map(|g| g.into()),
            duration_secs: 1.0,
            remote_source: None,
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some("Alb")),
            ..Default::default()
        }
    }

    #[test]
    fn group_genres_folds_by_genre_in_first_seen_order() {
        let lib = vec![
            tv(1, Some("Rock")),
            tv(2, Some("Jazz")),
            tv(3, Some("Rock")),
            tv(4, None), // no genre → Unknown
        ];
        let genres = group_genres(&lib);
        // First-seen order: Rock, Jazz, Unknown.
        assert_eq!(genres.len(), 3);
        assert_eq!(genres[0].name, "Rock");
        assert_eq!(genres[0].ids, vec![1, 3], "both Rock tracks fold into one");
        assert_eq!(genres[1].name, "Jazz");
        assert_eq!(genres[1].ids, vec![2]);
        // A None/blank genre falls under the shared Unknown bucket.
        assert_eq!(genres[2].ids, vec![4]);
        // Duration is summed once at group time (each `tv` is 1.0s), so the detail header reads it
        // off the struct instead of re-summing + re-hashing the fingerprint per frame.
        assert_eq!(genres[0].total_secs, 2.0, "Rock = two 1.0s tracks");
        assert_eq!(genres[1].total_secs, 1.0);
    }

    /// Multi-genre membership: a track whose `genres` list carries more than one genre
    /// appears under EACH of them (a `Rock; Pop` track is browsable from both Rock and
    /// Pop), while a single-genre track (empty `genres`) still groups by its primary.
    #[test]
    fn a_multi_genre_track_appears_under_each_genre() {
        let mut rock_pop = tv(1, Some("Rock"));
        rock_pop.genres = vec!["Rock".into(), "Pop".into()];
        let lib = vec![tv(0, Some("Jazz")), rock_pop];
        let genres = group_genres(&lib);
        let rock = genres
            .iter()
            .find(|g| g.name == "Rock")
            .expect("a Rock genre");
        let pop = genres
            .iter()
            .find(|g| g.name == "Pop")
            .expect("a Pop genre");
        assert_eq!(rock.ids, vec![1], "the Rock; Pop track is under Rock");
        assert_eq!(pop.ids, vec![1], "and also under Pop");
        assert!(
            genres.iter().any(|g| g.name == "Jazz" && g.ids == vec![0]),
            "a single-genre track is unaffected"
        );
    }

    /// A Fix-Tags genre edit collapses to a single "; "-joined primary with an empty
    /// `genres` list; the fallback must STILL split it so "Rock; Pop" reindexes into a
    /// Rock page AND a Pop page (the genre analogue of the artist split), while a plain
    /// single genre stays one page.
    #[test]
    fn a_split_combined_primary_genre_reindexes_into_a_page_per_genre() {
        // genre = "Rock; Pop", genres list empty (the overlay-edited shape).
        let lib = vec![tv(1, Some("Rock; Pop")), tv(2, Some("Jazz"))];
        let genres = group_genres(&lib);
        let rock = genres.iter().find(|g| g.name == "Rock");
        let pop = genres.iter().find(|g| g.name == "Pop");
        assert_eq!(
            rock.map(|g| g.ids.as_slice()),
            Some([1].as_slice()),
            "the combined primary splits out a Rock page"
        );
        assert_eq!(
            pop.map(|g| g.ids.as_slice()),
            Some([1].as_slice()),
            "and a Pop page"
        );
        assert!(
            genres.iter().all(|g| g.name != "Rock; Pop"),
            "no combined \"Rock; Pop\" bucket survives"
        );
        assert!(
            genres.iter().any(|g| g.name == "Jazz" && g.ids == vec![2]),
            "a plain single genre is untouched"
        );
    }

    /// A `genres` list that repeats a genre attributes the track to it once.
    #[test]
    fn a_repeated_genre_in_one_track_counts_once() {
        let mut t = tv(1, Some("Rock"));
        t.genres = vec!["Rock".into(), "Rock".into()];
        let genres = group_genres(&[t]);
        let rock = genres
            .iter()
            .find(|g| g.name == "Rock")
            .expect("a Rock genre");
        assert_eq!(rock.ids, vec![1], "one id, not two");
    }

    #[test]
    fn genre_slug_builds_stable_keys() {
        assert_eq!(genre_slug("Hip-Hop"), "hip_hop");
        assert_eq!(genre_slug("R&B"), "r_b");
        assert_eq!(genre_slug("Drum & Bass"), "drum_bass");
        assert_eq!(genre_slug("Unknown Genre"), "unknown_genre");
        assert_eq!(genre_slug("Soundtrack"), "soundtrack");
    }

    #[test]
    fn localize_genre_uses_the_ui_locale() {
        let _locale = crate::config::use_test_locale("ja");
        assert_eq!(localize_genre("Soundtrack"), "サウンドトラック");
        assert_eq!(localize_genre("Rock"), "ロック");
        // An uncurated genre falls back to the canonical English name.
        assert_eq!(localize_genre("Vaporwave"), "Vaporwave");
    }

    #[test]
    fn localize_genre_falls_back_to_english() {
        let _locale = crate::config::use_test_locale("en");
        assert_eq!(localize_genre("Soundtrack"), "Soundtrack");
        assert_eq!(localize_genre("Jazz"), "Jazz");
        assert_eq!(localize_genre("Vaporwave"), "Vaporwave");
    }

    /// A genre's `remote_source` is the unanimous host across every one of its
    /// tracks; a mix of remote and local has no consensus and must show no
    /// badge.
    #[test]
    fn group_genres_resolves_remote_source_consensus() {
        let mut remote1 = tv(1, Some("Rock"));
        remote1.remote_source = Some("h".to_string());
        let mut remote2 = tv(2, Some("Rock"));
        remote2.remote_source = Some("h".to_string());
        let all_remote = group_genres(&[remote1, remote2]);
        assert_eq!(
            all_remote[0].remote_source,
            Some("h".to_string()),
            "every track shares the same host"
        );

        let mut remote = tv(3, Some("Jazz"));
        remote.remote_source = Some("h".to_string());
        let local = tv(4, Some("Jazz"));
        let mixed = group_genres(&[remote, local]);
        assert_eq!(
            mixed[0].remote_source, None,
            "a local track in the mix breaks consensus"
        );

        let all_local = group_genres(&[tv(5, Some("Jazz")), tv(6, Some("Jazz"))]);
        assert_eq!(all_local[0].remote_source, None, "all local -> no badge");
    }

    /// The Genres list renders as a card-tile grid (the original's look), not a
    /// plain text list: each genre is a focusable, labelled `genre-tile-*`
    /// element showing its name and "{n} tracks" count. The a11y sweep
    /// (`all_actionable_controls_are_labelled`) depends on every tile carrying
    /// a role + label, so this guards that directly too.
    #[test]
    fn genres_page_renders_a_card_tile_grid() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            genres_page(s, &p, cx)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![
            tv(1, Some("Rock")),
            tv(2, Some("Rock")),
            tv(3, Some("Jazz")),
        ];
        s.route = crate::Route::Genres;

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);

        let tiles: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("genre-tile-"))
            })
            .collect();
        // Two genres → two tiles, each focusable with a button role and an
        // accessible name (its genre name), exactly what the a11y sweep checks.
        let rock = tiles
            .iter()
            .find(|e| e.label.as_deref() == Some("Rock"))
            .expect("a focusable, labelled Rock tile renders");
        assert!(rock.focusable, "the tile is keyboard-focusable");
        assert_eq!(rock.role, "button", "the tile carries an interactive role");
        assert!(
            tiles.iter().any(|e| e.label.as_deref() == Some("Jazz")),
            "a Jazz tile renders too"
        );

        // The name (bold title) and the "{n} tracks" count both render as text.
        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(texts.iter().any(|t| t == "Rock"), "the genre name renders");
        assert!(
            texts.iter().any(|t| t == "2 tracks"),
            "Rock's track count renders, got: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "1 track"),
            "Jazz's track count renders too (singular), got: {texts:?}"
        );
    }

    /// Skeleton-first for the Genres grid (F-P1), the last browse grid to adopt it: with the
    /// off-thread grouping WIRED, the cold first frame paints placeholder tiles and NO real genre
    /// tiles (the O(library) grouping has not landed); once the warmer settles, the real tiles
    /// appear. Mirrors `albums_shows_a_skeleton_until_the_off_thread_grouping_lands`.
    #[test]
    fn genres_shows_a_skeleton_until_the_off_thread_grouping_lands() {
        use rune::{Env, Runtime, Tx};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            genres_page(s, &p, cx)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![tv(1, Some("Rock")), tv(2, Some("Jazz"))];
        s.route = crate::Route::Genres;
        s.warmer.wire(); // the grouping now builds off the UI thread -> skeleton first
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);
        let skeletons = |rt: &Runtime<State>| {
            rt.elements()
                .iter()
                .filter(|e| e.key.as_deref() == Some("genre-skeleton-tile"))
                .count()
        };
        let real = |rt: &Runtime<State>| {
            rt.elements()
                .iter()
                .filter(|e| {
                    e.key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("genre-tile-"))
                })
                .count()
        };
        assert!(
            skeletons(&rt) > 0,
            "the cold first frame paints skeleton tiles"
        );
        assert_eq!(
            real(&rt),
            0,
            "no real genre tiles appear before the grouping lands"
        );
        // Settle the warmer (the grouping lands + is pumped) + one frame.
        rt.update(|s: &mut State, _tx: &mut Tx| s.settle_warm());
        rt.frame(1.0);
        assert!(
            real(&rt) > 0,
            "the real genre tiles appear after the grouping lands"
        );
        assert_eq!(
            skeletons(&rt),
            0,
            "the skeleton tiles are gone once the real grid paints"
        );
    }

    /// The Genres list search filters the tiles by name (empty query = all),
    /// matching the old app's Genres page and the Albums/Artists grids.
    #[test]
    fn genres_search_narrows_the_tiles() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            genres_page(s, &p, cx)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![
            tv(1, Some("Rock")),
            tv(2, Some("Jazz")),
            tv(3, Some("Electronic")),
        ];
        s.route = crate::Route::Genres;
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);
        assert!(
            rt.find("genres-search").is_some(),
            "the search box renders above the grid"
        );

        // Skip `exiting` tiles: a filtered-out tile plays a removal animation and
        // lingers in `elements()` with its stale label until it settles.
        let tile_labels = |rt: &Runtime<State>| -> Vec<String> {
            rt.elements()
                .into_iter()
                .filter(|e| !e.exiting)
                .filter(|e| {
                    e.key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("genre-tile-"))
                })
                .filter_map(|e| e.label)
                .collect()
        };
        assert_eq!(tile_labels(&rt).len(), 3, "all genres show with no query");

        rt.update(|st: &mut State, _tx: &mut rune::Tx| {
            st.genre_search = rune::TextEdit::new("jazz");
        });
        rt.frame(0.0);
        let labels = tile_labels(&rt);
        assert!(
            labels.contains(&"Jazz".to_string()),
            "the matching genre stays, got: {labels:?}"
        );
        assert!(
            !labels.contains(&"Rock".to_string()) && !labels.contains(&"Electronic".to_string()),
            "non-matching genres are filtered out, got: {labels:?}"
        );
    }

    /// REGRESSION: the Genres LIST search and the genre-DETAIL track search are SEPARATE
    /// fields, so a query typed on the list ("indie") never crosses into a genre's track
    /// search when you open it, and one genre's track filter never carries to the next.
    /// The list (grid) search stays sticky across navigation (the "restore on return"
    /// contract); only the per-genre detail search resets. Mirrors the user-reported bug:
    /// search "indie" on Genres, open a genre, the track search still said "indie".
    #[test]
    fn the_list_search_never_crosses_into_a_genre_detail_search() {
        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![tv(1, Some("Rock")), tv(2, Some("Jazz"))];
        s.route = crate::Route::Genres;

        // Type a query into the GENRES LIST (grid) search, then open a genre's detail the
        // way clicking a tile does.
        s.genre_search = rune::TextEdit::new("indie");
        crate::navigate_to(
            &mut s,
            crate::Route::Genre,
            None,
            None,
            Some("Rock".to_string()),
            None,
        );
        assert_eq!(
            s.genre_detail_search.text, "",
            "the genre-detail track search must not inherit the genres-list query"
        );
        assert_eq!(
            s.genre_search.text, "indie",
            "the genres grid search persists (sticky) so returning to the list restores it"
        );

        // A track search WITHIN one genre must not carry to the next genre opened.
        s.genre_detail_search = rune::TextEdit::new("foo");
        crate::navigate_to(
            &mut s,
            crate::Route::Genre,
            None,
            None,
            Some("Jazz".to_string()),
            None,
        );
        assert_eq!(
            s.genre_detail_search.text, "",
            "opening a different genre resets the per-genre track search"
        );

        // Going back also clears the per-genre track search (never a stale filter).
        s.genre_detail_search = rune::TextEdit::new("bar");
        crate::go_back(&mut s);
        assert_eq!(
            s.genre_detail_search.text, "",
            "go_back clears the per-genre track search too"
        );
    }

    /// The genre detail's filtered track list is MEMOIZED by (library fingerprint,
    /// genre, query): a repeat call at the same query returns the SAME allocation (a
    /// cache hit, so the per-frame filter + collect over a big genre does not rerun),
    /// and a changed query rebuilds and re-filters. Guards the per-frame O(genre)
    /// allocation fix for the detail page.
    #[test]
    fn visible_genre_tracks_is_memoized_per_query() {
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![
            tv(1, Some("Rock")),
            tv(2, Some("Rock")),
            tv(3, Some("Jazz")),
        ];
        let grouped = s.grouped_genres();
        let ids = grouped
            .iter()
            .find(|g| g.name == "Rock")
            .expect("a Rock genre")
            .ids
            .clone();

        // Same (genre, query) twice: the returned id list is the SAME allocation, so
        // the filter + collect ran once, not once per call (per frame).
        let (_i1, a) = s.visible_genre_tracks("Rock", &ids, "");
        let (_i2, b) = s.visible_genre_tracks("Rock", &ids, "");
        assert!(
            Rc::ptr_eq(&a, &b),
            "a repeat call at the same query must be a cache hit, not a rebuild"
        );
        assert_eq!(&*a, &[1, 2], "both Rock tracks show with an empty query");

        // A changed query invalidates the cache and re-filters: "t1" matches only
        // track 1's title ("T1"), not "T2".
        let (_i3, c) = s.visible_genre_tracks("Rock", &ids, "t1");
        assert!(
            !Rc::ptr_eq(&a, &c),
            "a changed query must invalidate the cache"
        );
        assert_eq!(&*c, &[1], "only the track matching the query survives");
    }
}
