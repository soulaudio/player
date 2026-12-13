//! Albums grid + an album's detail page, mirroring the old app's
//! AlbumsPage/MediaCard and AlbumPage. Each card is a square cover + title +
//! an "Artist · year" subtitle (the old app's "artist • year"), the year read
//! from `State.album_year`'s selected date with a fallback to the other one;
//! the hover play button plays/pauses the album, the card body opens its
//! detail page.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::rc::Rc;

use rune::{Cursor, Cx, El, PointerPress, ScrollSpec, Tx, col, el, icon, row, text};
#[cfg(test)]
use soul_player_host::Command;
use soul_player_host::{AlbumUidRef, TrackView};

use crate::State;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::detail_page::{
    ArtworkTarget, HeroArt, detail_actions, detail_hero, entity_of_album,
};
use crate::views::grid;
use crate::views::media_card::{CardSpec, media_card};
use crate::views::player::group_remote_source;
use crate::views::track_row::{
    TrackNumber, TrackRow, detail_is_mobile, detail_row_width, track_header_row, track_row,
};

/// One grouped album (grouped by `TrackView::album_key`, so two same-title
/// albums stay apart and CD1/CD2 of one release join): its identity, display
/// name, its artist (the album artist, falling back to the first track's
/// artist), a track id to draw the cover from, every track id (in `(disc,
/// track)` order) to play on click, the album's
/// original/release dates (packed `(year<<9)|(month<<5)|day`, `0` = unknown;
/// see [`album_year`]), and whether every one of its tracks streams from the
/// same remote host (`None` for a local or mixed-source album, see
/// [`group_remote_source`]).
#[derive(Clone)]
pub(crate) struct Album {
    /// The album's identity (`TrackView::album_key`).
    pub(crate) key: u32,
    /// The album's durable [`AlbumUidRef`] (from its tracks' `album_ref`), stable
    /// across a rescan's id renumbering. Carried into [`crate::AlbumRef::album`] by
    /// [`Album::open_ref`] so an open album page re-resolves by uid first. `None`
    /// on an ephemeral source (`source_uid == 0`) that mints no uids.
    pub(crate) album_ref: Option<AlbumUidRef>,
    /// The album's durable identity, the custom-cover key (see
    /// [`crate::covers::AlbumIdentity`]). `group_albums` sets the title-only
    /// fallback; `State::grouped_albums` stamps the real one (a uid when the
    /// album has an [`album_ref`](Self::album_ref), else a path identity) from the host.
    pub(crate) identity: crate::covers::AlbumIdentity,
    pub(crate) name: String,
    /// The album artist, falling back to the first track's artist.
    pub(crate) artist: String,
    /// The album's disc count (`>= 1`).
    pub(crate) disc_count: u16,
    pub(crate) cover_id: u32,
    pub(crate) ids: Vec<u32>,
    pub(crate) original_date: u32,
    pub(crate) release_date: u32,
    pub(crate) remote_source: Option<String>,
    /// The album's dynamic-range indicator: the mean of its analyzed tracks' DR (the TT /
    /// dr.loudness-war convention), or `None` until at least one member track is analyzed.
    pub(crate) dr: Option<f32>,
    /// The distinct genres across the album's tracks (sorted, deduped). Lets the
    /// Albums page's genre Filters narrow the MEMOIZED grouping instead of
    /// re-grouping a filtered library subset every frame.
    pub(crate) genres: Vec<String>,
}

impl Album {
    /// The navigation reference that opens this album's detail page.
    pub(crate) fn open_ref(&self) -> crate::AlbumRef {
        crate::AlbumRef {
            key: self.key,
            name: self.name.clone(),
            album: self.album_ref,
        }
    }
}

/// The open album's detail page content, derived once per (library, album) by
/// [`crate::State::album_page`]: the album, its disc sections in (disc, track)
/// order, the play list the rows and Play-All share (exactly the rendered rows,
/// so a row's start index can never drift from what it shows), and the total
/// duration of the tracks the library resolves.
pub(crate) struct AlbumPage {
    pub(crate) album: Album,
    pub(crate) discs: Vec<soul_player_host::DiscSection>,
    pub(crate) play_ids: std::rc::Rc<[u32]>,
    /// The ids in `discs` the user has hidden from this album (Spotify's "Hide
    /// this song"): still rendered (greyed, inert), but absent from `play_ids`,
    /// so the album's Play-All / row click / auto-advance skip them. Empty for
    /// an album with nothing hidden (the common case).
    pub(crate) hidden: std::collections::HashSet<u32>,
    pub(crate) total_secs: f64,
}

/// The open album: same key AND title, else (after a rescan re-numbered ids) the
/// first album with that title, else `None`.
pub(crate) fn resolve_album<'a>(albums: &'a [Album], r: &crate::AlbumRef) -> Option<&'a Album> {
    // Prefer the durable album uid: it survives a rescan that renumbered the
    // volatile `key` (and even an album retitle). Fall back to key+title, then the
    // title alone, for a route with no uid (ephemeral source / pre-v9).
    if let Some(aref) = r.album
        && let Some(a) = albums.iter().find(|a| a.album_ref == Some(aref))
    {
        return Some(a);
    }
    albums
        .iter()
        .find(|a| a.key == r.key && a.name == r.name)
        .or_else(|| albums.iter().find(|a| a.name == r.name))
}

/// An album's DR indicator: the mean of its member tracks' DR over those analyzed so far (the
/// TT / dr.loudness-war album-DR convention), or `None` when none are analyzed yet. `drs`
/// yields the DR of each already-analyzed member track.
pub(crate) fn album_dr<I: IntoIterator<Item = f32>>(drs: I) -> Option<f32> {
    let (sum, n) = drs
        .into_iter()
        .fold((0.0f32, 0u32), |(s, n), d| (s + d, n + 1));
    if n == 0 { None } else { Some(sum / n as f32) }
}

/// Group the flat library into albums by identity (`album_key`), preserving
/// first-seen (library) order so the grid follows the baked sort; within an
/// album the ids are in `(disc, track)` order. A track with no album title is
/// named "Unknown".
pub(crate) fn group_albums(library: &[TrackView]) -> Vec<Album> {
    let mut albums: Vec<Album> = Vec::new();
    let mut index: HashMap<u32, usize> = HashMap::new();
    for t in library {
        let i = *index.entry(t.album_key).or_insert_with(|| {
            let name = t
                .album
                .as_deref()
                .map_or_else(|| t!("library.unknown").to_string(), str::to_string);
            let artist = t
                .album_artist
                .as_deref()
                .filter(|a| !a.is_empty())
                .or(t.artist.as_deref())
                .unwrap_or_default()
                .to_string();
            let unlocated =
                soul_player_host::unlocated_album_identity_key(t.album.as_deref().unwrap_or(""));
            albums.push(Album {
                key: t.album_key,
                // Every member of one album shares the same (source_uid, album_uid),
                // so the first track's ref identifies the album durably.
                album_ref: t.album_ref,
                identity: crate::covers::AlbumIdentity::new(unlocated),
                name,
                artist,
                disc_count: t.disc_count.max(1),
                cover_id: t.id,
                ids: Vec::new(),
                original_date: t.original_date,
                release_date: t.release_date,
                remote_source: None, // resolved below, once every member track is known
                dr: None,            // resolved below from the member tracks' loudness
                genres: Vec::new(),  // resolved below from the member tracks' genres
            });
            albums.len() - 1
        });
        albums[i].ids.push(t.id);
    }
    // Within an album, play and list order is (disc, track) whatever the library's
    // sort axis; the grid itself keeps first-seen (baked) album order.
    let view_by_id: HashMap<u32, &TrackView> = library.iter().map(|t| (t.id, t)).collect();
    for album in &mut albums {
        album.ids.sort_by_key(|id| {
            view_by_id.get(id).map_or((u16::MAX, u16::MAX), |t| {
                soul_player_host::disc_track_key(t)
            })
        });
    }
    // A second pass: each album's remote-source consensus needs every one of its
    // member tracks, which aren't all known until the loop above finishes. A
    // `track id -> remote_source` map avoids an O(n²) `library.iter().find` per id.
    let remote_by_id: HashMap<u32, &Option<String>> =
        library.iter().map(|t| (t.id, &t.remote_source)).collect();
    for album in &mut albums {
        album.remote_source = group_remote_source(
            album
                .ids
                .iter()
                .filter_map(|id| remote_by_id.get(id).copied()),
        );
    }
    // Album DR = mean of the member tracks' DR over those analyzed so far. Same `id -> dr`
    // map rationale as the remote-source pass (avoid an O(n²) find per member id).
    let dr_by_id: HashMap<u32, f32> = library
        .iter()
        .filter_map(|t| {
            let d = t.loudness.as_ref()?.dr;
            d.is_finite().then_some((t.id, d))
        })
        .collect();
    for album in &mut albums {
        album.dr = album_dr(album.ids.iter().filter_map(|id| dr_by_id.get(id).copied()));
    }
    // Album genres = the distinct genres over its member tracks. Same `id -> genre`
    // map rationale as the passes above (avoid an O(n²) find per member id).
    let genre_by_id: HashMap<u32, &str> = library
        .iter()
        .filter_map(|t| {
            t.genre
                .as_deref()
                .filter(|g| !g.is_empty())
                .map(|g| (t.id, g))
        })
        .collect();
    for album in &mut albums {
        let mut gs: Vec<String> = album
            .ids
            .iter()
            .filter_map(|id| genre_by_id.get(id).map(|g| g.to_string()))
            .collect();
        gs.sort_unstable();
        gs.dedup();
        album.genres = gs;
    }
    albums
}

/// Test-only: a stable album key derived from an album NAME (FNV-1a; `0` for
/// `None`), so hand-built `TrackView` fixtures that share a title share one album,
/// the grouping those fixtures were written for. Real views carry the catalog's
/// compound album id instead.
#[cfg(test)]
pub(crate) fn test_album_key(album: Option<&str>) -> u32 {
    album.map_or(0, |a| {
        a.bytes().fold(0x811c_9dc5u32, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
        })
    })
}

/// Narrow `albums` to those whose name or artist contains `query`, a
/// case-insensitive substring match; `query` must already be lowercased (the
/// caller lowercases the search box's text once rather than per-album). An
/// empty query keeps every album, same convention as the genre-detail search.
#[cfg(test)]
pub(crate) fn filter_albums(albums: Vec<Album>, query: &str) -> Vec<Album> {
    if query.is_empty() {
        return albums;
    }
    albums
        .into_iter()
        .filter(|a| {
            a.name.to_lowercase().contains(query) || a.artist.to_lowercase().contains(query)
        })
        .collect()
}

/// The album's display year for the chosen source: the selected date, falling
/// back to the other when the selected one is unknown; `None` if both are
/// unknown. Packed `u32` → year via `>> 9`; `0` = unknown.
pub(crate) fn album_year(a: &Album, src: crate::config::AlbumYearSource) -> Option<u16> {
    use crate::config::AlbumYearSource::Original;
    let (first, second) = if src == Original {
        (a.original_date, a.release_date)
    } else {
        (a.release_date, a.original_date)
    };
    let d = if first != 0 { first } else { second };
    (d != 0).then_some((d >> 9) as u16)
}

/// The card/detail subtitle: "Artist · year" when both are known, the artist
/// alone when the year is unknown, the year alone when the artist is empty, or
/// `None` when neither is available (the card renders no second line).
fn album_subtitle(a: &Album, src: crate::config::AlbumYearSource) -> Option<String> {
    match (a.artist.is_empty(), album_year(a, src)) {
        (true, Some(y)) => Some(y.to_string()),
        (true, None) => None,
        (false, Some(y)) => Some(format!("{} · {y}", a.artist)),
        (false, None) => Some(a.artist.clone()),
    }
}

/// Sum of track seconds as a coarse human total, "1 h 23 min" or "45 min"
/// (detail headers show totals, not mm:ss). Rounds to whole minutes. Pure.
pub(crate) fn fmt_total_dur(total_secs: f64) -> String {
    let mins = (total_secs.max(0.0) / 60.0).round() as u64;
    let (h, m) = (mins / 60, mins % 60);
    if h > 0 {
        t!("detail.durationHm", hours => h, mins => m).to_string()
    } else {
        t!("detail.durationM", mins => m).to_string()
    }
}

/// The albums of a single artist by a library-wide name filter: fold the matching
/// tracks by album (first-seen order), then sort via [`discography_of`]. This is the
/// O(library) name-scan the artist page used to run every frame; production now
/// resolves the artist's OWN track ids (`group_artists`) through `discography_of`
/// directly (O(artist)). Kept as the equivalence oracle those tests check against.
#[cfg(test)]
pub(crate) fn albums_of_artist(
    library: &[TrackView],
    artist: &str,
    src: crate::config::AlbumYearSource,
) -> Vec<Album> {
    let subset: Vec<TrackView> = library
        .iter()
        .filter(|t| {
            let a = t
                .artist
                .as_deref()
                .filter(|a| !a.is_empty())
                .map_or_else(|| t!("library.unknown").to_string(), str::to_string);
            a == artist
        })
        .cloned()
        .collect();
    discography_of(&subset, src)
}

/// Fold a set of tracks already filtered to a single artist into that artist's
/// Discography: group by album (first-seen order), then re-sort chronologically by
/// the selected date source (unknown `0` dates last; the sort is stable, so
/// equal/unknown years keep their first-seen order). Shared by [`albums_of_artist`]
/// (library-wide name filter) and the artist detail page, which feeds the artist's
/// own resolved tracks (O(artist), not an O(library) re-scan).
pub(crate) fn discography_of(
    tracks: &[TrackView],
    src: crate::config::AlbumYearSource,
) -> Vec<Album> {
    let mut albums = group_albums(tracks);
    let key = |a: &Album| -> u32 {
        let (first, second) = if src == crate::config::AlbumYearSource::Original {
            (a.original_date, a.release_date)
        } else {
            (a.release_date, a.original_date)
        };
        let d = if first != 0 { first } else { second };
        if d == 0 { u32::MAX } else { d }
    };
    albums.sort_by_key(key);
    albums
}

/// One album card: a square cover with a hover play-overlay, the title, and the
/// artist. Clicking the body opens the album's detail page; the overlay plays.
pub(crate) fn album_card(
    s: &State,
    p: &Palette,
    slot: usize,
    a: &Album,
    card_w: f32,
    scale: f32,
) -> El {
    // The right-click menu's play context + artwork target (cloned so the outer
    // handler stays `Fn`, like the track row's menu above).
    // The album's play context with any tracks hidden from it removed, so playing
    // the album from its card (Play / Shuffle / queue) skips them just as the
    // detail page's Play-All does.
    let menu_ids = s.album_play_ids(a);
    // The album's identity (for Edit artwork; a title-only / unlocated album is shared by
    // every same-title album, so the menu hides the item), artist (for Go to artist), and
    // whether it is remote (hides Open folder).
    let menu_identity = a.identity.clone();
    let menu_artist = (!a.artist.is_empty()).then(|| a.artist.clone());
    let menu_remote = a.remote_source.is_some();
    // What the body click opens: the album's identity, not just its title.
    let open = a.open_ref();
    media_card(
        s,
        p,
        CardSpec {
            key: format!("album-{slot}"),
            label: a.name.clone(),
            title: a.name.clone(),
            subtitle: album_subtitle(a, s.album_year),
            // The subtitle is "Artist · year"; link the leading artist name.
            subtitle_artist: (!a.artist.is_empty()).then(|| a.artist.clone()),
            cover_id: a.cover_id,
            // A remote album draws the server's cover thumbnail (via `MediaKey::AlbumCover`);
            // a local album with no durable ref keeps the `cover_id`-embedded path.
            album: a.album_ref,
            cover_override: s.media.custom_path(&entity_of_album(&a.identity)),
            circular: false,
            play_ids: menu_ids.clone(),
            remote_source: a.remote_source.clone(),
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
    )
    // Right-click the grid card for the old app's album actions (Play the album,
    // Edit Artwork). Mirrors the track row's `on_secondary_press` popup.
    .on_secondary_press(move |st: &mut State, press: PointerPress, _tx: &mut Tx| {
        crate::views::track_menu::open_track_menu(
            st,
            crate::views::track_menu::TrackMenu {
                anchor: crate::views::track_menu::MenuAnchor::At(press.x, press.y),
                target: crate::views::track_menu::MenuTarget::Album {
                    ids: menu_ids.clone().into(),
                    artist: menu_artist.clone(),
                    remote: menu_remote,
                    identity: menu_identity.clone(),
                },
            },
        );
    })
}

/// An album card's non-cover height (two title lines + "Artist · year" subtitle): the
/// `virtual_grid` row stride is a `card_w`-square cover plus this.
const ALBUM_CAPTION_H: f32 = space::SM
    + crate::views::media_card::TITLE_LINES as f32 * type_::CARD_TITLE.line_height
    + space::XXS
    + type_::CARD_SUBTITLE.line_height;

/// The Albums page's cold-first-visit SKELETON (F-P1): the search bar over a neutral
/// placeholder grid, shown while the album grouping builds off the UI thread. Mirrors the
/// real page's structure + layout keys (`albums` / `albums-scroll` / `albums-grid`) so the
/// scroll viewport it establishes carries straight over to the real grid, which replaces
/// it the frame the grouping lands.
fn albums_skeleton(s: &State, p: &Palette, pane: f32) -> El {
    let search = crate::views::library::search_box(
        &s.album_search,
        "albums-search",
        t!("albums.searchPlaceholder", count => 0).to_string(),
        p,
        |st: &mut State| &mut st.album_search,
    );
    let search_bar = crate::views::library::page_search_bar("albums", search, None);
    let grid = grid::skeleton_grid("albums-grid", pane, false, ALBUM_CAPTION_H, p);
    col()
        .key("albums")
        .grow(1.0)
        .min_h(0.0)
        .child(search_bar)
        .child(
            col()
                .key("albums-scroll")
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(24.0)
                .grow(1.0)
                .min_h(0.0)
                .child(grid),
        )
}

/// The Albums page: an always-visible search box above a responsive grid of
/// album cards, scrolled vertically. Mirrors the original Soul Audio Player's
/// per-page search (and the genre-detail page's own search box, which this
/// copies the styling of).
pub fn albums_page(s: &State, p: &Palette, cx: &Cx<State>, scale: f32) -> El {
    let q = s.album_search.text.to_lowercase();
    // Responsive grid (the old app's `grid-cols-2 sm:3 md:4 lg:5 xl:6 2xl:8`). Read
    // the page's laid-out width; the first frame has no prior layout, so fall back
    // to a sensible desktop width.
    let pane = cx.layout_size("albums").map_or(820.0, |[w, _]| w);
    // The grouping is MEMOIZED and, on a cold first visit, built OFF the UI thread (the
    // group + identity stamp is O(library); on the real library it stalls the first
    // paint ~100-500 ms if built synchronously, see F-P1). Until it lands, paint a
    // skeleton grid so the page appears instantly and fills in a frame or two later.
    // Genre Filters + search then narrow the ready grouping to a list of INDICES, never
    // cloning the (up to hundreds of thousands of) albums per frame.
    let Some(grouped) = s.grouped_albums_ready() else {
        return albums_skeleton(s, p, pane);
    };
    // The visible-album filter (genre chips + search) is MEMOIZED on the State by
    // (library fingerprint, query, genre filter): see `State::visible_albums`. It
    // otherwise allocated a lowercased `String` per album every frame over the whole
    // grouping (hundreds of thousands at scale).
    let visible: Rc<[usize]> = s.visible_albums(&q);

    let search = crate::views::library::search_box(
        &s.album_search,
        "albums-search",
        t!("albums.searchPlaceholder", count => grouped.len()).to_string(),
        p,
        |st: &mut State| &mut st.album_search,
    );
    // A Filters button that toggles the genre-chip row (old app's "Filters").
    // Lit while open or while a genre filter is active.
    let filters_lit = s.albums_filters_open || !s.album_genre_filter.is_empty();
    let filters_btn = row()
        .key("albums-filters-toggle")
        .role("button")
        .label(t!("albums.filters").to_string())
        .focusable(true)
        .center_y()
        .gap(space::XS)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if filters_lit {
            p.accent.alpha(0.2)
        } else {
            p.muted
        })
        .hover(p.fg.alpha(fx::HOVER))
        .child(
            icon(&crate::views::icons::FILTER, 14.0).color(if filters_lit {
                p.accent
            } else {
                p.text_secondary
            }),
        )
        .child(
            text(t!("albums.filters").to_string())
                .font(type_::ITEM)
                .color(if filters_lit { p.accent } else { p.fg }),
        )
        .on_press(|st: &mut State| st.albums_filters_open = !st.albums_filters_open);
    let search_bar = crate::views::library::page_search_bar("albums", search, Some(filters_btn));
    // The expandable genre-chip row (one toggle chip per library genre). Built while
    // Filters is open OR still fading out after a toggle-off (reveal progress > 0),
    // so the row stays present to fade rather than vanishing instantly. `open` keeps
    // it fully shown + interactive the instant it opens (the poll animates only the
    // fade-OUT; a poll-less test still sees it at full strength).
    let filters_open = s.albums_filters_open;
    let chips_progress = s.albums_filters_reveal;
    let chips = (filters_open || chips_progress > 0.0).then(|| {
        // Memoized by library fingerprint (see `State::album_genre_set`): scanning
        // the whole library for its genre set ran every frame while the panel was open.
        let genres = s.album_genre_set();
        let mut chip_row = row()
            .key("albums-genre-chips")
            // Fill the pane width so `flex_wrap` has a bound to wrap within; without it
            // the row hugs its content and lays every chip out on ONE line that runs off
            // the window (clipping the rest) instead of wrapping to more rows.
            .w_full()
            .px(space::PANE)
            .pt(space::SM)
            // Space the chips off the grid below, the last (bottom) chip row otherwise
            // butts straight against the first album row.
            .pb(space::MD)
            .gaps(space::SM, space::SM)
            .flex_wrap();
        for (i, g) in genres.iter().enumerate() {
            let selected = s.album_genre_filter.contains(g);
            let g_owned = g.to_string();
            // The chip label is localized to the UI locale; the filter key (`g_owned`,
            // `album_genre_filter`) stays the canonical English genre name.
            let shown = crate::views::genres::localize_genre(g);
            chip_row = chip_row.child(
                row()
                    .key(format!("albums-genre-chip-{i}"))
                    .role("button")
                    .label(shown.clone())
                    .focusable(true)
                    .px(space::MD)
                    .py(space::XS)
                    .radius(radius::LG)
                    .cursor(Cursor::Pointer)
                    .fill(if selected {
                        p.accent.alpha(0.3)
                    } else {
                        p.muted
                    })
                    .hover(p.fg.alpha(fx::HOVER))
                    .child(text(shown).font(type_::ITEM).color(if selected {
                        p.accent
                    } else {
                        p.fg
                    }))
                    .on_press(move |st: &mut State| {
                        if st.album_genre_filter.contains(&g_owned) {
                            st.album_genre_filter.remove(&g_owned);
                        } else {
                            st.album_genre_filter.insert(g_owned.clone());
                        }
                    }),
            );
        }
        chip_row
    });

    // Virtualized grid: chunk the visible albums into rows of cards; only the
    // on-screen window is ever built. The build closure captures the memoized
    // grouping + the visible index list by `Rc`, so it borrows nothing from `s`.
    let grouped_cards = grouped;
    let count = visible.len();
    let vis_cards = visible;
    let pal = *p;
    let grid = grid::virtual_grid(
        "albums-grid",
        pane,
        count,
        1.0, // square cover
        ALBUM_CAPTION_H,
        Rc::new(move |s: &State, pos: usize, card_w: f32| {
            album_card(s, &pal, pos, &grouped_cards[vis_cards[pos]], card_w, scale)
        }),
    );
    // When a filter or search narrows the grid to nothing, show an escape hatch
    // instead of a blank page. This also recovers the stranded case: a genre filter
    // whose genre has since left the library has no chip left to deselect, so the
    // lit Filters button would otherwise be a dead end (empty grid, no way back).
    let filtering = !s.album_genre_filter.is_empty() || !q.is_empty();
    let body: El = if count == 0 && filtering {
        col()
            .key("albums-empty")
            .grow(1.0)
            .min_h(0.0)
            .center()
            .gap(space::MD)
            .child(
                text(t!("genre.noMatches").to_string())
                    .font(type_::BODY)
                    .color(p.text_secondary),
            )
            .child(
                row()
                    .key("albums-clear-filters")
                    .role("button")
                    .label(t!("albums.clearFilters").to_string())
                    .focusable(true)
                    .center_y()
                    .px(space::MD)
                    .py(space::SM)
                    .radius(radius::SM)
                    .cursor(Cursor::Pointer)
                    .fill(p.muted)
                    .hover(p.fg.alpha(fx::HOVER))
                    .press(p.fg.alpha(fx::PRESS))
                    .child(
                        text(t!("albums.clearFilters").to_string())
                            .font(type_::ITEM)
                            .color(p.fg),
                    )
                    .on_press(|st: &mut State| {
                        st.album_genre_filter.clear();
                        st.album_search = rune::TextEdit::new("");
                    }),
            )
    } else {
        grid
    };
    // `min_w(0)`: the page (whose width is read back as the grid's `pane`) must track
    // its parent, not its own grid's min-content, otherwise shrinking the window leaves
    // the grid stuck at the old width, overflowing (and pushing the window controls off).
    let mut page = col()
        .key("albums")
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(search_bar);
    if let Some(chip_row) = chips {
        // Fully shown while open; the shared `reveal` fade+collapse (same as the
        // sidebar) drives only the fade-OUT (open=false, progress 1->0): fade at full
        // height first, then collapse. Measure the row's natural height so the
        // collapse scales it; the first frame (no prior layout) hugs the content.
        let (op, hf) = if filters_open {
            (1.0, 1.0)
        } else {
            (
                crate::views::reveal::opacity(chips_progress),
                crate::views::reveal::height_factor(chips_progress),
            )
        };
        let natural_h = cx
            .layout_size("albums-genre-chips")
            .map(|[_, h]| h)
            .filter(|h| *h > 0.0);
        let mut wrapper = el()
            .key("albums-genre-chips-reveal")
            .w_full()
            .clip_rounded(radius::SM)
            .opacity(op)
            .child(chip_row);
        // While fully OPEN, hug the content so every wrapped chip row shows, a narrow
        // (mobile) window wraps the chips to more rows than a `natural_h` measured at a
        // wider layout would allow, so pinning the height there clips the lower rows.
        // The measured height is only needed to drive the fade-OUT collapse (hf < 1).
        if !filters_open && let Some(h) = natural_h {
            wrapper = wrapper.h(h * hf);
        }
        page = page.child(wrapper);
    }
    page.child(crate::views::scrollbar::attach_managed(
        // Scroll on the growing wrapper, NOT the grid itself. A flex-wrap grid that is
        // the growing scroll element has flexbox stretch its wrapped lines to fill the
        // height, spreading the rows apart whenever the library doesn't fill the window
        // (worse the more you zoom, fewer rows fit). A natural-height grid inside a
        // growing scroll viewport packs rows to the top (extra space falls below the
        // last row) and still scrolls once the content is taller than the viewport.
        col()
            .key("albums-scroll")
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .scroll_edge_fade(24.0)
            .grow(1.0)
            .min_h(0.0)
            .min_w(0.0)
            .child(body),
        "albums-scroll",
        "albums-scrollbar",
        p,
    ))
}

/// A multi-disc album's disc header row: "Disc 2 · Liyue" (subtitle when present)
/// and the disc's total duration, aligned with the track rows' insets.
fn disc_header(d: &soul_player_host::DiscSection, p: &Palette) -> El {
    let title = match &d.subtitle {
        Some(sub) => t!("album.discWithSubtitle", n => d.disc_no, subtitle => sub).to_string(),
        None => t!("album.disc", n => d.disc_no).to_string(),
    };
    row()
        .key(format!("album-disc-{}", d.disc_no))
        .w_full()
        .gap(space::MD)
        .center_y()
        .px(space::MD)
        .py(space::SM)
        .child(
            text(title)
                .key(format!("album-disc-{}-title", d.disc_no))
                .font(type_::TITLE)
                .color(p.fg)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            text(fmt_total_dur(d.duration_secs))
                .key(format!("album-disc-{}-dur", d.disc_no))
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
}

/// An album's detail page (the old app's AlbumPage): a back link, then the shared
/// hero, square cover, "ALBUM" eyebrow, title, artist, "{n} tracks · {duration}"
/// and a Play-All pill, over the album's numbered track list. The album is
/// `State::open_album`, re-derived from the current library; if it has vanished we
/// just offer the way back.
/// The album detail page's cold-first-visit SKELETON (F-P1): a neutral hero (square
/// cover placeholder + two muted title lines) over a few placeholder track rows, shown in
/// the rare case the album grouping is not yet warm when an album opens. Reuses the muted
/// fill only, so no new copy. Replaced by the real page the frame the grouping lands.
fn album_detail_skeleton(p: &Palette) -> El {
    let bar = |w: f32, h: f32| {
        el().key("skeleton-line")
            .h(h)
            .w(w)
            .radius(radius::SM)
            .fill(p.muted)
    };
    let mut rows = col()
        .key("album-skeleton-rows")
        .gap(space::SM)
        .pt(space::MD);
    for i in 0..6 {
        rows = rows.child(bar(if i % 2 == 0 { 420.0 } else { 360.0 }, 14.0));
    }
    col().key("album-detail").grow(1.0).min_h(0.0).child(
        col()
            .key("album-detail-content")
            .padding(space::PANE)
            .child(
                row()
                    .key("album-skeleton-hero")
                    .gap(space::LG)
                    .child(
                        el().key("cover-area")
                            .size(176.0, 176.0)
                            .radius(radius::MD)
                            .fill(p.muted),
                    )
                    .child(
                        col()
                            .key("album-skeleton-meta")
                            .gap(space::SM)
                            .center_y()
                            .child(bar(260.0, 22.0))
                            .child(bar(180.0, 16.0)),
                    ),
            )
            .child(rows),
    )
}

pub fn album_detail(s: &State, p: &Palette, cx: &Cx<State>, scale: f32) -> El {
    let way_back = || {
        col()
            .key("album-detail")
            .grow(1.0)
            .min_h(0.0)
            .padding(space::PANE)
    };
    let Some(r) = s.open_album.as_ref() else {
        return way_back();
    };
    // The album grouping builds OFF the UI thread on a cold first visit (F-P1); until it
    // lands, paint a neutral hero skeleton rather than stall on the O(library) group. It
    // is usually already warm here (the user arrived from a grid / Home that warmed it).
    // The gate also warms the cache, so the `album_page` call below is a cache hit.
    if s.grouped_albums_ready().is_none() {
        return album_detail_skeleton(p);
    }
    // The page content (members, disc sections, play list) is memoized per (library,
    // album) (see `State::album_page`); the grouping it reads is now warm.
    let Some(page) = s.album_page(r) else {
        return way_back();
    };
    let album = &page.album;
    let total = page.total_secs;
    let mut meta = format!(
        "{} · {}",
        crate::views::library::tracks_label(album.ids.len()),
        fmt_total_dur(total)
    );
    // A reissue note, but only when it genuinely supplements the year already
    // shown in the subtitle above, e.g. a 2015 remaster of a 1973 album.
    // Compare YEARS (not full packed dates): mixed-precision tags are common
    // (a MusicBrainz original date with only a year, alongside a locally
    // tagged release date with a full day) and must not trigger a redundant
    // "reissued 1973" next to a subtitle that already reads "1973". The note
    // only fires when the subtitle is currently showing the original year,
    // in Release mode, or when the original is unknown and the subtitle falls
    // back to the release year, the release year is already on screen.
    let orig_year = (album.original_date != 0).then_some((album.original_date >> 9) as u16);
    let rel_year = (album.release_date != 0).then_some((album.release_date >> 9) as u16);
    if let (Some(oy), Some(ry)) = (orig_year, rel_year)
        && oy != ry
        && album_year(album, s.album_year) == Some(oy)
    {
        meta = format!("{meta} · {}", t!("detail.reissued", year => ry));
    }
    // The album's overall dynamic range (mean of its analyzed tracks' DR), once at least
    // one track is analyzed, the same figure the grid card's DR badge carries.
    if let Some(dr) = album.dr {
        meta = format!("{meta} · DR{}", dr.round() as i32);
    }

    // A user-uploaded custom cover (the old app's "Edit Artwork") wins over the
    // cover-track art, the same precedence the album grid card uses.
    let art = match s.media.custom_path(&entity_of_album(&album.identity)) {
        Some(path) => HeroArt::Image {
            path,
            circular: false,
        },
        None => HeroArt::Cover {
            id: album.cover_id,
            circular: false,
        },
    };
    let hero = detail_hero(
        s,
        p,
        scale,
        "album",
        art,
        t!("album.eyebrow").to_uppercase(),
        album.name.clone(),
        album.remote_source.clone(),
        album_subtitle(album, s.album_year),
        (!album.artist.is_empty()).then(|| album.artist.clone()),
        meta,
        Some(&crate::views::icons::CLOCK),
        detail_actions("album-play-all", page.play_ids.to_vec(), p),
        // No editor for a title-only identity (see `AlbumIdentity::is_located`).
        album
            .identity
            .is_located()
            .then(|| ArtworkTarget::Album(album.identity.clone())),
        detail_is_mobile(cx, "album-detail"),
    );

    // The shared track row, configured for an album: a per-disc track NUMBER (not a
    // running index) in the leading cell, and NO cover thumbnail (the album's own art is
    // the hero) nor artist / album columns (both are constant across the album). The
    // `number` is set per row below; the width-gated columns follow the detail pane.
    let width = detail_row_width(cx, "album-detail");
    // `album_hidden` drives the row's "Hide / Show in album" menu item and its
    // greyed, inert styling: `Some(false)` is a normal (hideable) album row,
    // `Some(true)` a hidden one. Always `Some(..)` here (every row belongs to the
    // open album); only non-album surfaces pass `None` (no such item).
    let row_spec = |number: u16, album_hidden: Option<bool>| TrackRow {
        show_cover: false,
        number: TrackNumber::Explicit(number as u32),
        // Show the per-track artist column: surfaces featured guests and per-track
        // credits (and every artist on a Various-Artists compilation), each a link to
        // that artist. A single-artist album just repeats its one artist down the column.
        show_artist: true,
        show_album: false,
        width,
        album_hidden,
    };
    let show_disc_headers = album.disc_count > 1 && page.discs.len() > 1;
    let mut list = col().key("album-tracks").role("list").gap(space::XXS);
    // `i` indexes `play_ids`: it advances only for the rows actually in it, i.e.
    // the non-hidden rows (hidden rows are rendered but excluded from `play_ids`),
    // so a non-hidden row's start index can never drift from what it shows.
    let mut i = 0usize;
    for d in &page.discs {
        if show_disc_headers {
            list = list.child(disc_header(d, p));
        }
        for &(id, number) in &d.rows {
            if let Some(t) = s.track(id) {
                let key = format!("track-{}", t.id);
                if page.hidden.contains(&id) {
                    // A hidden row: greyed and non-playing, with its own single-track
                    // context so its menu's Play acts on just itself, not `play_ids`.
                    let own: std::rc::Rc<[u32]> = std::rc::Rc::from([id]);
                    list = list.child(track_row(
                        s,
                        p,
                        t,
                        &own,
                        0,
                        &row_spec(number, Some(true)),
                        scale,
                        &key,
                    ));
                } else {
                    list = list.child(track_row(
                        s,
                        p,
                        t,
                        &page.play_ids,
                        i,
                        &row_spec(number, Some(false)),
                        scale,
                        &key,
                    ));
                    i += 1;
                }
            }
        }
    }

    col().key("album-detail").grow(1.0).min_h(0.0).child(
        col()
            .key("album-detail-content")
            .padding(space::PANE)
            .on_scroll_offset(|at| crate::scroll::record("album-detail-content", at.offset[1]))
            .child(hero)
            .child(track_header_row(
                p,
                &row_spec(0, None),
                s.show_loudness_columns,
            ))
            .child(list)
            // The album's side-image "Scans" gallery below the tracklist. Its model
            // (`host.album_side_views` + build) is resolved OFF the UI thread (F-P1), so
            // the tracklist paints instantly and the gallery streams in a frame or two
            // later. Rendered only when the album has image scans (`Ready(None)` = none);
            // `Pending` shows nothing until the model lands.
            .child(match s.open_album.as_ref().and_then(|a| a.album) {
                // Keep the grid mounted whether or not the viewer is open, so the album
                // page's content height (and thus its scroll offset) never collapses when
                // the viewer opens and then jumps to the top. The cells self-suppress their
                // GPU image surfaces while the viewer is open (see `scans::cell`), so nothing
                // bleeds through the viewer's dimmed scrim.
                Some(a) => match s.scan_model_ready(&a) {
                    crate::ScanReady::Ready(Some(model)) => {
                        crate::views::scans::section(s, p, scale, &model)
                    }
                    crate::ScanReady::Ready(None) => el().key("scans-none"),
                    // A stride-matched placeholder (section pad + ~one cell row) while the
                    // model builds off-thread, so the tracklist above does not jump when the
                    // gallery streams in on an album's first visit (F5). No fill: reserved
                    // space, not a gray slab below the tracklist.
                    crate::ScanReady::Pending => el()
                        .key("scans-pending")
                        .w_full()
                        .h(space::SECTION + crate::views::scans::CELL),
                },
                None => el().key("scans-none"),
            })
            // Breathing room below the last section (the tracklist when an album has
            // no scans): a scroll viewport's own `.pb()` collapses out of taffy's
            // scrollable size, so a sized spacer child is what actually scrolls in.
            .child(el().key("album-detail-bottom-pad").h(space::XXL))
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .scroll_edge_fade(24.0)
            .grow(1.0)
            .min_h(0.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perf::generators::{atv, synth_library};

    fn ktv(id: u32, album: &str, key: u32, disc: u16, track: u16) -> TrackView {
        TrackView {
            id,
            title: Some(format!("T{id}")),
            artist: Some("Guest".into()),
            album: Some(album.into()),
            album_key: key,
            disc_no: disc,
            track_no: track,
            disc_count: 1,
            duration_secs: 60.0,
            ..Default::default()
        }
    }

    /// Like [`ktv`] but also stamps the track's durable [`AlbumUidRef`], so
    /// `group_albums` can carry it onto the [`Album`].
    fn uktv(id: u32, album: &str, key: u32, aref: AlbumUidRef) -> TrackView {
        TrackView {
            album_ref: Some(aref),
            ..ktv(id, album, key, 1, 1)
        }
    }

    #[test]
    fn same_title_in_two_folders_stays_two_albums() {
        let lib = vec![
            ktv(1, "Greatest Hits", 10, 1, 1),
            ktv(2, "Greatest Hits", 20, 1, 1),
        ];
        let albums = group_albums(&lib);
        assert_eq!(albums.len(), 2, "grouped by identity, not by title");
        assert_eq!((albums[0].key, albums[1].key), (10, 20));
        assert_eq!(albums[0].name, albums[1].name);
    }

    #[test]
    fn cd1_cd2_is_one_album_with_two_discs_in_disc_track_order() {
        // Library order (e.g. Title axis) scrambles the album's tracks.
        let mut lib = vec![
            ktv(3, "Box", 7, 2, 1),
            ktv(2, "Box", 7, 1, 2),
            ktv(1, "Box", 7, 1, 1),
        ];
        for t in &mut lib {
            t.disc_count = 2;
        }
        let albums = group_albums(&lib);
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].disc_count, 2);
        assert_eq!(albums[0].ids, vec![1, 2, 3], "play order is (disc, track)");
    }

    #[test]
    fn card_artist_is_the_album_artist_falling_back_to_the_track_artist() {
        let mut with = ktv(1, "Box", 7, 1, 1);
        with.album_artist = Some("HOYO-MiX".into());
        let without = ktv(2, "Solo", 8, 1, 1);
        let albums = group_albums(&[with, without]);
        assert_eq!(albums[0].artist, "HOYO-MiX");
        assert_eq!(
            albums[1].artist, "Guest",
            "no album artist: the track artist"
        );
    }

    #[test]
    fn resolve_album_prefers_key_and_falls_back_to_title_after_a_rescan() {
        let albums = group_albums(&[ktv(1, "Hits", 10, 1, 1), ktv(2, "Hits", 20, 1, 1)]);
        let r = crate::AlbumRef {
            key: 20,
            name: "Hits".into(),
            album: None,
        };
        assert_eq!(resolve_album(&albums, &r).map(|a| a.key), Some(20));
        // A rescan renumbered the album ids: the title still finds an album.
        let stale = crate::AlbumRef {
            key: 99,
            name: "Hits".into(),
            album: None,
        };
        assert_eq!(resolve_album(&albums, &stale).map(|a| a.key), Some(10));
        let gone = crate::AlbumRef {
            key: 10,
            name: "Nope".into(),
            album: None,
        };
        assert!(resolve_album(&albums, &gone).is_none());
    }

    #[test]
    fn album_ref_resolves_by_uid_after_an_insert() {
        // An album carrying a durable uid. A rescan renumbered its key AND it was
        // retitled, but the uid still finds it (the whole point of carrying it).
        let aref = AlbumUidRef {
            source_uid: 0xdead_beef_0000_0001,
            album_uid: 3,
        };
        let albums = group_albums(&[uktv(1, "Hits", 10, aref)]);
        assert_eq!(
            albums[0].album_ref,
            Some(aref),
            "group_albums carries the uid"
        );
        let by_uid = crate::AlbumRef {
            key: 999,                                 // stale key
            name: "A Totally Different Title".into(), // stale title
            album: Some(aref),
        };
        assert_eq!(
            resolve_album(&albums, &by_uid).map(|a| a.key),
            Some(10),
            "resolves by the durable uid despite a stale key and title"
        );
        // A ref whose uid matches nothing falls through to key/title (here: none).
        let other = crate::AlbumRef {
            key: 999,
            name: "Nope".into(),
            album: Some(AlbumUidRef {
                source_uid: 1,
                album_uid: 1,
            }),
        };
        assert!(resolve_album(&albums, &other).is_none());
    }

    /// Click the element with `key`: find its position, drive a full
    /// move/down/up pointer gesture there, then re-render.
    fn click(rt: &mut rune::Runtime<State>, key: &str) {
        let (x, y) = rt
            .find(key)
            .unwrap_or_else(|| panic!("element {key} not found"));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    }

    /// The Albums page's per-frame filter and genre-chip scan are memoized on the
    /// State: repeated calls at unchanged inputs return the SAME `Rc` (a cache hit,
    /// not a recompute), and a changed input busts the cache.
    #[test]
    fn visible_albums_and_genre_set_are_memoized_across_frames() {
        use std::rc::Rc;

        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        let mut rock = atv(1, "Pavement", "Crooked Rain");
        rock.genre = Some("Rock".into());
        let mut jazz = atv(2, "Can", "Tago Mago");
        jazz.genre = Some("Jazz".into());
        s.library = vec![rock, jazz];

        let v1 = s.visible_albums("");
        let v2 = s.visible_albums("");
        assert!(
            Rc::ptr_eq(&v1, &v2),
            "visible_albums returns the cached Rc at unchanged inputs"
        );
        assert_eq!(v1.len(), 2, "both albums are visible with no filter");

        let g1 = s.album_genre_set();
        let g2 = s.album_genre_set();
        assert!(
            Rc::ptr_eq(&g1, &g2),
            "album_genre_set returns the cached Rc at unchanged library"
        );
        assert_eq!(&*g1, &["Jazz".to_string(), "Rock".to_string()]);

        // A changed query busts the cache and narrows the result.
        let v3 = s.visible_albums("tago");
        assert!(!Rc::ptr_eq(&v1, &v3), "a changed query recomputes");
        assert_eq!(v3.len(), 1, "only the matching album is visible");
    }

    /// The Artists and Genres browse grids' per-frame filters are memoized on the
    /// State the same way (same `Rc::ptr_eq` cache-hit contract).
    #[test]
    fn visible_artists_and_genres_are_memoized_across_frames() {
        use std::rc::Rc;

        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        let mut rock = atv(1, "Pavement", "Crooked Rain");
        rock.genre = Some("Rock".into());
        let mut jazz = atv(2, "Can", "Tago Mago");
        jazz.genre = Some("Jazz".into());
        s.library = vec![rock, jazz];

        let a1 = s.visible_artists("");
        let a2 = s.visible_artists("");
        assert!(
            Rc::ptr_eq(&a1, &a2),
            "visible_artists returns the cached Rc"
        );
        assert_eq!(a1.len(), 2, "both artists are visible with no query");

        let g1 = s.visible_genres("");
        let g2 = s.visible_genres("");
        assert!(Rc::ptr_eq(&g1, &g2), "visible_genres returns the cached Rc");
        assert_eq!(g1.len(), 2, "both genres are visible with no query");

        let a3 = s.visible_artists("can");
        assert!(!Rc::ptr_eq(&a1, &a3), "a changed query recomputes artists");
        assert_eq!(a3.len(), 1, "the query narrows to the matching artist");
    }

    /// Benchmark: how long per-render grouping + filtering takes as the library
    /// scales toward millions. `#[ignore]` so it never runs in the normal suite;
    /// run with `cargo test -p soul-player-rune bench_grouping -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_grouping_at_scale() {
        use std::time::Instant;
        for &n in &[10_000u32, 100_000, 1_000_000] {
            let lib = synth_library(n);
            let t = Instant::now();
            let albums = group_albums(&lib);
            let d_group = t.elapsed();
            let q = "album 5".to_string();
            let t = Instant::now();
            let shown = filter_albums(albums.clone(), &q);
            let d_filter = t.elapsed();
            eprintln!(
                "n={n:>9}  group_albums={d_group:>10.2?} ({} albums)  filter={d_filter:>10.2?} ({} shown)",
                albums.len(),
                shown.len()
            );
        }
    }

    /// The Albums grid is virtualized: a 100k-track library (~8k albums) mounts
    /// only a bounded WINDOW of card rows, not all ~1400 rows, so the page stays
    /// smooth at scale. Also exercises the memoized grouping (one `group_albums`,
    /// not one per frame).
    #[test]
    fn albums_grid_virtualizes_a_huge_library() {
        use rune::{Env, Runtime};
        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            albums_page(s, &p, cx, cx.env().scale)
        }
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = synth_library(100_000);
        s.route = crate::Route::Albums;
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
                    .is_some_and(|k| k.starts_with("albums-grid-row-"))
            })
            .count();
        assert!(
            (1..60).contains(&rows),
            "the grid windows its rows at 100k tracks, got {rows}"
        );
    }

    /// A steady re-render (a playback tick re-running the view with nothing a card depends on
    /// changed) reuses every mounted album card: the shared `media_card`'s `memo` holds, so
    /// the build probe does not advance. Without it, every mounted card rebuilt its artwork +
    /// text + overlay closures on every scroll-remount commit and every frame (the dominant
    /// per-frame cost on a full grid).
    #[test]
    fn a_steady_rerender_rebuilds_no_cards() {
        use rune::{Env, Runtime, Tx};
        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            albums_page(s, &p, cx, cx.env().scale)
        }
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = synth_library(240); // ~20 albums
        s.route = crate::Route::Albums;
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 900.0), env);
        // Drive to steady state: force a view re-run each frame, landing the off-thread album
        // grouping and draining the decode pool, until a re-run rebuilds NO cards (the grid
        // window, the pane-width tier, and the covers have all settled, so the memo holds). A
        // regression (an unstable version, or the memo removed) never reaches 0 and trips the
        // frame budget below.
        let mut built_any = false;
        let mut t = 0.0f64;
        let mut steady = false;
        for _ in 0..30 {
            rt.update(|s: &mut State, _tx: &mut Tx| {
                s.settle_warm();
                s.media.settle();
            });
            rt.invalidate();
            crate::views::media_card::reset_card_builds();
            rt.frame(t);
            t += 1.0;
            let builds = crate::views::media_card::card_builds();
            built_any |= builds > 0;
            if builds == 0 {
                steady = true;
                break;
            }
        }
        assert!(built_any, "the grid built its visible cards at least once");
        assert!(
            steady,
            "a forced re-render stopped rebuilding cards within the frame budget: the shared \
             card's memo holds at steady state (every mounted card reused, no rebuild)"
        );
        // ...and a library rebind (the one choke point for a rescan/reindex/recache) MUST
        // invalidate every card. The steady state just proven means a plain re-render rebuilds
        // nothing, so a rebuild on the very next frame is caused by the rebind ALONE (it bumps
        // art_generation, which the card version captures): no stale card survives a rescan.
        crate::views::media_card::reset_card_builds();
        rt.update(|s: &mut State, _tx: &mut Tx| s.media.rebind_library(&s.host));
        rt.frame(t);
        assert!(
            crate::views::media_card::card_builds() > 0,
            "a library rebind invalidated the card memo (every mounted card rebuilt on rescan)"
        );
    }

    /// Skeleton-first (F4): the VERY FIRST frame after navigating to Albums paints the page
    /// structure AND a placeholder cover tile per visible card, never a blank/frozen wait. With
    /// the cover byte/tag I/O moved off the UI thread (F1), that first frame builds without
    /// blocking on any decode, so the grid is populated with skeleton tiles immediately and fills
    /// in as covers resolve on the pool. The offline host decodes nothing synchronously, so a
    /// cold first frame that still contains the card chrome + cover tiles is the proof.
    #[test]
    fn albums_paints_structure_and_skeleton_tiles_on_the_first_frame() {
        use rune::{Env, Runtime};
        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            albums_page(s, &p, cx, cx.env().scale)
        }
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = synth_library(240); // ~20 albums
        s.route = crate::Route::Albums;
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 900.0), env);
        rt.frame(0.0); // the cold first frame: no prior layout, no decoded covers
        let els = rt.elements();
        let has_cards = els
            .iter()
            .any(|e| e.key.as_deref().is_some_and(|k| k.starts_with("album-")));
        let cover_tiles = els
            .iter()
            .filter(|e| e.key.as_deref() == Some("cover-area"))
            .count();
        assert!(
            has_cards,
            "the album cards are built on the first frame (structure appears immediately)"
        );
        assert!(
            cover_tiles > 0,
            "every visible card shows a skeleton/placeholder cover tile on the first frame, got {cover_tiles}"
        );
    }

    /// Skeleton-first with the OFF-THREAD builder wired (F-P1): the cold first frame paints
    /// placeholder tiles and NO real album cards (the O(library) grouping has not landed);
    /// once the warmer settles, the real cards appear with the real album count. Proves the
    /// grid never blocks the first paint on the grouping, and that it resolves to the real
    /// data (asserting real counts, not `is_some`).
    #[test]
    fn albums_shows_a_skeleton_until_the_off_thread_grouping_lands() {
        use rune::{Env, Runtime};
        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            albums_page(s, &p, cx, cx.env().scale)
        }
        let real_cards = |rt: &mut Runtime<State>| {
            rt.elements()
                .iter()
                .filter(|e| {
                    e.key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("album-") && k != "album-detail")
                })
                .count()
        };
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = synth_library(240); // 20 albums
        s.warmer.wire(); // the grouping now builds off the UI thread -> skeleton first
        s.route = crate::Route::Albums;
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
            "no real album cards appear before the off-thread grouping lands"
        );
        // Settle the warmer (the grouping lands + is pumped into the cache) + one frame.
        rt.update(|s: &mut State, _tx: &mut Tx| s.settle_warm());
        rt.frame(1.0);
        assert_eq!(
            rt.state.grouped_albums().len(),
            20,
            "the grouping resolves to the real 20 albums"
        );
        assert!(
            real_cards(&mut rt) > 0,
            "the real album cards appear after the grouping lands"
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

    /// Skeleton-first for the album DETAIL page (F-P1): with the off-thread grouping wired, the
    /// cold first frame at an open album paints the neutral hero SKELETON (no real tracklist),
    /// and once the warmer settles the real page appears with its real track rows. Asserts the
    /// skeleton-vs-real distinction (and the real track-row count), not `is_some`.
    #[test]
    fn album_detail_shows_a_page_skeleton_until_the_off_thread_grouping_lands() {
        use rune::{Env, Runtime};
        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            album_detail(s, &p, cx, cx.env().scale)
        }
        let has = |rt: &Runtime<State>, key: &str| {
            rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
        };
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        // AlbA has two tracks (so the real tracklist has `album-track-0` and `-1`), AlbB one.
        s.library = vec![
            atv(1, "Artist", "AlbA"),
            atv(2, "Artist", "AlbA"),
            atv(3, "Artist", "AlbB"),
        ];
        s.warmer.wire(); // the grouping now builds off the UI thread -> page skeleton first
        s.open_album = Some(crate::AlbumRef {
            key: crate::views::albums::test_album_key(Some("AlbA")),
            name: "AlbA".into(),
            album: None,
        });
        s.route = crate::Route::Album;
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 900.0), env);
        rt.frame(0.0); // cold: grouping not landed -> the album-detail page skeleton
        assert!(
            has(&rt, "album-skeleton-hero"),
            "the cold first frame paints the album-detail skeleton hero"
        );
        assert!(
            !has(&rt, "album-tracks"),
            "no real tracklist before the off-thread grouping lands"
        );
        // Settle the warmer (the grouping lands + is pumped) + one frame.
        rt.update(|s: &mut State, _tx: &mut Tx| s.settle_warm());
        rt.frame(1.0);
        assert_eq!(
            rt.state.grouped_albums().len(),
            2,
            "the grouping resolves to the real 2 albums"
        );
        assert!(
            has(&rt, "album-tracks"),
            "the real tracklist appears after the grouping lands"
        );
        assert!(
            !has(&rt, "album-skeleton-hero"),
            "the skeleton hero is gone once the real page paints"
        );
    }

    /// An album's `remote_source` is the unanimous host across every one of
    /// its tracks; a mix of remote and local has no consensus and must show
    /// no badge.
    #[test]
    fn group_albums_resolves_remote_source_consensus() {
        let mut remote1 = atv(1, "Bach", "Cello Suites");
        remote1.remote_source = Some("h".to_string());
        let mut remote2 = atv(2, "Bach", "Cello Suites");
        remote2.remote_source = Some("h".to_string());
        let all_remote = group_albums(&[remote1, remote2]);
        assert_eq!(
            all_remote[0].remote_source,
            Some("h".to_string()),
            "every track shares the same host"
        );

        let mut remote = atv(3, "Bach", "Goldberg");
        remote.remote_source = Some("h".to_string());
        let local = atv(4, "Bach", "Goldberg");
        let mixed = group_albums(&[remote, local]);
        assert_eq!(
            mixed[0].remote_source, None,
            "a local track in the mix breaks consensus"
        );

        let all_local = group_albums(&[atv(5, "Bach", "Partitas"), atv(6, "Bach", "Partitas")]);
        assert_eq!(all_local[0].remote_source, None, "all local -> no badge");
    }

    #[test]
    fn total_duration_rounds_to_whole_minutes_and_formats_hours() {
        let _locale = crate::config::use_test_locale("en");
        assert_eq!(fmt_total_dur(45.0 * 60.0), "45 min");
        assert_eq!(fmt_total_dur(83.0 * 60.0), "1 h 23 min");
        assert_eq!(fmt_total_dur(0.0), "0 min");
        assert_eq!(fmt_total_dur(29.0), "0 min", "under 30 s rounds down");
        assert_eq!(fmt_total_dur(31.0), "1 min", "over 30 s rounds up");
    }

    #[test]
    fn album_year_prefers_selected_source_with_fallback() {
        use crate::config::AlbumYearSource::*;
        let a = Album {
            key: 1,
            album_ref: None,
            identity: crate::covers::AlbumIdentity::new(String::new()),
            name: "x".into(),
            artist: "y".into(),
            disc_count: 1,
            cover_id: 0,
            ids: vec![],
            original_date: 1973u32 << 9,
            release_date: 2015u32 << 9,
            remote_source: None,
            dr: None,
            genres: Vec::new(),
        };
        assert_eq!(album_year(&a, Original), Some(1973));
        assert_eq!(album_year(&a, Release), Some(2015));
        // fallback: release known, original unknown, Original selected → release
        let b = Album {
            original_date: 0,
            release_date: 2015u32 << 9,
            ..a.clone()
        };
        assert_eq!(album_year(&b, Original), Some(2015));
        // both unknown → None
        let c = Album {
            original_date: 0,
            release_date: 0,
            ..a
        };
        assert_eq!(album_year(&c, Original), None);
    }

    #[test]
    fn album_dr_means_analyzed_tracks_and_is_none_when_unanalyzed() {
        // The mean of the analyzed members' DR (6, 12, 18 → 12.0).
        assert_eq!(album_dr([6.0, 12.0, 18.0]), Some(12.0));
        assert_eq!(album_dr([8.5]), Some(8.5));
        // No analyzed member tracks yet → no album DR.
        assert_eq!(album_dr(std::iter::empty::<f32>()), None);
    }

    #[test]
    fn group_albums_means_the_member_tracks_dr() {
        let dr_track = |id: u32, album: &str, dr: Option<f32>| {
            let mut t = atv(id, "A", album);
            t.loudness = dr.map(|d| soul_player_host::TrackLoudness {
                integrated_lufs: -14.0,
                lra: 5.0,
                true_peak_dbtp: -1.0,
                plr: 8.0,
                dr: d,
            });
            t
        };
        let albums = group_albums(&[
            dr_track(1, "X", Some(6.0)),
            dr_track(2, "X", Some(12.0)), // album X: mean(6, 12) = 9.0
            dr_track(3, "Y", None),       // album Y: nothing analyzed yet
        ]);
        assert_eq!(
            albums[0].dr,
            Some(9.0),
            "album DR is the mean of its analyzed tracks"
        );
        assert_eq!(albums[1].dr, None, "an all-un-analyzed album has no DR");
    }

    #[test]
    fn albums_of_artist_folds_only_that_artists_albums_first_seen() {
        let _locale = crate::config::use_test_locale("en");
        let lib = vec![
            atv(1, "Bach", "Cello Suites"),
            atv(2, "Satie", "Gymnopedies"),
            atv(3, "Bach", "Cello Suites"),
            atv(4, "Bach", "Goldberg"),
        ];
        let albums = albums_of_artist(&lib, "Bach", crate::config::AlbumYearSource::Original);
        assert_eq!(albums.len(), 2, "only Bach's two albums");
        assert_eq!(albums[0].name, "Cello Suites");
        assert_eq!(
            albums[0].ids,
            vec![1, 3],
            "both Cello Suites tracks fold in"
        );
        assert_eq!(albums[1].name, "Goldberg");
        assert_eq!(albums[1].ids, vec![4]);
    }

    /// The Discography must re-sort by whichever date is currently selected:
    /// A is earlier by original date, B is earlier by release date, so the two
    /// toggle positions must disagree on the order.
    #[test]
    fn discography_sorts_by_the_selected_date() {
        use crate::config::AlbumYearSource::*;
        let _locale = crate::config::use_test_locale("en");
        let mut a = atv(1, "Artist", "A");
        a.original_date = 1990u32 << 9;
        a.release_date = 2010u32 << 9;
        let mut b = atv(2, "Artist", "B");
        b.original_date = 1980u32 << 9;
        b.release_date = 2020u32 << 9;
        let lib = vec![a, b];

        let by_original = albums_of_artist(&lib, "Artist", Original);
        assert_eq!(
            by_original
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>(),
            vec!["B", "A"],
            "1980 < 1990"
        );

        let by_release = albums_of_artist(&lib, "Artist", Release);
        assert_eq!(
            by_release
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>(),
            vec!["A", "B"],
            "2010 < 2020"
        );
    }

    /// End-to-end through the real Albums grid: a seeded 1973 album's card
    /// shows "Artist · 1973"; an album with no known year falls back to the
    /// artist alone, never a stray "· 0".
    #[test]
    fn album_card_renders_the_year_or_falls_back_to_the_artist_alone() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            albums_page(s, &p, cx, scale)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut dated = atv(1, "Pavement", "Crooked Rain");
        dated.original_date = 1973u32 << 9;
        let undated = atv(2, "NoYear", "Mystery");

        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![dated, undated];
        s.route = crate::Route::Albums;
        // Pin the source rather than trust the ambient persisted config.
        s.album_year = crate::config::AlbumYearSource::Original;

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);

        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(
            texts.iter().any(|t| t == "Pavement · 1973"),
            "a known year renders as \"Artist · year\"; got {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "NoYear"),
            "an unknown year falls back to the artist alone; got {texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t.contains("· 0")),
            "never render a bare zero year; got {texts:?}"
        );
    }

    /// A long album title wraps to two lines (clamped with an ellipsis, never one
    /// truncated line), and a short title still sits in a tile exactly as tall as
    /// its neighbour's: the two title lines are reserved so the row stays even.
    #[test]
    fn album_card_wraps_a_long_title_to_two_lines_and_keeps_tiles_uniform() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            albums_page(s, &p, cx, scale)
        }

        let _locale = crate::config::use_test_locale("en");
        let long = "Genshin Impact - Forest of Jnana and Vidya (Original Game Soundtrack)";
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![atv(1, "HOYO-MiX", long), atv(2, "Solo", "Short")];
        s.route = crate::Route::Albums;
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);

        let els = rt.elements();
        let title_h = |name: &str| {
            els.iter()
                .find(|e| e.text.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("title {name:?} not rendered"))
                .rect[3]
        };
        let line = type_::CARD_TITLE.line_height;
        assert!(
            (title_h(long) - 2.0 * line).abs() < 1.0,
            "the long title measures two lines tall ({}), got {}",
            2.0 * line,
            title_h(long)
        );
        let card_h = |key: &str| {
            els.iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("card {key:?} missing"))
                .rect[3]
        };
        let (a, b) = (card_h("album-0"), card_h("album-1"));
        assert!(
            (a - b).abs() < 0.5,
            "a one-line title keeps its tile as tall as its neighbour: {a} vs {b}"
        );
        let cover_h = els
            .iter()
            .find(|e| e.key.as_deref() == Some("cover-area"))
            .expect("cover area")
            .rect[3];
        let caption = a - cover_h;
        assert!(
            (caption - ALBUM_CAPTION_H).abs() < 1.0,
            "the row-stride caption ({ALBUM_CAPTION_H}) matches the tile's text block ({caption})"
        );

        // The short title's subtitle sits directly beneath it, one line plus the
        // gap, NOT pushed down by a reserved empty second title line. (The uniform
        // tile height is held by the text column, so the slack falls below.)
        let top = |name: &str| {
            els.iter()
                .find(|e| e.text.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("{name:?} not rendered"))
                .rect[1]
        };
        let subtitle_offset = top("Solo") - top("Short");
        let expected = line + space::XXS;
        assert!(
            (subtitle_offset - expected).abs() < 1.5,
            "a one-line title's subtitle tucks right under it (expected {expected}, got {subtitle_offset})"
        );
    }

    /// The album DR indicator belongs on the detail page, not the grid: album grid cards
    /// never paint a DR badge on the cover, even for a fully-analyzed album with the
    /// loudness columns turned on. (The album DR still rides the detail header's meta line,
    /// see `album_detail_header_shows_the_album_dr_when_analyzed`.)
    #[test]
    fn album_grid_cards_never_show_a_dr_badge() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            albums_page(s, &p, cx, scale)
        }

        let _locale = crate::config::use_test_locale("en");
        let dr_track = |id: u32, album: &str, dr: Option<f32>| {
            let mut t = atv(id, "A", album);
            t.loudness = dr.map(|d| soul_player_host::TrackLoudness {
                integrated_lufs: -14.0,
                lra: 5.0,
                true_peak_dbtp: -1.0,
                plr: 8.0,
                dr: d,
            });
            t
        };

        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        // Album "X" is fully analyzed (mean 9), "Y" is not: neither may paint a badge.
        s.library = vec![
            dr_track(1, "X", Some(6.0)),
            dr_track(2, "X", Some(12.0)),
            dr_track(3, "Y", None),
        ];
        s.route = crate::Route::Albums;
        s.show_loudness_columns = true; // even with loudness on, the grid stays badge-free

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);

        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(
            !texts.iter().any(|t| t.starts_with("DR")),
            "album grid cards must not paint a DR badge, DR belongs on the detail page; got {texts:?}"
        );
    }

    /// End-to-end through the real Albums grid: a remote album's card shows
    /// the same cloud badge + "streams from" tooltip the track rows and
    /// now-playing line already show, keyed off the card rather than a track
    /// id; a local album's card shows none.
    #[test]
    fn album_card_shows_the_remote_badge_for_a_remote_album() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            albums_page(s, &p, cx, scale)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut remote_track = atv(1, "Remote Artist", "Remote Album");
        remote_track.remote_source = Some("listen.home.lan".into());
        let local_track = atv(2, "Local Artist", "Local Album");

        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![remote_track, local_track];
        s.route = crate::Route::Albums;

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);

        let badge_visible = |rt: &Runtime<State>, key: &str| {
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some(key) && e.opacity > 0.01)
        };
        assert!(
            badge_visible(&rt, "album-0-remote"),
            "the remote album's card should show the cloud badge"
        );
        assert!(
            !badge_visible(&rt, "album-1-remote"),
            "the local album's card should show no badge"
        );
        let help = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("album-0-remote"))
            .and_then(|e| e.help);
        assert_eq!(
            help.as_deref(),
            Some("Streams from listen.home.lan"),
            "the card badge's tooltip should name the source host"
        );
    }

    /// A remote album's detail-page header shows the same cloud badge +
    /// tooltip next to the title; a local album's header shows none.
    #[test]
    fn album_detail_header_shows_the_remote_badge_for_a_remote_album() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            album_detail(s, &p, cx, scale)
        }

        fn render(s: State) -> Runtime<State> {
            let env = Env {
                system_dark: true,
                scale: 2.0,
            };
            let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
            rt.frame(0.0);
            rt
        }

        let _locale = crate::config::use_test_locale("en");

        let mut remote_track = atv(1, "Artist", "Remote Album");
        remote_track.remote_source = Some("listen.home.lan".into());
        let mut remote_state = State::new(soul_player_host::PlayerHandle::offline());
        remote_state.library = vec![remote_track];
        remote_state.route = crate::Route::Album;
        remote_state.open_album = Some(crate::AlbumRef::by_name("Remote Album"));
        let remote_rt = render(remote_state);
        let badge = remote_rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("album-remote"));
        assert!(
            badge.is_some(),
            "a remote album's header should show the cloud badge"
        );
        assert_eq!(
            badge.and_then(|e| e.help).as_deref(),
            Some("Streams from listen.home.lan"),
            "the header badge's tooltip should name the source host"
        );

        let local_track = atv(2, "Artist", "Local Album");
        let mut local_state = State::new(soul_player_host::PlayerHandle::offline());
        local_state.library = vec![local_track];
        local_state.route = crate::Route::Album;
        local_state.open_album = Some(crate::AlbumRef::by_name("Local Album"));
        let local_rt = render(local_state);
        assert!(
            !local_rt
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("album-remote")),
            "a local album's header should show no badge"
        );
    }

    /// The album detail header's meta line carries the album DR (mean of its analyzed
    /// tracks) once at least one track is analyzed.
    #[test]
    fn album_detail_header_shows_the_album_dr_when_analyzed() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            album_detail(s, &p, cx, scale)
        }

        let _locale = crate::config::use_test_locale("en");
        let dr_track = |id: u32, dr: f32| {
            let mut t = atv(id, "Artist", "Analyzed Album");
            t.loudness = Some(soul_player_host::TrackLoudness {
                integrated_lufs: -14.0,
                lra: 5.0,
                true_peak_dbtp: -1.0,
                plr: 8.0,
                dr,
            });
            t
        };

        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![dr_track(1, 6.0), dr_track(2, 12.0)]; // mean = 9 → "DR9"
        s.route = crate::Route::Album;
        s.open_album = Some(crate::AlbumRef::by_name("Analyzed Album"));

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);

        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(
            texts.iter().any(|t| t.contains("DR9")),
            "the detail header meta includes the album DR; got {texts:?}"
        );
    }

    /// The album hero puts a clock icon before its "{n} tracks, {dur}" meta
    /// (the original's hero), rendered as an `album-meta-line` row. Guards the
    /// `meta_icon` threading through the shared `detail_hero`.
    #[test]
    fn album_detail_hero_has_the_clock_meta_line() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            album_detail(s, &p, cx, scale)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![atv(1, "Artist", "An Album"), atv(2, "Artist", "An Album")];
        s.route = crate::Route::Album;
        s.open_album = Some(crate::AlbumRef::by_name("An Album"));
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);
        assert!(
            rt.find("album-meta-line").is_some(),
            "the album hero meta renders as a clock-icon row"
        );
    }

    /// The album detail's "reissued" note must compare YEARS, not full packed
    /// dates, and must only fire when it adds information beyond the subtitle
    /// already shown. Renders the real detail page through a local test-only
    /// view fn (same pattern as the albums-grid render test above).
    #[test]
    fn reissue_note_only_fires_when_it_adds_a_year_beyond_the_subtitle() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            album_detail(s, &p, cx, scale)
        }

        fn detail_texts(s: State) -> Vec<String> {
            let env = Env {
                system_dark: true,
                scale: 2.0,
            };
            let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
            rt.frame(0.0);
            rt.elements().into_iter().filter_map(|e| e.text).collect()
        }

        fn seeded(
            album_name: &str,
            original_date: u32,
            release_date: u32,
            src: crate::config::AlbumYearSource,
        ) -> State {
            let mut t = atv(1, "Can", album_name);
            t.original_date = original_date;
            t.release_date = release_date;
            let mut s = State::new(soul_player_host::PlayerHandle::offline());
            s.library = vec![t];
            s.route = crate::Route::Album;
            s.open_album = Some(crate::AlbumRef::by_name(album_name));
            s.album_year = src;
            s
        }

        let _locale = crate::config::use_test_locale("en");
        use crate::config::AlbumYearSource::{Original, Release};

        // The bug case: same year, different precision (a year-only
        // MusicBrainz original alongside a fully-dated local release). Must
        // NOT show a redundant "reissued 1973" next to a "1973" subtitle.
        let texts = detail_texts(seeded(
            "Future Days",
            1973u32 << 9,
            (1973u32 << 9) | (6 << 5) | 15,
            Original,
        ));
        assert!(
            !texts.iter().any(|t| t.contains("reissued")),
            "same-year mixed precision must not show a redundant reissue note; got {texts:?}"
        );

        // A genuine reissue: different years, Original selected (subtitle
        // shows 1973) → the release year is new information.
        let texts = detail_texts(seeded("Tago Mago", 1973u32 << 9, 2015u32 << 9, Original));
        assert!(
            texts.iter().any(|t| t.contains("reissued 2015")),
            "a genuine reissue year must be noted; got {texts:?}"
        );

        // Same dates, but Release selected: the subtitle already shows 2015,
        // so a "reissued 2015" note would be redundant.
        let texts = detail_texts(seeded("Tago Mago", 1973u32 << 9, 2015u32 << 9, Release));
        assert!(
            !texts.iter().any(|t| t.contains("reissued")),
            "release-year subtitle already shows the year; the note would be redundant; got {texts:?}"
        );
    }

    /// `filter_albums` keeps an album when the query substring-matches its
    /// name OR its artist (case-insensitively), and keeps everything for an
    /// empty query.
    #[test]
    fn filter_albums_matches_name_or_artist_case_insensitively() {
        let albums = group_albums(&[
            atv(1, "Pavement", "Crooked Rain"),
            atv(2, "Can", "Tago Mago"),
            atv(3, "Beck", "Mellow Gold"),
        ]);
        let by_name = filter_albums(albums.clone(), "mago");
        assert_eq!(
            by_name.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            vec!["Tago Mago"],
            "a name substring match (lowercased query) keeps only that album"
        );
        let by_artist = filter_albums(albums.clone(), "beck");
        assert_eq!(
            by_artist
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Mellow Gold"],
            "an artist substring match keeps that album even when the name doesn't match"
        );
        let empty_query = filter_albums(albums.clone(), "");
        assert_eq!(empty_query.len(), 3, "an empty query keeps every album");
        let no_match = filter_albums(albums, "zzz");
        assert!(no_match.is_empty(), "no match keeps nothing");
    }

    /// End-to-end through the real Albums grid: the search box renders above
    /// the grid, and typing a query that matches only one album's name or
    /// artist narrows the grid down to it; clearing it shows every album again.
    #[test]
    fn albums_search_narrows_the_grid() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            albums_page(s, &p, cx, scale)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![
            atv(1, "Pavement", "Crooked Rain"),
            atv(2, "Can", "Tago Mago"),
        ];
        s.route = crate::Route::Albums;

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);
        assert!(
            rt.find("albums-search").is_some(),
            "the search box renders above the grid"
        );
        // Match by rendered text, not slot key: a filtered grid re-indexes its
        // remaining cards from 0, so "album-0" exists regardless of which
        // album survived, only the text proves it's the right one. Skip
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
            texts(&rt).iter().any(|t| t == "Crooked Rain")
                && texts(&rt).iter().any(|t| t == "Tago Mago"),
            "both albums show with no query"
        );

        rt.update(|st: &mut State, _tx: &mut Tx| st.album_search = rune::TextEdit::new("tago"));
        rt.frame(0.0);
        assert!(
            texts(&rt).iter().any(|t| t == "Tago Mago"),
            "the name match stays"
        );
        assert!(
            !texts(&rt).iter().any(|t| t == "Crooked Rain"),
            "the non-match is filtered out of the grid"
        );

        // The query also matches by artist, not just album name.
        rt.update(|st: &mut State, _tx: &mut Tx| st.album_search = rune::TextEdit::new("pavement"));
        rt.frame(0.0);
        assert!(
            texts(&rt).iter().any(|t| t == "Crooked Rain"),
            "an artist-name match keeps that album"
        );
        assert!(!texts(&rt).iter().any(|t| t == "Tago Mago"));

        rt.update(|st: &mut State, _tx: &mut Tx| st.album_search = rune::TextEdit::new(""));
        rt.frame(0.0);
        assert!(
            texts(&rt).iter().any(|t| t == "Crooked Rain")
                && texts(&rt).iter().any(|t| t == "Tago Mago"),
            "clearing the query shows every album again"
        );
    }

    /// The Filters button toggles the genre-chip row, and selecting a genre
    /// narrows the grid to albums that have a track in that genre.
    #[test]
    fn albums_genre_filter_narrows_the_grid() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            albums_page(s, &p, cx, cx.env().scale)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        let mut rock = atv(1, "Pavement", "Crooked Rain");
        rock.genre = Some("Rock".into());
        let mut jazz = atv(2, "Can", "Tago Mago");
        jazz.genre = Some("Jazz".into());
        s.library = vec![rock, jazz];
        s.route = crate::Route::Albums;

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);
        assert!(
            rt.find("albums-filters-toggle").is_some(),
            "the Filters button renders"
        );
        assert!(
            rt.find("albums-genre-chip-0").is_none(),
            "chips stay hidden until Filters is opened"
        );

        rt.update(|st: &mut State, _tx: &mut Tx| st.albums_filters_open = true);
        rt.frame(0.0);
        assert!(
            rt.find("albums-genre-chip-0").is_some(),
            "opening Filters reveals the genre chips"
        );

        let texts = |rt: &Runtime<State>| -> Vec<String> {
            rt.elements()
                .into_iter()
                .filter(|e| !e.exiting)
                .filter_map(|e| e.text)
                .collect()
        };
        rt.update(|st: &mut State, _tx: &mut Tx| {
            st.album_genre_filter.insert("Jazz".into());
        });
        rt.frame(0.0);
        assert!(
            texts(&rt).iter().any(|t| t == "Tago Mago"),
            "the selected-genre album stays"
        );
        assert!(
            !texts(&rt).iter().any(|t| t == "Crooked Rain"),
            "an album with no track in the selected genre is filtered out"
        );

        rt.update(|st: &mut State, _tx: &mut Tx| st.album_genre_filter.clear());
        rt.frame(0.0);
        assert!(
            texts(&rt).iter().any(|t| t == "Crooked Rain")
                && texts(&rt).iter().any(|t| t == "Tago Mago"),
            "clearing the genre filter shows every album again"
        );
    }

    /// A genre filter whose genre is no longer in the library strands the Albums page:
    /// the grid goes empty, the Filters button stays lit, but there is no chip to
    /// deselect (the chip row is built from current-library genres). The empty-state
    /// offers a Clear button so the filter is always escapable.
    #[test]
    fn a_stale_genre_filter_can_be_cleared_from_the_empty_state() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            albums_page(s, &p, cx, cx.env().scale)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        let mut rock = atv(1, "Pavement", "Crooked Rain");
        rock.genre = Some("Rock".into());
        s.library = vec![rock];
        s.route = crate::Route::Albums;
        // A genre no album in the library has (its tracks were removed by a rescan
        // while the filter was active): the grid empties with no chip left to clear.
        s.album_genre_filter.insert("Polka".into());

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);

        let texts = |rt: &Runtime<State>| -> Vec<String> {
            rt.elements()
                .into_iter()
                .filter(|e| !e.exiting)
                .filter_map(|e| e.text)
                .collect()
        };
        assert!(
            !texts(&rt).iter().any(|t| t == "Crooked Rain"),
            "the stale filter matches no album, so the grid is empty"
        );

        let (x, y) = rt
            .find("albums-clear-filters")
            .expect("a Clear button is offered when a filter strands the page");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);

        assert!(
            rt.state.album_genre_filter.is_empty(),
            "pressing Clear drops the stale filter"
        );
        assert!(
            texts(&rt).iter().any(|t| t == "Crooked Rain"),
            "clearing the filter restores the albums"
        );
    }

    /// The selected Albums genre filter SURVIVES navigation (go_back + navigate_to) so
    /// returning to the list keeps what you filtered to; only the filter PANEL toggle is
    /// page-scoped and closes. A sidebar switch resets the filter (see the sidebar tests).
    #[test]
    fn albums_filter_persists_on_nav_while_the_panel_closes() {
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.albums_filters_open = true;
        s.album_genre_filter.insert("Jazz".into());
        crate::go_back(&mut s);
        assert!(!s.albums_filters_open, "go_back closes the filter panel");
        assert!(
            s.album_genre_filter.contains("Jazz"),
            "go_back keeps the selected genre filter"
        );
        s.albums_filters_open = true;
        s.album_genre_filter.insert("Rock".into());
        crate::navigate_to(&mut s, crate::Route::Albums, None, None, None, None);
        assert!(
            !s.albums_filters_open,
            "navigate_to closes the filter panel"
        );
        assert!(
            s.album_genre_filter.contains("Jazz") && s.album_genre_filter.contains("Rock"),
            "navigate_to keeps the selected genre filter"
        );
    }

    /// End-to-end through the real album-detail page: the column-header row
    /// renders above the track list, with TITLE/FORMAT/DURATION labels.
    #[test]
    fn album_detail_header_shows_the_column_labels() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            album_detail(s, &p, cx, scale)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut t = atv(1, "Broke For Free", "Directionless EP");
        t.format = Some("MP3".into());
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.library = vec![t];
        s.route = crate::Route::Album;
        s.open_album = Some(crate::AlbumRef::by_name("Directionless EP"));

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        // Two frames: the shared header gates its FORMAT / loudness columns on the pane's
        // measured width, which the first frame hasn't committed yet. The second reads the
        // wide (~1100) album-detail pane, so the FORMAT column joins.
        rt.frame(0.0);
        rt.frame(0.0);

        assert!(
            rt.find("tracks-header").is_some(),
            "the shared header row renders above the track list"
        );
        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(texts.iter().any(|t| t == "TITLE"), "TITLE label renders");
        assert!(texts.iter().any(|t| t == "FORMAT"), "FORMAT label renders");
        assert!(
            texts.iter().any(|t| t == "DURATION"),
            "DURATION label renders"
        );
    }

    /// A two-disc album (disc 1: ids 1, 2; disc 2: id 3) on its open detail page,
    /// over a recording host so the play commands can be read back.
    fn two_disc_album_page() -> State {
        let mut lib = vec![
            ktv(1, "Box", 7, 1, 1),
            ktv(2, "Box", 7, 1, 2),
            ktv(3, "Box", 7, 2, 1),
        ];
        for t in &mut lib {
            t.disc_count = 2;
        }
        lib[2].duration_secs = 180.0;
        let mut s = State::new(soul_player_host::PlayerHandle::recording());
        s.library = lib;
        s.route = crate::Route::Album;
        s.open_album = Some(crate::AlbumRef {
            key: 7,
            name: "Box".into(),
            album: None,
        });
        s
    }

    fn render_album_page(s: State) -> rune::Runtime<State> {
        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            album_detail(s, &p, cx, scale)
        }
        let env = rune::Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = rune::Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);
        rt
    }

    /// The `PlayContext` commands the recording host received.
    fn play_contexts(rt: &rune::Runtime<State>) -> Vec<(Vec<u32>, u32)> {
        rt.state
            .host
            .recorded_commands()
            .into_iter()
            .filter_map(|c| match c {
                Command::PlayContext { ids, start } => Some((ids, start)),
                _ => None,
            })
            .collect()
    }

    /// Clicking a disc-2 row plays that track, within the album's (disc, track)
    /// list; disc 2's header shows its own duration.
    #[test]
    fn clicking_a_disc_two_row_plays_that_track() {
        let _locale = crate::config::use_test_locale("en");
        let mut rt = render_album_page(two_disc_album_page());
        let text_of = |rt: &rune::Runtime<State>, k: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(k))
                .and_then(|e| e.text)
        };
        assert_eq!(text_of(&rt, "album-disc-2-dur").as_deref(), Some("3 min"));
        assert_eq!(text_of(&rt, "album-disc-1-dur").as_deref(), Some("2 min"));
        // The third rendered row (disc 2's track, id 3) keys by id on the shared row.
        click(&mut rt, "track-3");
        assert_eq!(play_contexts(&rt), [(vec![1, 2, 3], 2)]);
    }

    /// The play list is the rows the page renders, not `Album::ids`: an id the
    /// library no longer resolves (a grouping that lags the library) must not
    /// shift which track a row starts.
    #[test]
    fn a_row_plays_its_own_track_when_the_grouping_lags_the_library() {
        let _locale = crate::config::use_test_locale("en");
        let s = two_disc_album_page();
        let mut album = group_albums(&s.library).remove(0);
        album.ids = vec![1, 99, 2, 3];
        let fp = s.library_fingerprint();
        *s.albums_cache.borrow_mut() = Some((fp, vec![album].into()));
        let mut rt = render_album_page(s);
        click(&mut rt, "track-3");
        assert_eq!(
            play_contexts(&rt),
            [(vec![1, 2, 3], 2)],
            "the disc-2 row starts track 3"
        );
    }

    /// The album page is built once per (library, album): a second frame reuses
    /// it, and a library change rebuilds it.
    #[test]
    fn album_page_is_memoized_until_the_library_changes() {
        let mut s = two_disc_album_page();
        let r = s.open_album.clone().unwrap();
        let a = s.album_page(&r).expect("the album resolves");
        let b = s.album_page(&r).expect("the album resolves");
        assert!(
            std::rc::Rc::ptr_eq(&a, &b),
            "same library and album: cached"
        );
        assert_eq!(&*a.play_ids, &[1, 2, 3]);
        assert_eq!(a.discs.len(), 2);

        let mut t = ktv(4, "Box", 7, 2, 2);
        t.disc_count = 2;
        s.library.push(t);
        let c = s.album_page(&r).expect("still resolves");
        assert!(!std::rc::Rc::ptr_eq(&a, &c), "a library change rebuilds");
        assert_eq!(&*c.play_ids, &[1, 2, 3, 4]);
    }

    /// The cache is keyed by album: opening another album builds its own page.
    #[test]
    fn album_page_cache_is_per_album() {
        let mut s = two_disc_album_page();
        s.library.push(ktv(9, "Other", 8, 1, 1));
        let boxed = crate::AlbumRef {
            key: 7,
            name: "Box".into(),
            album: None,
        };
        let other = crate::AlbumRef {
            key: 8,
            name: "Other".into(),
            album: None,
        };
        assert_eq!(&*s.album_page(&boxed).unwrap().play_ids, &[1, 2, 3]);
        assert_eq!(&*s.album_page(&other).unwrap().play_ids, &[9]);
        assert_eq!(&*s.album_page(&boxed).unwrap().play_ids, &[1, 2, 3]);
    }

    /// Rows share the page's play list instead of each copying it (the copy was
    /// O(rows) per row, O(rows^2) per frame).
    #[test]
    fn album_rows_share_the_page_play_list() {
        let _locale = crate::config::use_test_locale("en");
        let rt = render_album_page(two_disc_album_page());
        let r = rt.state.open_album.clone().unwrap();
        let page = rt.state.album_page(&r).unwrap();
        assert!(
            std::rc::Rc::strong_count(&page.play_ids) > 3,
            "3 rendered rows hold clones of the one shared list, got {}",
            std::rc::Rc::strong_count(&page.play_ids)
        );
    }

    /// A disc header only shows when the page really has more than one disc
    /// section (a two-disc album with only disc 1 in the library reads flat).
    #[test]
    fn no_disc_headers_when_only_one_disc_is_present() {
        let _locale = crate::config::use_test_locale("en");
        let mut s = two_disc_album_page();
        s.library.truncate(2);
        let rt = render_album_page(s);
        assert!(rt.find("track-2").is_some());
        assert!(rt.find("album-disc-1").is_none(), "one section: no header");
    }

    /// Clicking the detail hero's secondary "add to queue" button enqueues
    /// every one of the album's track ids, in order (the whole-album
    /// counterpart to the per-track `+` button on a Tracks row).
    #[test]
    fn detail_enqueue_all_button_enqueues_every_track_in_order() {
        use rune::{Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            album_detail(s, &p, cx, scale)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::recording());
        s.library = vec![
            atv(1, "Broke For Free", "Directionless EP"),
            atv(2, "Broke For Free", "Directionless EP"),
        ];
        s.route = crate::Route::Album;
        s.open_album = Some(crate::AlbumRef::by_name("Directionless EP"));

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);

        click(&mut rt, "detail-enqueue-all");

        let enqueued: Vec<u32> = rt
            .state
            .host
            .recorded_commands()
            .into_iter()
            .filter_map(|c| match c {
                Command::Enqueue(id) => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(
            enqueued,
            vec![1, 2],
            "every one of the album's track ids enqueues, in library order"
        );
    }
}
