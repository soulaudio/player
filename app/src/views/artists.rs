//! Artists grid + an artist's detail page, mirroring Albums (the original's
//! Artists tab). Groups the flat library by artist; each card is a circular
//! avatar with the artist name and a track count, and clicking one opens the
//! artist's detail page (Top Songs + Discography). Reuses `grid::responsive_grid`
//! and the shared `views::track_row` so the two library pages stay consistent.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::rc::Rc;

use rune::{Color, Cursor, Cx, El, PointerPress, ScrollSpec, Tx, col, el, icon, row, text};
use soul_player_host::TrackView;

use crate::State;
use crate::config::ArtistCreditView;
use crate::media::MediaEntity;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::albums::Album;
use crate::views::detail_page::{
    ArtworkTarget, HeroArt, detail_actions, detail_hero, entity_of_album,
};
use crate::views::grid;
use crate::views::icons;
use crate::views::media_card::{CardSpec, media_card};
use crate::views::player::{cover, cover_from_path, group_remote_source};
use crate::views::track_row::{
    TrackNumber, TrackRow, detail_is_mobile, detail_row_width, track_row,
};

/// One grouped artist: display name, a track id to draw a cover from, every
/// track id (in library order) for Play All / the detail list, and whether
/// every one of its tracks streams from the same remote host (`None` for a
/// local or mixed-source artist, see [`group_remote_source`]).
pub(crate) struct Artist {
    pub(crate) name: String,
    cover_id: u32,
    ids: Vec<u32>,
    remote_source: Option<String>,
    /// The number of distinct albums across this artist's tracks, resolved once at
    /// group time. The card used to recompute it with `albums_of_artist`, which
    /// SCANS THE WHOLE LIBRARY per card, O(n) × every visible card every frame.
    album_count: usize,
}

impl Artist {
    /// The member track ids. Exposed so callers outside this module (the Now Playing
    /// "more from artist" grid) can pass them to [`crate::State::artist_discography`].
    pub(crate) fn ids(&self) -> &[u32] {
        &self.ids
    }
}

/// The Roon-style credit CATEGORY of a `soul_audio_catalog::ArtistRole` code: the coarse
/// bucket that drives navigation (which the fine role label, when present, hangs under).
/// MainPerformer = Main (1) / Featured (2); Performer = Performer (3); Composer = Composer
/// (5); Production = Remixer (4) / Producer (6) and anything else.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CreditCategory {
    MainPerformer,
    Performer,
    Composer,
    Production,
}

fn category_of(role: u8) -> CreditCategory {
    match role {
        1 | 2 => CreditCategory::MainPerformer,
        3 => CreditCategory::Performer,
        5 => CreditCategory::Composer,
        _ => CreditCategory::Production, // 4 Remixer, 6 Producer, + any future role
    }
}

/// Whether a credit of `role` is included under the given [`ArtistCreditView`]:
///   - `Main` is handled separately (album-level credits), so it allows every role there.
///   - `Performers` = MainPerformer + Performer (performing credits only).
///   - `AllCredits` = every credited role, including composers and production.
fn view_allows(view: ArtistCreditView, role: u8) -> bool {
    match view {
        ArtistCreditView::Main => true,
        ArtistCreditView::Performers => matches!(
            category_of(role),
            CreditCategory::MainPerformer | CreditCategory::Performer
        ),
        ArtistCreditView::AllCredits => true,
    }
}

/// The grouping key for a credit: its stable entity key (`mbid:`/`name:`/`raw:`) when
/// the index supplied one, else the display name itself (so a name-only library groups
/// exactly as before). Two spellings of one artist that share an entity key fold into
/// one bucket; without a key, only identical names fold.
fn grouping_key(entity_key: &str, name: &str) -> String {
    if entity_key.is_empty() {
        name.to_string()
    } else {
        entity_key.to_string()
    }
}

/// The artists a track is attributed to for grouping, in credit order, as
/// `(grouping key, display name)` pairs de-duplicated BY KEY, per the
/// [`ArtistCreditView`]:
///   - `Main`: the album's product-level (album-artist) credit(s) - the cleanest list.
///   - `Performers`: every performing TRACK credit (Main/Featured/Performer), so
///     `"A feat. B"` lands under both A and B; composer/production are excluded.
///   - `AllCredits`: every credited TRACK artist, including composers and producers.
///
/// An empty multi-credit list falls back to the single `album_artist`/`artist` field
/// (with its primary entity key), then the "Unknown" bucket, so a single-artist,
/// single-credit library is unchanged except that entity keys now merge variants.
fn attribution(t: &TrackView, view: ArtistCreditView) -> Vec<(String, String)> {
    // Main groups by the album-level product credit; the others by track credits.
    let multi = if view == ArtistCreditView::Main {
        &t.album_artists
    } else {
        &t.artists
    };
    let mut out: Vec<(String, String)> = Vec::new();
    for c in multi.iter().filter(|c| view_allows(view, c.role)) {
        let n = c.name.as_ref();
        if n.is_empty() {
            continue;
        }
        let key = grouping_key(&c.entity_key, n);
        if !out.iter().any(|(k, _)| k == &key) {
            out.push((key, n.to_string()));
        }
    }
    if !out.is_empty() {
        return out;
    }
    // Empty / fully-excluded multi-credit list: fall back to the single primary field
    // and its entity key (Main uses the album-artist's key; the others the track's).
    let (single, key) = if view == ArtistCreditView::Main {
        match t.album_artist.as_deref().filter(|a| !a.is_empty()) {
            Some(a) => (Some(a), t.album_artist_entity_key.as_deref().unwrap_or("")),
            None => (
                t.artist.as_deref().filter(|a| !a.is_empty()),
                t.artist_entity_key.as_deref().unwrap_or(""),
            ),
        }
    } else {
        (
            t.artist.as_deref().filter(|a| !a.is_empty()),
            t.artist_entity_key.as_deref().unwrap_or(""),
        )
    };
    match single {
        Some(a) => {
            // A multi-value single field - an overlay override that SPLIT a weirdly
            // combined artist into "A; B", or a raw multi-artist string the scan
            // left un-split - attributes the track to EACH artist, so splitting one
            // combined artist reindexes into a proper page per artist (and removing
            // one drops that page) instead of a single combined "A; B" bucket. The
            // split parts group by name (the override cleared the combined entity
            // key); a plain single artist keeps its stable entity key.
            let parts: Vec<&str> = a
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if parts.len() > 1 {
                let mut out: Vec<(String, String)> = Vec::new();
                for n in parts {
                    let k = grouping_key("", n);
                    if !out.iter().any(|(ok, _)| ok == &k) {
                        out.push((k, n.to_string()));
                    }
                }
                out
            } else {
                vec![(grouping_key(key, a), a.to_string())]
            }
        }
        None => {
            let u = t!("library.unknown").to_string();
            vec![(u.clone(), u)]
        }
    }
}

/// The display names a track is attributed to (grouping keys dropped), for callers
/// that match by name (the Discography/Appears-On split and the collaborator label).
fn attribution_names(t: &TrackView, view: ArtistCreditView) -> Vec<String> {
    attribution(t, view).into_iter().map(|(_, n)| n).collect()
}

/// Group the flat library by artist, preserving first-seen (library) order so the grid
/// follows the baked sort. A track is attributed to every artist that
/// [`attribution_names`] yields for it, so with multi-artist credits one track can
/// belong to several artists (`"A feat. B"` under both A and B); `view` selects which
/// credits attribute (Main album-artists / Performers / All credits). Tracks with no
/// artist fall under "Unknown".
pub(crate) fn group_artists(library: &[TrackView], view: ArtistCreditView) -> Vec<Artist> {
    let mut artists: Vec<Artist> = Vec::new();
    // Keyed by the ENTITY key (falling back to the name), so spelling / cross-script
    // variants of one artist that share an entity key fold into one card. The first
    // spelling seen (in library order) becomes the card's display name.
    let mut index: HashMap<String, usize> = HashMap::new();
    for t in library {
        // `attribution` already de-dupes within a track by key, so each (track, entity)
        // pair pushes the id at most once.
        for (key, name) in attribution(t, view) {
            let i = *index.entry(key).or_insert_with(|| {
                artists.push(Artist {
                    name,
                    cover_id: t.id,
                    ids: Vec::new(),
                    remote_source: None, // resolved below, once every member track is known
                    album_count: 0,      // resolved below from the member tracks' albums
                });
                artists.len() - 1
            });
            artists[i].ids.push(t.id);
        }
    }
    // See `group_albums`' matching second pass: a track id -> remote_source map
    // avoids an O(n²) `library.iter().find` per id.
    let remote_by_id: HashMap<u32, &Option<String>> =
        library.iter().map(|t| (t.id, &t.remote_source)).collect();
    for artist in &mut artists {
        artist.remote_source = group_remote_source(
            artist
                .ids
                .iter()
                .filter_map(|id| remote_by_id.get(id).copied()),
        );
    }
    // Album count = distinct albums by identity, the same grouping as
    // `group_albums`. Same `id -> album` map rationale as the remote pass: avoid
    // an O(n²) find per member id.
    let album_by_id: HashMap<u32, u32> = library.iter().map(|t| (t.id, t.album_key)).collect();
    for artist in &mut artists {
        let mut albums: Vec<u32> = artist
            .ids
            .iter()
            .filter_map(|id| album_by_id.get(id).copied())
            .collect();
        albums.sort_unstable();
        albums.dedup();
        artist.album_count = albums.len();
    }
    artists
}

/// Build an [`Artist`] for `name` straight from the library, matching the name EXACTLY
/// against every attribution field a navigable artist link can render from: the single
/// `artist` / `album_artist` strings and each `artists` / `album_artists` credit name.
///
/// This is the artist-detail page's FALLBACK resolver. Navigation carries a display NAME
/// (`State::open_artist`), but the grid groups by ENTITY KEY under the active credit view and
/// names each group by its FIRST-seen spelling, so a clicked name can match no group: a
/// cross-spelling variant that entity-folded to a different first-seen name, or an
/// album-artist collective (e.g. a soundtrack label whose tracks are credited to individual
/// composers) that forms no card at all under the Performers view. Both previously landed on
/// an empty artist page. Matching the exact clicked string against the raw fields it was
/// rendered from always finds that artist's own tracks.
///
/// Member ids are collected in library (first-seen) order, one per track even when the name
/// matches several of its fields, mirroring [`group_artists`]; `cover_id` / `remote_source` /
/// `album_count` are resolved the same way the grouping resolves them. Returns `None` only
/// when no track credits `name` (an empty or stale target), so the caller keeps the empty
/// state rather than inventing a page.
pub(crate) fn synthesize_artist(library: &[TrackView], name: &str) -> Option<Artist> {
    if name.is_empty() {
        return None;
    }
    let credits =
        |cs: &[soul_player_host::ArtistCredit]| cs.iter().any(|c| c.name.as_ref() == name);
    let credited = |t: &TrackView| {
        t.artist.as_deref() == Some(name)
            || t.album_artist.as_deref() == Some(name)
            || credits(&t.artists)
            || credits(&t.album_artists)
    };
    let mut ids: Vec<u32> = Vec::new();
    let mut cover_id: Option<u32> = None;
    let mut sources: Vec<&Option<String>> = Vec::new();
    let mut albums: Vec<u32> = Vec::new();
    for t in library.iter().filter(|t| credited(t)) {
        cover_id.get_or_insert(t.id);
        ids.push(t.id);
        sources.push(&t.remote_source);
        albums.push(t.album_key);
    }
    // No crediting track: there is nothing to show, so the caller keeps its empty state.
    let cover_id = cover_id?;
    albums.sort_unstable();
    albums.dedup();
    Some(Artist {
        name: name.to_string(),
        cover_id,
        remote_source: group_remote_source(sources),
        album_count: albums.len(),
        ids,
    })
}

/// Narrow `artists` to those whose name contains `query`, a case-insensitive
/// substring match; `query` must already be lowercased (the caller lowercases
/// the search box's text once rather than per-artist). An empty query keeps
/// every artist, same convention as the genre-detail search.
#[cfg(test)]
pub(crate) fn filter_artists(artists: Vec<Artist>, query: &str) -> Vec<Artist> {
    if query.is_empty() {
        return artists;
    }
    artists
        .into_iter()
        .filter(|a| a.name.to_lowercase().contains(query))
        .collect()
}

/// One artist card: a circular avatar with a hover play-overlay, the name, and
/// an "{n} albums · {n} tracks" subtitle (the original's MediaCard). Clicking
/// the body opens the artist's detail page; the overlay plays the artist's
/// tracks.
fn artist_card(s: &State, p: &Palette, slot: usize, a: &Artist, card_w: f32, scale: f32) -> El {
    let name = a.name.clone();
    let album_count = a.album_count;
    // The right-click menu's play context (all of the artist's tracks) + artwork
    // target, cloned so the outer handler stays `Fn`.
    let menu_ids = a.ids.clone();
    let menu_name = a.name.clone();
    media_card(
        s,
        p,
        CardSpec {
            key: format!("artist-{slot}"),
            label: a.name.clone(),
            title: a.name.clone(),
            subtitle: Some(format!(
                "{} · {}",
                crate::views::library::albums_label(album_count),
                crate::views::library::tracks_label(a.ids.len())
            )),
            subtitle_artist: None, // the subtitle is a count, not an artist name
            cover_id: a.cover_id,
            album: None, // an artist avatar is seeded, not a per-album server cover
            cover_override: s.media.custom_path(&MediaEntity::Artist(a.name.clone())),
            circular: true,
            play_ids: a.ids.clone(),
            remote_source: a.remote_source.clone(),
        },
        card_w,
        scale,
        move |st: &mut State| {
            crate::navigate_to(
                st,
                crate::Route::Artist,
                None,
                Some(name.clone()),
                None,
                None,
            );
            st.artist_top_expanded = false;
        },
    )
    // Right-click the card for the artist's actions, in the shared themed menu (not the
    // native OS popup): see `views::track_menu`.
    .on_secondary_press(move |st: &mut State, press: PointerPress, _tx: &mut Tx| {
        crate::views::track_menu::open_track_menu(
            st,
            crate::views::track_menu::TrackMenu {
                anchor: crate::views::track_menu::MenuAnchor::At(press.x, press.y),
                target: crate::views::track_menu::MenuTarget::Artist {
                    ids: menu_ids.clone().into(),
                    name: menu_name.clone(),
                },
            },
        );
    })
}

/// The Artists page: an always-visible search box above a responsive grid of
/// artist cards, scrolled vertically. Mirrors the original Soul Audio Player's
/// per-page search (and the genre-detail page's own search box, which this
/// copies the styling of).
/// An artist card's non-cover height (name + "{n} albums · {n} tracks").
const ARTIST_CAPTION_H: f32 = 48.0;

/// The Artists page's cold-first-visit SKELETON (F-P1): the search bar over a neutral
/// placeholder grid (circular tiles), shown while the artist grouping builds off the UI
/// thread. Mirrors the real page's layout keys so the scroll viewport carries over.
fn artists_skeleton(s: &State, p: &Palette, pane: f32) -> El {
    let search = crate::views::library::search_box(
        &s.artist_search,
        "artists-search",
        t!("artists.searchPlaceholder", count => 0).to_string(),
        p,
        |st: &mut State| &mut st.artist_search,
    );
    let search_bar = crate::views::library::page_search_bar("artists", search, None);
    let grid = grid::skeleton_grid("artists-grid", pane, true, ARTIST_CAPTION_H, p);
    col()
        .key("artists")
        .grow(1.0)
        .min_h(0.0)
        .child(search_bar)
        .child(
            col()
                .key("artists-scroll")
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(24.0)
                .grow(1.0)
                .min_h(0.0)
                .child(grid),
        )
}

pub fn artists_page(s: &State, p: &Palette, cx: &Cx<State>, scale: f32) -> El {
    let q = s.artist_search.text.to_lowercase();
    // Reuse the albums grid's responsive column rule; read this page's own pane
    // width (first frame has no prior layout → a sensible desktop fallback).
    let pane = cx.layout_size("artists").map_or(820.0, |[w, _]| w);
    // Grouping is MEMOIZED and, on a cold first visit, built OFF the UI thread (F-P1):
    // paint a skeleton grid until it lands so the first visit never stalls on the
    // O(library) group. Search then narrows the ready grouping to a list of INDICES.
    let Some(grouped) = s.grouped_artists_ready() else {
        return artists_skeleton(s, p, pane);
    };
    // Memoized on the State (see `State::visible_artists`): the search filter runs
    // only when the library or the query changes, not every frame.
    let visible: Rc<[usize]> = s.visible_artists(&q);

    let search = crate::views::library::search_box(
        &s.artist_search,
        "artists-search",
        t!("artists.searchPlaceholder", count => grouped.len()).to_string(),
        p,
        |st: &mut State| &mut st.artist_search,
    );
    let search_bar = crate::views::library::page_search_bar("artists", search, None);

    // Virtualized grid: only the on-screen window of cards is built (see
    // `grid::virtual_grid`). The closure captures the memoized grouping + visible
    // indices by `Rc`.
    let grouped_cards = grouped;
    let count = visible.len();
    let vis_cards = visible;
    let pal = *p;
    let grid = grid::virtual_grid(
        "artists-grid",
        pane,
        count,
        1.0, // square (circular) avatar
        ARTIST_CAPTION_H,
        Rc::new(move |s: &State, pos: usize, card_w: f32| {
            artist_card(s, &pal, pos, &grouped_cards[vis_cards[pos]], card_w, scale)
        }),
    );
    col()
        .key("artists")
        .grow(1.0)
        .min_h(0.0)
        // `min_w(0)`: track the parent width, not the grid's min-content, so the grid
        // reflows on resize-down instead of overflowing (see `albums_page`). Without it
        // the measured width feeds back on itself and the grid never settles, the live
        // symptom was the Artists grid "constantly moving".
        .min_w(0.0)
        .child(search_bar)
        .child(crate::views::scrollbar::attach_managed(
            // Scroll on the growing wrapper, not the grid, see `albums_page`: a flex-wrap
            // grid that is itself the growing scroll element stretches its wrapped rows
            // down the viewport when they don't fill it. Natural-height grid, growing
            // scroll viewport around it.
            col()
                .key("artists-scroll")
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(24.0)
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .child(grid),
            "artists-scroll",
            "artists-scrollbar",
            p,
        ))
}

/// The artist detail page's cold-first-visit SKELETON (F-P1): a circular hero avatar
/// placeholder + two muted title lines over a few placeholder rows, shown until the artist
/// grouping lands off the UI thread. The circular analogue of `albums::album_detail_skeleton`
/// (reusing the muted fill only, so no new copy). Replaced by the real page the frame the
/// grouping lands.
fn artist_detail_skeleton(p: &Palette) -> El {
    let bar = |w: f32, h: f32| {
        el().key("skeleton-line")
            .h(h)
            .w(w)
            .radius(radius::SM)
            .fill(p.muted)
    };
    let mut rows = col()
        .key("artist-skeleton-rows")
        .gap(space::SM)
        .pt(space::MD);
    for i in 0..5 {
        rows = rows.child(bar(if i % 2 == 0 { 420.0 } else { 360.0 }, 14.0));
    }
    col().key("artist-detail").grow(1.0).min_h(0.0).child(
        col()
            .key("artist-detail-content")
            .padding(space::PANE)
            .child(
                row()
                    .key("artist-skeleton-hero")
                    .gap(space::LG)
                    .child(
                        // Circular, matching the real artist hero avatar: radius::FULL rounds
                        // the 176 px tile to a full circle (a token, per ADR 0009, not a pixel
                        // literal).
                        el().key("artist-skeleton-avatar")
                            .size(176.0, 176.0)
                            .radius(radius::FULL)
                            .fill(p.muted),
                    )
                    .child(
                        col()
                            .key("artist-skeleton-meta")
                            .gap(space::SM)
                            .center_y()
                            .child(bar(260.0, 22.0))
                            .child(bar(180.0, 16.0)),
                    ),
            )
            .child(rows),
    )
}

/// An artist's detail page (the original's ArtistPage): a back link, a circular
/// hero ("ARTIST" eyebrow, name, "{n} albums · {n} tracks", Play All), then Top
/// Songs (first five, expandable) and a Discography grid of the artist's albums.
pub fn artist_detail(s: &State, p: &Palette, cx: &Cx<State>, scale: f32) -> El {
    // The artist grouping builds OFF the UI thread on a cold first visit (F-P1); until it
    // lands, paint a neutral hero skeleton rather than stall on the O(library) group just
    // to locate one artist. Mirrors `album_detail`'s gate (and warms the cache, so the
    // `artist_discography` read below is a cache hit). It is usually already warm (the user
    // arrived from the Artists grid), but reaching an artist via a "Go to artist" link from
    // an album could previously hit a cold grouping and freeze the click.
    let Some(artists) = s.grouped_artists_ready() else {
        return artist_detail_skeleton(p);
    };
    let name = s.open_artist.as_deref().unwrap_or_default();
    // Resolve the clicked artist. The fast path is the grid group whose first-seen display
    // name equals `name` (every card, and most links). When a link carries a name that is
    // NOT a group here - a cross-spelling variant that entity-folded to a different
    // first-seen name, or an album-artist collective that forms no card under the active
    // credit view (e.g. a soundtrack label browsed while grouping by Performers) - fall back
    // to an artist SYNTHESIZED from the library for that exact name, so the click never lands
    // on an empty page (see `synthesize_artist`). `fallback` is bound here so its `Rc`
    // outlives the borrow the match hands back.
    let group = artists.iter().find(|a| a.name == name);
    let fallback = match group {
        Some(_) => None,
        None => s.resolved_artist_fallback(name),
    };
    let Some(artist) = group.or(fallback.as_deref()) else {
        return col()
            .key("artist-detail")
            .grow(1.0)
            .min_h(0.0)
            .padding(space::PANE);
    };

    // The artist's discography (its tracks grouped into albums, chronologically sorted) ALREADY
    // partitioned into own/appears and split into release-type buckets, all MEMOIZED by (library
    // fingerprint, artist, year source) so the grouping AND the classification run once per change
    // rather than every frame (see `State::artist_discography_classified`); the sections below
    // index the cached `Rc` via pointer pushes, allocating no attribution-name vecs per repaint.
    let classified = s.artist_discography_classified(&artist.name, &artist.ids, s.album_year);
    let meta = format!(
        "{} · {}",
        crate::views::library::albums_label(classified.disc.len()),
        crate::views::library::tracks_label(artist.ids.len())
    );
    // A user-uploaded custom avatar (the old app's "Edit Artwork") wins over the
    // cover-track art. Note: `HeroArt::Image` renders a square `radius::MD`
    // tile, so an overridden artist hero is square (not the circular avatar the
    // generated/embedded art uses); the circular grid card still applies the
    // override. An acceptable minor deviation (the custom image is shown as-is).
    let art = match s
        .media
        .custom_path(&MediaEntity::Artist(artist.name.clone()))
    {
        Some(path) => HeroArt::Image {
            path,
            circular: true,
        },
        // The same `ArtistAvatar` request the grid card uses (seeded by the ARTIST name), so an
        // art-less artist shows ONE gradient on both its card and its hero. Previously the hero
        // routed through `cover_request` and fell back to the album-name gradient, differing.
        None => HeroArt::Avatar {
            cover_id: artist.cover_id,
            seed: soul_player_host::media::artist_seed(&artist.name),
        },
    };
    let hero = detail_hero(
        s,
        p,
        scale,
        "artist",
        art,
        t!("artist.eyebrow").to_uppercase(),
        artist.name.clone(),
        artist.remote_source.clone(),
        None,
        None, // subtitle_artist: the artist hero has no subtitle
        meta,
        None, // no clock: artist meta is "albums, tracks", not a duration
        detail_actions("artist-play-all", artist.ids.clone(), p),
        Some(ArtworkTarget::Artist(artist.name.clone())),
        detail_is_mobile(cx, "artist-detail"),
    );

    // Top Songs: the first five (or all, expanded), as album-art track rows.
    let shown = if s.artist_top_expanded {
        artist.ids.len()
    } else {
        artist.ids.len().min(5)
    };
    let mut top = col()
        .key("artist-top-songs")
        .gap(space::SM)
        .pb(space::SECTION)
        .child(
            text(t!("artist.topSongs").to_string())
                .font(type_::HEADING)
                .color(p.fg),
        );
    // One shared play context for every top-song row (built once per frame).
    let top_ids: std::rc::Rc<[u32]> = artist.ids.as_slice().into();
    // The shared track row, configured for an artist: no cover thumbnail (the artist's
    // own avatar is the hero) and no artist column (constant here), but KEEP the album
    // column since the top songs span albums. Numbered by running position.
    let top_spec = TrackRow {
        show_cover: false,
        number: TrackNumber::RowIndex,
        show_artist: false,
        show_album: true,
        width: detail_row_width(cx, "artist-detail"),
        album_hidden: None,
    };
    for (i, &id) in artist.ids.iter().take(shown).enumerate() {
        if let Some(t) = s.track(id) {
            top = top.child(track_row(
                s,
                p,
                t,
                &top_ids,
                i,
                &top_spec,
                scale,
                &format!("track-{}", t.id),
            ));
        }
    }
    if artist.ids.len() > 5 {
        let label = if s.artist_top_expanded {
            t!("artist.showLess")
        } else {
            t!("artist.showMore")
        };
        top = top.child(
            // A plain text link: wrapped in a row so it hugs its text (not the full
            // column width), and no background hover/press fill - the accent colour is
            // the affordance.
            row().child(
                el().key("artist-top-toggle")
                    .role("button")
                    .label(label.to_string())
                    .focusable(true)
                    .py(space::XS)
                    .cursor(Cursor::Pointer)
                    .child(text(label.to_string()).font(type_::ITEM).color(p.accent))
                    .on_press(|st: &mut State| st.artist_top_expanded = !st.artist_top_expanded),
            ),
        );
    }

    // Discography: a grid/list toggle in the header, then either the responsive
    // card grid (default) or a compact row list.
    let pane = cx
        .layout_size("artist-discography")
        .map_or(820.0, |[w, _]| w);
    let card_w = grid::columns(pane, grid::MIN_CARD, space::GUTTER).1;
    let toggle = |key: &str, glyph: &'static rune::Icon, label: String, active: bool| {
        let want_list = key == "disc-toggle-list";
        el().key(key.to_string())
            .role("button")
            .label(label)
            .focusable(true)
            .px(space::SNUG)
            .py(space::XS)
            .radius(radius::SM)
            .cursor(Cursor::Pointer)
            .fill(if active {
                p.fg.alpha(fx::SELECTED)
            } else {
                Color::TRANSPARENT
            })
            .hover(p.fg.alpha(fx::HOVER))
            .child(icon(glyph, 18.0).color(if active { p.fg } else { p.text_secondary }))
            .on_press(move |st: &mut State| st.discography_list = want_list)
    };
    // The own/appears split (computed once in `artist_discography_classified`, read here as
    // indices): albums where this artist is a product-level (album-artist) main stay under
    // Discography; albums where they appear only through track-level credits (features,
    // compilation tracks) move to "Appears On", matching the Spotify/Roon master rule. A collab
    // album (two album-artists) is in both artists' discographies. The partition keeps the
    // chronological order from `discography_of`; the grid/list toggle in the header drives both.
    let own: Vec<&Album> = classified
        .own
        .iter()
        .map(|&i| &classified.disc[i])
        .collect();
    let appears: Vec<&Album> = classified
        .appears
        .iter()
        .map(|&i| &classified.disc[i])
        .collect();
    // A guest-only artist (no own albums) gets an "Appears On" titled section directly,
    // rather than an empty "Discography" header above the appearances.
    let only_appears = own.is_empty() && !appears.is_empty();
    let header = row()
        .key("artist-disc-header")
        .center_y()
        .child(
            text(if only_appears {
                t!("artist.appearsOn").to_string()
            } else {
                t!("artist.discography").to_string()
            })
            .font(type_::HEADING)
            .color(p.fg)
            .grow(1.0),
        )
        .child(toggle(
            "disc-toggle-grid",
            &icons::GRID,
            t!("artist.viewGrid").to_string(),
            !s.discography_list,
        ))
        .child(toggle(
            "disc-toggle-list",
            &icons::LIST,
            t!("artist.viewList").to_string(),
            s.discography_list,
        ));

    let mut disc = col().key("artist-discography").gap(space::SM).child(header);
    if !own.is_empty() {
        // The Discography sub-buckets by release type (Albums / Singles & EPs / Compilations),
        // also classified once and read here as indices, preserving the chronological order within
        // each. Labels show only when more than one bucket is non-empty, so an artist with only
        // albums keeps a clean single list under the Discography header.
        let albums_b: Vec<&Album> = classified
            .own_albums
            .iter()
            .map(|&i| &classified.disc[i])
            .collect();
        let singles_b: Vec<&Album> = classified
            .own_singles
            .iter()
            .map(|&i| &classified.disc[i])
            .collect();
        let comps_b: Vec<&Album> = classified
            .own_comps
            .iter()
            .map(|&i| &classified.disc[i])
            .collect();
        let buckets: [(&str, &str, &[&Album]); 3] = [
            ("artist-disc-albums", "artist.bucketAlbums", &albums_b),
            ("artist-disc-singles", "artist.bucketSinglesEps", &singles_b),
            ("artist-disc-comps", "artist.bucketCompilations", &comps_b),
        ];
        let non_empty = buckets.iter().filter(|(_, _, v)| !v.is_empty()).count();
        let own_artist = Some(artist.name.as_str());
        if non_empty <= 1 {
            disc = disc.child(discography_body(
                s,
                p,
                &own,
                card_w,
                scale,
                "artist-disc",
                own_artist,
            ));
        } else {
            for (key, label, albums) in buckets {
                if albums.is_empty() {
                    continue;
                }
                disc = disc
                    .child(
                        text(t!(label).to_string())
                            .font(type_::ITEM)
                            .color(p.fg)
                            .pt(space::MD),
                    )
                    .child(discography_body(
                        s, p, albums, card_w, scale, key, own_artist,
                    ));
            }
        }
    }
    if !appears.is_empty() {
        // With own albums, Appears On is a second titled section; without them, the
        // header above already reads "Appears On", so skip the duplicate subheader.
        if !only_appears {
            disc = disc.child(
                text(t!("artist.appearsOn").to_string())
                    .font(type_::HEADING)
                    .color(p.fg)
                    .pt(space::SECTION),
            );
        }
        disc = disc.child(discography_body(
            s,
            p,
            &appears,
            card_w,
            scale,
            "artist-appears",
            None,
        ));
    }

    col()
        .key("artist-detail")
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(
            col()
                .key("artist-detail-content")
                .padding(space::PANE)
                .on_scroll_offset(|at| crate::scroll::record("artist-detail-content", at.offset[1]))
                .child(hero)
                .child(top)
                .child(disc)
                // Breathing room below the last section: a scroll viewport's own
                // `.pb()` collapses out of taffy's scrollable size, so a sized child.
                .child(el().key("artist-detail-bottom-pad").h(space::XXL))
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(24.0)
                .grow(1.0)
                .min_h(0.0)
                // `min_w(0)`: the discography grid must reflow on resize-down, not overflow.
                .min_w(0.0),
        )
}

/// Whether `artist_name` is a PRODUCT-level (album-artist) main of `alb`, as opposed to
/// appearing only through track-level credits. Album-artist is album-level (consistent
/// across the album's tracks), so a representative track's album-artist attribution
/// decides it. Drives the Discography (true) vs Appears On (false) split: a collab album
/// with two album-artists is `true` for both (first-class in each discography); a feature
/// or compilation track is `false` for the guest (it lands under Appears On). Uses the
/// grouping's own album-level attribution (`attribution_names(_, ArtistCreditView::Main)`).
pub(crate) fn is_album_artist_of(s: &State, alb: &Album, artist_name: &str) -> bool {
    alb.ids
        .first()
        .and_then(|id| s.track(*id))
        .is_some_and(|t| {
            attribution_names(t, ArtistCreditView::Main)
                .iter()
                .any(|n| n == artist_name)
        })
}

/// The "With {co-artists}" label for a collaboration album on `artist_name`'s page: the
/// album's OTHER album-artists (its product-level mains minus the current artist), joined
/// with ` & `. `None` for a solo album (the current artist is its only album-artist), so
/// only genuine collaborations are annotated and a solo discography stays unlabelled.
fn collab_label(s: &State, alb: &Album, artist_name: &str) -> Option<String> {
    let mains = alb
        .ids
        .first()
        .and_then(|id| s.track(*id))
        .map(|t| attribution_names(t, ArtistCreditView::Main))?;
    let others: Vec<String> = mains.into_iter().filter(|n| n != artist_name).collect();
    if others.is_empty() {
        return None;
    }
    Some(t!("artist.withArtists", names => others.join(" & ")).to_string())
}

/// Which release-type section a Discography album belongs to (Spotify/Roon convention).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DiscBucket {
    /// A full-length release: 7+ tracks or over 30 minutes.
    Albums,
    /// A short release: at most 6 tracks AND at most 30 minutes.
    SinglesEps,
    /// Flagged a compilation (the artist's own compilation / greatest-hits, NOT a
    /// various-artists album they merely appear on - those are in Appears On).
    Compilations,
}

/// The artist discography pre-classified ONCE per `(artists_fingerprint, artist, year-source)`
/// by [`crate::State::artist_discography_classified`], as INDICES into `disc`. The artist
/// detail page otherwise re-ran the O(discography) own/appears partition (each
/// [`is_album_artist_of`] allocating a `Vec<String>` via `attribution_names`) and the
/// own-bucket split ([`album_bucket`]) EVERY frame; this pays that once per library/artist
/// change. A prolific artist / "Various Artists" / classical composer (hundreds of albums)
/// otherwise churned those allocations on every repaint.
pub(crate) struct ClassifiedDiscography {
    /// The discography in chronological order; every index below points into this.
    pub(crate) disc: std::rc::Rc<[Album]>,
    /// Indices of albums where the artist is a product-level (album-artist) main -> Discography.
    pub(crate) own: Vec<usize>,
    /// Indices where the artist appears only through track-level credits -> Appears On.
    pub(crate) appears: Vec<usize>,
    /// `own` split by release type (indices into `disc`), preserving chronological order.
    pub(crate) own_albums: Vec<usize>,
    pub(crate) own_singles: Vec<usize>,
    pub(crate) own_comps: Vec<usize>,
}

/// The release-type rule, pure so it is unit-testable without a `State`: the compilation
/// flag wins; otherwise 7+ tracks or over 30 minutes is a full-length Album, and anything
/// shorter is a Single/EP. ("Previously released" is unknowable from local tags, so the
/// compilation flag is the only compilation signal.)
fn bucket_from(track_count: usize, duration_secs: f64, compilation: bool) -> DiscBucket {
    if compilation {
        DiscBucket::Compilations
    } else if track_count >= 7 || duration_secs > 30.0 * 60.0 {
        DiscBucket::Albums
    } else {
        DiscBucket::SinglesEps
    }
}

/// Classify a Discography album by [`bucket_from`], reading its track count, total
/// duration, and compilation flag from the artist's tracks on it. For a Discography
/// album (the artist IS the album-artist) that set is the whole album save the rare
/// guest-only track, so the threshold reads the release's own length.
pub(crate) fn album_bucket(s: &State, alb: &Album) -> DiscBucket {
    let compilation = alb
        .ids
        .first()
        .and_then(|id| s.track(*id))
        .is_some_and(|t| t.compilation);
    let duration: f64 = alb
        .ids
        .iter()
        .filter_map(|id| s.track(*id))
        .map(|t| t.duration_secs)
        .sum();
    bucket_from(alb.ids.len(), duration, compilation)
}

/// Render a set of `albums` as either the responsive card grid (default) or the compact
/// row list, per `s.discography_list`. `key_prefix` namespaces every child key so the
/// Discography and Appears-On sections never produce a duplicate key (which crashes
/// Rune). Shared by both sections so they stay visually identical.
fn discography_body(
    s: &State,
    p: &Palette,
    albums: &[&Album],
    card_w: f32,
    scale: f32,
    key_prefix: &str,
    // `Some(name)` for a Discography section: a collaboration album is annotated "With
    // {co-artists}". `None` for Appears On, where the artist is not an album-artist so
    // there is no co-billing to show.
    current_artist: Option<&str>,
) -> El {
    if s.discography_list {
        let mut list = col()
            .key(format!("{key_prefix}-list"))
            .role("list")
            .gap(space::XXS);
        for (i, &alb) in albums.iter().enumerate() {
            list = list.child(album_row(
                s,
                p,
                format!("{key_prefix}-row-{i}"),
                alb,
                scale,
                current_artist,
            ));
        }
        list
    } else {
        let mut grid_el = row()
            .key(format!("{key_prefix}-grid"))
            .role("grid")
            .flex_wrap()
            .gaps(space::MD, space::GUTTER);
        for (slot, &alb) in albums.iter().enumerate() {
            let open = alb.open_ref();
            grid_el = grid_el.child(media_card(
                s,
                p,
                CardSpec {
                    key: format!("{key_prefix}-{slot}"),
                    label: alb.name.clone(),
                    title: alb.name.clone(),
                    subtitle: current_artist.and_then(|name| collab_label(s, alb, name)),
                    // The subtitle here is a "With X & Y" collaborator label (multiple
                    // names), not a single leading artist, so it is not linked.
                    subtitle_artist: None,
                    cover_id: alb.cover_id,
                    // A remote album in the discography grid draws the server cover
                    // thumbnail, same as the main album grid.
                    album: alb.album_ref,
                    cover_override: s.media.custom_path(&entity_of_album(&alb.identity)),
                    circular: false,
                    // Skip any tracks hidden from this album when it is played from
                    // the discography grid, consistent with its own detail page.
                    play_ids: s.album_play_ids(alb),
                    remote_source: alb.remote_source.clone(),
                },
                card_w,
                scale,
                move |st: &mut State| {
                    crate::navigate_to(
                        st,
                        crate::Route::Album,
                        Some(open.clone()),
                        None,
                        None,
                        None,
                    );
                },
            ));
        }
        grid_el
    }
}

/// One Discography row (list mode): a small square cover, the album name, and
/// "{n} tracks · {duration}" (plus "· With {co-artists}" for a collaboration album when
/// `current_artist` is set). Opens the album via the back-stack. `key` is passed in (not
/// derived from an index) so the Discography and Appears-On lists never collide.
fn album_row(
    s: &State,
    p: &Palette,
    key: String,
    alb: &Album,
    scale: f32,
    current_artist: Option<&str>,
) -> El {
    let total: f64 = alb
        .ids
        .iter()
        .filter_map(|id| s.track(*id))
        .map(|t| t.duration_secs)
        .sum();
    let mut meta = format!(
        "{} · {}",
        crate::views::library::tracks_label(alb.ids.len()),
        crate::views::albums::fmt_total_dur(total)
    );
    if let Some(label) = current_artist.and_then(|name| collab_label(s, alb, name)) {
        meta = format!("{meta} · {label}");
    }
    let open = alb.open_ref();
    row()
        .key(key)
        .role("button")
        .label(alb.name.clone())
        .focusable(true)
        .w_full()
        .gap(space::MD)
        .center_y()
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .child(match s.media.custom_path(&entity_of_album(&alb.identity)) {
            // A custom cover wins here too, so the discography list thumbnail
            // matches the album's grid card and detail hero.
            Some(path) => cover_from_path(s, &path, 48.0, radius::SM, p, scale),
            None => cover(s, Some(alb.cover_id), 48.0, radius::SM, p, scale),
        })
        .child(
            col()
                .gap(space::XXS)
                .min_w(0.0)
                .grow(1.0)
                .child(
                    text(alb.name.clone())
                        .font(type_::ITEM)
                        .color(p.fg)
                        .truncate(),
                )
                .child(
                    text(meta)
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .truncate(),
                ),
        )
        .on_press(move |st: &mut State| {
            crate::navigate_to(
                st,
                crate::Route::Album,
                Some(open.clone()),
                None,
                None,
                None,
            );
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Tx;
    use soul_player_host::ArtistCredit;

    /// Build a track with an explicit multi-artist credit list (`(name, role)` pairs,
    /// role per `soul_audio_catalog::ArtistRole`): the single `artist` field is seeded
    /// from `primary` as the fallback. Used by the multi-artist grouping tests.
    fn tv_credits(id: u32, primary: &str, credits: &[(&str, u8)]) -> TrackView {
        TrackView {
            artists: credits
                .iter()
                .map(|(n, role)| ArtistCredit {
                    name: (*n).into(),
                    join_phrase: " feat. ".into(),
                    role: *role,
                    entity_key: "".into(),
                })
                .collect(),
            ..tv(id, primary)
        }
    }

    fn tv(id: u32, artist: &str) -> TrackView {
        TrackView {
            id,
            title: Some(format!("T{id}")),
            artist: (!artist.is_empty()).then(|| artist.into()),
            album: Some("Alb".into()),
            genre: Some("Rock".into()),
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

    /// Like `tv`, but on a named album, so an artist can be spread across
    /// several albums for the "{n} albums · {n} tracks" subtitle test.
    fn tv_album(id: u32, artist: &str, album: &str) -> TrackView {
        TrackView {
            id,
            title: Some(format!("T{id}")),
            artist: Some(artist.into()),
            album: Some(album.into()),
            genre: Some("Rock".into()),
            duration_secs: 1.0,
            remote_source: None,
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some(album)),
            ..Default::default()
        }
    }

    /// The artist detail page builds its Discography from the artist's OWN track ids
    /// (`group_artists` collects them in library order), resolved back to tracks and
    /// folded by `discography_of`, O(artist), not the old O(library) name re-scan.
    /// That id path must reproduce EXACTLY the library-wide `albums_of_artist`: the
    /// same albums, chronological order, and per-album track ids, for every artist.
    #[test]
    fn artist_detail_discography_from_ids_matches_name_filter() {
        use crate::views::albums::{albums_of_artist, discography_of};
        let _locale = crate::config::use_test_locale("en");
        let lib = vec![
            tv_album(1, "Bach", "Cello Suites"),
            tv_album(2, "Satie", "Gymnopedies"),
            tv_album(3, "Bach", "Cello Suites"),
            tv_album(4, "Bach", "Goldberg"),
        ];
        let src = crate::config::AlbumYearSource::Original;
        for artist in group_artists(&lib, ArtistCreditView::Performers) {
            let by_name = albums_of_artist(&lib, &artist.name, src);
            let subset: Vec<TrackView> = artist
                .ids
                .iter()
                .filter_map(|id| lib.iter().find(|t| t.id == *id).cloned())
                .collect();
            let by_ids = discography_of(&subset, src);
            assert_eq!(
                by_ids.len(),
                by_name.len(),
                "same album count for {}",
                artist.name
            );
            for (a, b) in by_ids.iter().zip(by_name.iter()) {
                assert_eq!(a.name, b.name, "same album order for {}", artist.name);
                assert_eq!(a.ids, b.ids, "same track ids for album {}", a.name);
            }
        }
    }

    #[test]
    fn group_artists_folds_by_artist_in_first_seen_order() {
        let lib = vec![
            tv(1, "Bach"),
            tv(2, "Satie"),
            tv(3, "Bach"),
            tv(4, ""), // no artist → Unknown
        ];
        let artists = group_artists(&lib, ArtistCreditView::Performers);
        // First-seen order: Bach, Satie, Unknown.
        assert_eq!(artists.len(), 3);
        assert_eq!(artists[0].name, "Bach");
        assert_eq!(artists[0].ids, vec![1, 3], "both Bach tracks fold into one");
        assert_eq!(artists[0].cover_id, 1, "the cover is the first-seen track");
        assert_eq!(artists[1].name, "Satie");
        assert_eq!(artists[1].ids, vec![2]);
        // An empty/absent artist falls under the shared Unknown bucket.
        assert_eq!(artists[2].ids, vec![4]);
    }

    /// In the default (all-credits) grouping, a `"A feat. B"` track - primary A plus a
    /// Featured B credit - appears under BOTH A and B, the core multi-artist behaviour.
    #[test]
    fn a_featured_credit_lands_under_both_artists() {
        // Roles: 1 = Main, 2 = Featured.
        let lib = vec![tv(1, "A"), tv_credits(2, "A", &[("A", 1), ("B", 2)])];
        let artists = group_artists(&lib, ArtistCreditView::Performers);
        let a = artists.iter().find(|x| x.name == "A").expect("artist A");
        let b = artists.iter().find(|x| x.name == "B").expect("artist B");
        assert_eq!(a.ids, vec![1, 2], "A has its own track and the feature");
        assert_eq!(b.ids, vec![2], "B appears only on the feature track");
    }

    /// Splitting a weirdly-combined artist into "A; B" via the Manager (an overlay
    /// override: a single-field multi-value artist with no credit list) reindexes
    /// into a proper page PER artist, not one combined "A; B" page; removing one
    /// back to a single name collapses to one page.
    #[test]
    fn a_split_combined_artist_reindexes_into_a_page_per_artist() {
        let lib = vec![tv(1, "Artist A; Artist B")];
        let artists = group_artists(&lib, ArtistCreditView::Performers);
        assert_eq!(
            artists.len(),
            2,
            "two pages, not one combined: {:?}",
            artists.iter().map(|a| &a.name).collect::<Vec<_>>()
        );
        let a = artists
            .iter()
            .find(|x| x.name == "Artist A")
            .expect("page A");
        let b = artists
            .iter()
            .find(|x| x.name == "Artist B")
            .expect("page B");
        assert_eq!(a.ids, vec![1], "the track appears under Artist A");
        assert_eq!(b.ids, vec![1], "and under Artist B");
        // Remove one (down to a single name): back to one page.
        let one = group_artists(&[tv(1, "Artist A")], ArtistCreditView::Performers);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].name, "Artist A");
    }

    /// With `album_artists_only`, a one-off featured guest never earns a card: a feature
    /// on an album by A is grouped under A (the album-artist) only, not under the guest.
    #[test]
    fn album_artists_only_hides_a_featured_guest() {
        let mut feat = tv_credits(2, "A", &[("A", 1), ("B", 2)]);
        feat.album_artist = Some("A".into());
        let mut solo = tv(1, "A");
        solo.album_artist = Some("A".into());
        let lib = vec![solo, feat];
        // All-credits: B is a browsable artist.
        assert!(
            group_artists(&lib, ArtistCreditView::Performers)
                .iter()
                .any(|x| x.name == "B")
        );
        // Album-artists-only (Main): only A, carrying both tracks.
        let only = group_artists(&lib, ArtistCreditView::Main);
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].name, "A");
        assert_eq!(only[0].ids, vec![1, 2]);
    }

    /// A credit with a non-performing role (Composer = 5) does not create its own artist
    /// card; the track still groups under its performing primary.
    #[test]
    fn a_composer_only_credit_makes_no_card() {
        let lib = vec![tv_credits(1, "A", &[("A", 1), ("C", 5)])];
        let artists = group_artists(&lib, ArtistCreditView::Performers);
        assert_eq!(artists.len(), 1);
        assert_eq!(artists[0].name, "A");
        assert!(
            artists.iter().all(|x| x.name != "C"),
            "composer earns no card"
        );
    }

    /// The 3-way credit view: a Composer credit (role 5) surfaces as a card only in
    /// All-credits; Performers (and Main) exclude it. The headline Roon-style behaviour.
    #[test]
    fn all_credits_surfaces_composers_but_performers_does_not() {
        let lib = vec![tv_credits(1, "A", &[("A", 1), ("C", 5)])]; // A main, C composer
        assert!(
            group_artists(&lib, ArtistCreditView::Performers)
                .iter()
                .all(|x| x.name != "C"),
            "Performers excludes the composer"
        );
        assert!(
            group_artists(&lib, ArtistCreditView::AllCredits)
                .iter()
                .any(|x| x.name == "C"),
            "All credits surfaces the composer as a card"
        );
        assert!(
            group_artists(&lib, ArtistCreditView::Main)
                .iter()
                .all(|x| x.name != "C"),
            "Main (album-artists) excludes the composer too"
        );
    }

    /// A credit list that names the same performer twice attributes the track to that
    /// artist once (no duplicate id).
    #[test]
    fn a_repeated_credit_name_counts_once() {
        let lib = vec![tv_credits(1, "A", &[("A", 1), ("A", 2)])];
        let artists = group_artists(&lib, ArtistCreditView::Performers);
        assert_eq!(artists.len(), 1);
        assert_eq!(artists[0].ids, vec![1], "one id, not two");
    }

    /// The Discography vs Appears-On split keys on ALBUM-artist attribution, not track
    /// credits: on A's album with a feature by B, A is an album-artist (Discography) and
    /// B only features (Appears On). This is exactly `attribution_names(_, Main)`, which
    /// `is_album_artist_of` consults for a representative track of each album.
    #[test]
    fn album_artist_attribution_separates_discography_from_features() {
        let mut feat = tv_credits(1, "A", &[("A", 1), ("B", 2)]);
        feat.album_artist = Some("A".into());
        let album_mains = attribution_names(&feat, ArtistCreditView::Main);
        assert!(album_mains.iter().any(|n| n == "A"), "A is an album-artist");
        assert!(
            !album_mains.iter().any(|n| n == "B"),
            "B only features (a track credit), so it lands under Appears On"
        );
    }

    /// A collaboration album with two album-artists is first-class in BOTH discographies:
    /// album-level attribution names both, so `is_album_artist_of` is true for each.
    #[test]
    fn a_collab_album_is_in_both_discographies() {
        let mut collab = tv(1, "A");
        collab.album_artists = vec![
            ArtistCredit {
                name: "A".into(),
                join_phrase: " & ".into(),
                role: 1,
                entity_key: "".into(),
            },
            ArtistCredit {
                name: "B".into(),
                join_phrase: "".into(),
                role: 1,
                entity_key: "".into(),
            },
        ];
        let mains = attribution_names(&collab, ArtistCreditView::Main);
        assert!(mains.iter().any(|n| n == "A") && mains.iter().any(|n| n == "B"));
    }

    /// The Discography release-type rule: the compilation flag wins; otherwise 7+ tracks
    /// or over 30 minutes is a full-length Album, and anything shorter is a Single/EP.
    #[test]
    fn bucket_rule_classifies_by_length_and_flag() {
        // The compilation flag wins regardless of length.
        assert_eq!(bucket_from(12, 3600.0, true), DiscBucket::Compilations);
        assert_eq!(bucket_from(2, 300.0, true), DiscBucket::Compilations);
        // 7+ tracks is a full-length Album even when the total runtime is short.
        assert_eq!(bucket_from(7, 600.0, false), DiscBucket::Albums);
        // Over 30 minutes is an Album even with few tracks (a long-form piece).
        assert_eq!(bucket_from(1, 31.0 * 60.0, false), DiscBucket::Albums);
        // At most 6 tracks AND at most 30 minutes is a Single/EP (30:00 is the boundary).
        assert_eq!(bucket_from(6, 30.0 * 60.0, false), DiscBucket::SinglesEps);
        assert_eq!(bucket_from(3, 600.0, false), DiscBucket::SinglesEps);
    }

    /// "With {co-artists}" labels a collaboration album by the OTHER album-artists on
    /// the current artist's page; a solo album (only this artist) carries no label.
    #[test]
    fn collab_label_names_the_other_album_artists() {
        let _locale = crate::config::use_test_locale("en");
        let mut collab = tv_album(1, "A", "Joint");
        collab.album_artists = vec![
            ArtistCredit {
                name: "A".into(),
                join_phrase: " & ".into(),
                role: 1,
                entity_key: "".into(),
            },
            ArtistCredit {
                name: "B".into(),
                join_phrase: "".into(),
                role: 1,
                entity_key: "".into(),
            },
        ];
        let solo = tv_album(2, "A", "Solo");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![collab, solo];
        let albums = crate::views::albums::group_albums(&s.library);
        let joint = albums.iter().find(|a| a.name == "Joint").expect("Joint");
        let solo_a = albums.iter().find(|a| a.name == "Solo").expect("Solo");
        assert_eq!(collab_label(&s, joint, "A").as_deref(), Some("With B"));
        assert_eq!(
            collab_label(&s, solo_a, "A"),
            None,
            "a solo album has no label"
        );
    }

    /// An artist's `remote_source` is the unanimous host across every one of
    /// its tracks; a mix of remote and local (or two different hosts) has no
    /// consensus and must show no badge.
    #[test]
    fn group_artists_resolves_remote_source_consensus() {
        let mut remote1 = tv(1, "Bach");
        remote1.remote_source = Some("h".to_string());
        let mut remote2 = tv(2, "Bach");
        remote2.remote_source = Some("h".to_string());
        let all_remote = group_artists(&[remote1, remote2], ArtistCreditView::Performers);
        assert_eq!(
            all_remote[0].remote_source,
            Some("h".to_string()),
            "every track shares the same host"
        );

        let mut remote = tv(3, "Satie");
        remote.remote_source = Some("h".to_string());
        let local = tv(4, "Satie");
        let mixed = group_artists(&[remote, local], ArtistCreditView::Performers);
        assert_eq!(
            mixed[0].remote_source, None,
            "a local track in the mix breaks consensus"
        );

        let all_local = group_artists(
            &[tv(5, "Satie"), tv(6, "Satie")],
            ArtistCreditView::Performers,
        );
        assert_eq!(all_local[0].remote_source, None, "all local -> no badge");
    }

    /// `filter_artists` keeps an artist when the query substring-matches its
    /// name (case-insensitively), and keeps everyone for an empty query.
    #[test]
    fn filter_artists_matches_name_case_insensitively() {
        let lib = [tv(1, "Bach"), tv(2, "Satie"), tv(3, "Beck")];
        let matched = filter_artists(group_artists(&lib, ArtistCreditView::Performers), "ba");
        assert_eq!(
            matched.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            vec!["Bach"],
            "a lowercased substring query keeps only the matching artist"
        );
        let empty_query = filter_artists(group_artists(&lib, ArtistCreditView::Performers), "");
        assert_eq!(empty_query.len(), 3, "an empty query keeps every artist");
        let no_match = filter_artists(group_artists(&lib, ArtistCreditView::Performers), "zzz");
        assert!(no_match.is_empty(), "no match keeps nobody");
    }

    /// End-to-end through the real Artists grid: the search box renders above
    /// the grid, and typing a query that matches only one artist's name
    /// narrows the grid down to it; clearing it shows every artist again.
    #[test]
    fn artists_search_narrows_the_grid() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            artists_page(s, &p, cx, scale)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![tv(1, "Bach"), tv(2, "Satie")];
        s.route = crate::Route::Artists;

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);
        assert!(
            rt.find("artists-search").is_some(),
            "the search box renders above the grid"
        );
        // Match by rendered text, not slot key: a filtered grid re-indexes its
        // remaining cards from 0, so "artist-0" exists regardless of which
        // artist survived, only the text proves it's the right one. Skip
        // `exiting` elements: a removed card plays an exit transition and
        // stays in `elements()` with its stale text until it settles.
        let texts = |rt: &Runtime<State>| -> Vec<String> {
            rt.elements()
                .into_iter()
                .filter(|e| !e.exiting)
                .filter_map(|e| e.text)
                .collect()
        };
        assert!(
            texts(&rt).iter().any(|t| t == "Bach") && texts(&rt).iter().any(|t| t == "Satie"),
            "both artists show with no query"
        );

        rt.update(|st: &mut State, _tx: &mut Tx| st.artist_search = rune::TextEdit::new("bach"));
        rt.frame(0.0);
        assert!(texts(&rt).iter().any(|t| t == "Bach"), "the match stays");
        assert!(
            !texts(&rt).iter().any(|t| t == "Satie"),
            "the non-match is filtered out of the grid"
        );

        rt.update(|st: &mut State, _tx: &mut Tx| st.artist_search = rune::TextEdit::new(""));
        rt.frame(0.0);
        assert!(
            texts(&rt).iter().any(|t| t == "Bach") && texts(&rt).iter().any(|t| t == "Satie"),
            "clearing the query shows every artist again"
        );
    }

    /// The Artists grid is virtualized the same way the Albums grid is (see
    /// `albums::tests::albums_grid_virtualizes_a_huge_library`): a 100k-track library
    /// (~1k artists) mounts only a bounded WINDOW of card rows, not all ~75 rows, so
    /// the page stays smooth at scale.
    #[test]
    fn artists_grid_virtualizes_a_huge_library() {
        use rune::{Env, Runtime};
        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            artists_page(s, &p, cx, cx.env().scale)
        }
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = crate::perf::generators::synth_library(100_000); // ~1042 artists
        s.route = crate::Route::Artists;
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 900.0), env);
        rt.frame(0.0);
        let rows = rt
            .elements()
            .into_iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("artists-grid-row-"))
            })
            .count();
        assert!(
            (1..60).contains(&rows),
            "the artists grid windows its rows at 100k tracks, got {rows}"
        );
    }

    /// REGRESSION (the ~1 GB Artists-page memory hog): an artist grid card must NOT apply a
    /// live per-element `.blur()`. A Gaussian blur composites the card to an offscreen render
    /// target plus a blur-scratch texture; in a virtualized grid that windows 100+ cards and
    /// churns them on scroll and exit transitions, Rune's layer-target pool grows to the peak
    /// concurrent blur count and never shrinks. Measured on the real library: the Artists page
    /// held 1441 MB private / 570 MB GPU-shared with the blur, 372 MB / 109 MB without it. The
    /// avatar's "profile" look comes from the scrim + person-silhouette glyph (and matches the
    /// detail hero, which draws the same avatar unblurred), not a live filter. Guard: no element
    /// the Artists page renders carries a nonzero blur.
    #[test]
    fn artist_grid_cards_do_not_live_blur() {
        use rune::{Env, Runtime};
        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            artists_page(s, &p, cx, cx.env().scale)
        }
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = crate::perf::generators::synth_library(2_400); // ~25 artists: a full grid window
        s.route = crate::Route::Artists;
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 900.0), env);
        rt.frame(0.0);
        let blurred: Vec<String> = rt
            .elements()
            .into_iter()
            .filter(|e| e.blur > 0.0)
            .map(|e| e.key.clone().unwrap_or_else(|| e.path.clone()))
            .collect();
        assert!(
            blurred.is_empty(),
            "an Artists-page element applies a live blur (offscreen render-target leak), \
             bake softness into the texture instead: {blurred:?}"
        );
    }

    /// The old app's artist card subtitle is "{n} albums · {n} tracks", not a
    /// bare track count: an artist spread across two albums shows both counts.
    #[test]
    fn artist_card_subtitle_shows_album_and_track_counts() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            artists_page(s, &p, cx, scale)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        // Bach: 8 tracks across 2 albums. Satie: a lone 1-track, 1-album artist,
        // so the two artists' subtitles can't be confused for one another.
        s.library = vec![
            tv_album(1, "Bach", "Album One"),
            tv_album(2, "Bach", "Album One"),
            tv_album(3, "Bach", "Album One"),
            tv_album(4, "Bach", "Album One"),
            tv_album(5, "Bach", "Album Two"),
            tv_album(6, "Bach", "Album Two"),
            tv_album(7, "Bach", "Album Two"),
            tv_album(8, "Bach", "Album Two"),
            tv_album(9, "Satie", "Solo"),
        ];
        s.route = crate::Route::Artists;

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);
        let texts: Vec<String> = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .filter_map(|e| e.text)
            .collect();
        assert!(
            texts.iter().any(|t| t == "2 albums · 8 tracks"),
            "Bach's card shows both its album and track counts, got: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "1 album · 1 track"),
            "Satie's card shows its own counts too (singular), got: {texts:?}"
        );
    }

    /// A seeded artist avatar overlays a person silhouette, but a user-set custom
    /// cover is a real photo, so the card drops the silhouette + scrim and shows the
    /// image cleanly (the old app treats an uploaded artist image as the avatar).
    #[test]
    fn a_custom_cover_drops_the_artist_silhouette_glyph() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            artists_page(s, &p, cx, cx.env().scale)
        }

        // Locale before config, the order every test takes them in (no deadlock).
        let _locale = crate::config::use_test_locale("en");
        let _cfg = crate::config::use_test_config_dir();
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![tv_album(1, "Bjork", "Debut")];
        s.route = crate::Route::Artists;
        s.media
            .clear_custom(crate::media::MediaEntity::Artist("Bjork".to_string()));

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);
        assert!(
            rt.find("artist-glyph").is_some(),
            "a seeded avatar shows the person silhouette glyph"
        );

        // Upload a custom cover: the silhouette + scrim drop so the photo shows.
        // `s` carries no real scanned library here (`s.library` is set directly, a
        // lightweight synthetic fixture), so `media`'s core `MediaStore` never
        // binds (`rebind_library` needs `host.core_library()`, which stays `None`
        // without a real scan) and `set_custom` has no store to delegate the write
        // to. Write the cover straight into the SAME (test-isolated, since the
        // `store_wrapper` dir fix) custom-art dir `media` itself resolves, under
        // its exact stem, then seed the in-memory presence set the same way a real
        // `reload_custom_presence` scan would.
        let png = write_tiny_png();
        let entity = crate::media::MediaEntity::Artist("Bjork".to_string());
        let stem = crate::media::store_wrapper::custom_stem(&entity);
        let covers_dir = crate::config::soul_player_dir().unwrap().join("covers");
        std::fs::create_dir_all(&covers_dir).unwrap();
        std::fs::copy(&png, covers_dir.join(format!("{stem}.png"))).unwrap();
        rt.update(move |st: &mut State, _tx: &mut rune::Tx| {
            st.media.note_present_for_test(stem);
        });
        rt.frame(0.0);
        assert!(
            rt.find("artist-glyph").is_none(),
            "a custom cover drops the silhouette glyph (the photo is the avatar)"
        );
    }

    /// A small valid PNG on disk, for the custom-cover test above (the covers store
    /// validates the extension + that it is a real file before copying it in).
    fn write_tiny_png() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "soul_glyph_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cover.png");
        image::RgbImage::from_pixel(16, 16, image::Rgb([100, 120, 140]))
            .save(&path)
            .unwrap();
        path
    }

    /// The artist detail's discography is MEMOIZED by (library fingerprint, artist,
    /// album-year source): a repeat call at the same inputs returns the SAME
    /// allocation (a cache hit, so the artist's tracks are not re-cloned and
    /// re-grouped every frame), and a changed year source rebuilds it. Guards the
    /// per-frame clone-and-regroup fix for the artist detail page.
    #[test]
    fn artist_discography_is_memoized() {
        use crate::config::AlbumYearSource;
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![
            tv_album(1, "Bach", "Cello Suites"),
            tv_album(2, "Bach", "Goldberg"),
            tv_album(3, "Satie", "Gymnopedies"),
        ];
        let ids = group_artists(&s.library, ArtistCreditView::Performers)
            .into_iter()
            .find(|a| a.name == "Bach")
            .expect("a Bach artist")
            .ids;

        // Same (artist, source) twice: the SAME allocation, so the clone + regroup
        // ran once, not once per call (per frame).
        let a = s.artist_discography("Bach", &ids, AlbumYearSource::Original);
        let b = s.artist_discography("Bach", &ids, AlbumYearSource::Original);
        assert!(
            Rc::ptr_eq(&a, &b),
            "a repeat call at the same inputs must be a cache hit, not a rebuild"
        );
        assert_eq!(a.len(), 2, "Bach has two albums (Cello Suites, Goldberg)");

        // A changed year source invalidates the cache (it reorders/redates albums).
        let c = s.artist_discography("Bach", &ids, AlbumYearSource::Release);
        assert!(
            !Rc::ptr_eq(&a, &c),
            "a changed year source must invalidate the cache"
        );
    }

    /// The artist-detail own/appears partition + release-type bucket split is CLASSIFIED once per
    /// `(library fingerprint, artist, album-year source)`, not re-run every frame. The page
    /// otherwise re-partitioned the whole discography (each [`is_album_artist_of`] allocating a
    /// name `Vec`) and re-bucketed it on every repaint; this guards that the classification is
    /// memoized (a repeat call is a cache hit, the SAME allocation) and that a changed year source
    /// rebuilds it exactly once more.
    #[test]
    fn artist_discography_classification_is_memoized() {
        use crate::config::AlbumYearSource;
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![
            tv_album(1, "Bach", "Cello Suites"),
            tv_album(2, "Bach", "Goldberg"),
            tv_album(3, "Satie", "Gymnopedies"),
        ];
        let ids = group_artists(&s.library, ArtistCreditView::Performers)
            .into_iter()
            .find(|a| a.name == "Bach")
            .expect("a Bach artist")
            .ids;

        let before = crate::artist_discography_classified_build_count();
        let a = s.artist_discography_classified("Bach", &ids, AlbumYearSource::Original);
        let b = s.artist_discography_classified("Bach", &ids, AlbumYearSource::Original);
        assert!(
            Rc::ptr_eq(&a, &b),
            "a repeat call at the same inputs must be a cache hit, not a re-classification"
        );
        assert_eq!(
            crate::artist_discography_classified_build_count() - before,
            1,
            "the partition + bucket split must be built once, not once per call (per frame)"
        );
        assert_eq!(
            a.own.len(),
            2,
            "Bach is the album-artist of both its albums"
        );
        assert!(
            a.appears.is_empty(),
            "Bach appears on no albums as a mere guest here"
        );

        // A changed year source invalidates the classification (it reorders/redates albums).
        let c = s.artist_discography_classified("Bach", &ids, AlbumYearSource::Release);
        assert!(
            !Rc::ptr_eq(&a, &c),
            "a changed year source must invalidate the classification cache"
        );
        assert_eq!(
            crate::artist_discography_classified_build_count() - before,
            2,
            "a changed input rebuilds exactly once more"
        );
    }

    /// The artist-name index is built ONCE per `artists_fingerprint`, so resolving an artist by
    /// exact name is an O(1) map lookup rather than the O(artists) `.iter().find()` the Now Playing
    /// "More from artist" strip otherwise ran every (animated) frame. Guards the memoized lookup +
    /// its correctness (right index, `None` for an unknown name, rebuild on a library change).
    #[test]
    fn artist_index_by_name_is_memoized() {
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![
            tv_album(1, "Bach", "Cello Suites"),
            tv_album(2, "Satie", "Gymnopedies"),
        ];
        let before = crate::artist_name_index_build_count();
        let artists = s.grouped_artists();
        let bach = s.artist_index_by_name("Bach").expect("Bach is indexed");
        assert_eq!(artists[bach].name, "Bach", "resolves to the right artist");
        // Repeat + a different name: all cache hits, so the map builds ONCE per fingerprint.
        let _ = s.artist_index_by_name("Satie");
        let _ = s.artist_index_by_name("Bach");
        assert!(
            s.artist_index_by_name("Nobody").is_none(),
            "an unknown name resolves to None"
        );
        assert_eq!(
            crate::artist_name_index_build_count() - before,
            1,
            "the name index builds once per fingerprint, not once per lookup (per frame)"
        );
        // A library change moves the fingerprint and rebuilds the index.
        s.library.push(tv_album(3, "Ravel", "Bolero"));
        let _ = s.artist_index_by_name("Ravel");
        assert_eq!(
            crate::artist_name_index_build_count() - before,
            2,
            "a library change rebuilds the index exactly once more"
        );
    }

    /// Skeleton-first with the OFF-THREAD builder wired (F-P1): the cold first frame paints
    /// placeholder tiles and NO real artist cards (the O(library) grouping has not landed);
    /// once the warmer settles, the real cards appear with the real artist count. The Artists
    /// grid's analogue of `albums_shows_a_skeleton_until_the_off_thread_grouping_lands`, so the
    /// Artists cold first visit never blocks its first paint on the grouping either.
    #[test]
    fn artists_shows_a_skeleton_until_the_off_thread_grouping_lands() {
        use rune::{Env, Runtime};
        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            artists_page(s, &p, cx, cx.env().scale)
        }
        // Real artist cards are keyed `artist-{n}`; the silhouette glyph is also keyed
        // `artist-glyph`, so count only the digit-suffixed CARD keys (not `is_some`).
        let real_cards = |rt: &mut Runtime<State>| {
            rt.elements()
                .iter()
                .filter(|e| {
                    e.key
                        .as_deref()
                        .and_then(|k| k.strip_prefix("artist-"))
                        .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
                })
                .count()
        };
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![tv(1, "Bach"), tv(2, "Satie"), tv(3, "Ravel")]; // 3 artists
        s.warmer.wire(); // the grouping now builds off the UI thread -> skeleton first
        s.route = crate::Route::Artists;
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 900.0), env);
        rt.frame(0.0); // cold: grouping not landed -> skeleton tiles, NO real cards
        let skeleton_tiles = rt
            .elements()
            .iter()
            .filter(|e| e.key.as_deref() == Some("skeleton-card"))
            .count();
        assert!(
            skeleton_tiles > 0,
            "the cold first frame paints skeleton tiles, got {skeleton_tiles}"
        );
        assert_eq!(
            real_cards(&mut rt),
            0,
            "no real artist cards appear before the off-thread grouping lands"
        );
        // Settle the warmer (the grouping lands + is pumped into the cache) + one frame.
        rt.update(|s: &mut State, _tx: &mut Tx| s.settle_warm());
        rt.frame(1.0);
        assert_eq!(
            rt.state.grouped_artists().len(),
            3,
            "the grouping resolves to the real 3 artists"
        );
        assert!(
            real_cards(&mut rt) > 0,
            "the real artist cards appear after the grouping lands"
        );
        assert_eq!(
            rt.elements()
                .iter()
                .filter(|e| e.key.as_deref() == Some("skeleton-card"))
                .count(),
            0,
            "the skeleton tiles are gone once the real grid paints"
        );
    }

    /// Skeleton-first for the artist DETAIL page (F-P1): the cold first frame paints the
    /// artist-detail skeleton hero (and NO real content) while the O(library) grouping builds
    /// off the UI thread; once the warmer settles, the real page appears. The artist-detail
    /// analogue of `albums`'s `album_detail_shows_a_page_skeleton_until_the_off_thread_grouping_lands`,
    /// closing the gap where `artist_detail` used to build the grouping SYNCHRONOUSLY (which
    /// froze a "Go to artist" click into a cold grouping on a large library).
    #[test]
    fn artist_detail_shows_a_page_skeleton_until_the_off_thread_grouping_lands() {
        use rune::{Env, Runtime};
        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            artist_detail(s, &p, cx, cx.env().scale)
        }
        let has = |rt: &Runtime<State>, key: &str| {
            rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
        };
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![tv(1, "Bach"), tv(2, "Satie"), tv(3, "Ravel")]; // 3 artists
        s.warmer.wire(); // the grouping now builds off the UI thread -> page skeleton first
        s.open_artist = Some("Bach".into());
        s.route = crate::Route::Artist;
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 900.0), env);
        rt.frame(0.0); // cold: grouping not landed -> the artist-detail skeleton hero
        assert!(
            has(&rt, "artist-skeleton-hero"),
            "the cold first frame paints the artist-detail skeleton hero"
        );
        assert!(
            !has(&rt, "artist-top-songs"),
            "no real artist content before the off-thread grouping lands"
        );
        // Settle the warmer (the grouping lands + is pumped into the cache) + one frame.
        rt.update(|s: &mut State, _tx: &mut Tx| s.settle_warm());
        rt.frame(1.0);
        assert_eq!(
            rt.state.grouped_artists().len(),
            3,
            "the grouping resolves to the real 3 artists"
        );
        assert!(
            has(&rt, "artist-top-songs"),
            "the real artist page appears after the grouping lands"
        );
        assert!(
            !has(&rt, "artist-skeleton-hero"),
            "the skeleton hero is gone once the real page paints"
        );
    }

    /// REGRESSION (empty artist page): an album-artist collective whose tracks are credited
    /// to an individual performer forms NO card under the default Performers grouping, so a
    /// click on its album-artist link (albums grid / album header) sets `open_artist` to a
    /// name that matches no grid group, and `artist_detail` rendered the empty page. The
    /// name resolves straight from the library via the fallback instead.
    #[test]
    fn synthesize_resolves_an_album_artist_with_no_performer_card() {
        let mut t = tv_credits(1, "Composer One", &[("Composer One", 1)]);
        t.album_artist = Some("Collective".into());
        let lib = vec![t];
        // The grid grouping (what `artist_detail` matches names against) carries the
        // performer, never the collective: exactly the miss that produced the empty page.
        assert!(
            group_artists(&lib, ArtistCreditView::Performers)
                .iter()
                .all(|a| a.name != "Collective"),
            "the album-artist collective forms no Performers-view card"
        );
        let a = synthesize_artist(&lib, "Collective").expect("the collective resolves");
        assert_eq!(a.name, "Collective");
        assert_eq!(a.ids, vec![1], "it carries the album's track");
    }

    /// REGRESSION (empty artist page): two spellings that share one ENTITY KEY fold into a
    /// single card named after the FIRST-seen spelling, so a link carrying the OTHER spelling
    /// matched no group name and showed an empty page. The clicked spelling resolves to its
    /// own track from the library.
    #[test]
    fn synthesize_resolves_a_spelling_that_is_not_the_groups_first_seen_name() {
        let credit = |name: &str| ArtistCredit {
            name: name.into(),
            join_phrase: "".into(),
            role: 1,
            entity_key: "name:shared".into(),
        };
        let mut first = tv(1, "Alpha");
        first.artists = vec![credit("Alpha")];
        let mut second = tv(2, "Beta");
        second.artists = vec![credit("Beta")];
        let lib = vec![first, second];
        let groups = group_artists(&lib, ArtistCreditView::Performers);
        assert_eq!(
            groups.len(),
            1,
            "the shared entity key folds both spellings into one card"
        );
        assert_eq!(groups[0].name, "Alpha", "named by the first-seen spelling");
        assert!(
            groups.iter().all(|a| a.name != "Beta"),
            "the other spelling is not a group name, so a name match misses it"
        );
        assert_eq!(
            synthesize_artist(&lib, "Beta")
                .expect("the clicked spelling resolves")
                .ids,
            vec![2],
        );
    }

    /// The fallback resolver matches by EXACT name (the same string the link rendered), one
    /// id per crediting track in library order, and yields `None` for an empty or unknown
    /// name so the caller keeps the empty state rather than inventing a page.
    #[test]
    fn synthesize_matches_exactly_and_is_none_for_an_unknown_name() {
        let lib = vec![tv(1, "Alpha"), tv(2, "Beta"), tv(3, "Alpha")];
        let a = synthesize_artist(&lib, "Alpha").expect("Alpha resolves");
        assert_eq!(a.ids, vec![1, 3], "both Alpha tracks, in library order");
        assert_eq!(a.cover_id, 1, "the cover is the first crediting track");
        assert!(
            synthesize_artist(&lib, "Gamma").is_none(),
            "an unknown name resolves to nothing"
        );
        assert!(
            synthesize_artist(&lib, "").is_none(),
            "an empty name resolves to nothing"
        );
    }

    /// REGRESSION, end to end through the real `artist_detail`: navigating to an album-artist
    /// collective that forms no card under the default Performers grouping must render the
    /// artist's page (hero + Top Songs + Discography), not the empty fallback. Before the
    /// library-synthesis fallback, `open_artist = "Collective"` matched no grid group and the
    /// page returned the bare empty column (no `artist-top-songs`). Mirrors
    /// `artist_detail_shows_a_page_skeleton_until_the_off_thread_grouping_lands`, but with the
    /// warmer UNWIRED so the grouping resolves synchronously on the first frame.
    #[test]
    fn artist_detail_resolves_an_album_artist_with_no_performer_card() {
        use rune::{Env, Runtime};
        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            artist_detail(s, &p, cx, cx.env().scale)
        }
        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        let mut t = tv_credits(1, "Composer One", &[("Composer One", 1)]);
        t.album_artist = Some("Collective".into());
        s.library = vec![t];
        // Precondition: the collective is not a Performers-view card, so the name match misses.
        assert!(
            s.grouped_artists().iter().all(|a| a.name != "Collective"),
            "the album-artist collective forms no Performers-view card"
        );
        s.open_artist = Some("Collective".into());
        s.route = crate::Route::Artist;
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 900.0), env);
        rt.frame(0.0);
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("artist-top-songs")),
            "the artist page resolves from the library and renders content, not the empty page"
        );
    }
}
