//! The **one** track-row component. A single configurable row (and its matching
//! header) is reused by the Tracks list, the Genre detail, and the Album / Artist
//! detail pages, so every track list looks and behaves identically. Callers vary it
//! through a [`TrackRow`] spec (cover thumbnail vs a leading number, which columns
//! show); the Spotify-style hover "more" (⋯) button and the row's right-click both
//! open ONE shared context menu. An arch test (`track_rows_only_use_the_shared_component`)
//! forbids any other file from re-implementing a track row.
#![forbid(unsafe_code)]

use rune::{Align, Cursor, Cx, El, PointerPress, Tx, col, el, icon, row, text};
use soul_player_host::{ArtistCredit, Command, TrackLoudness, TrackView};

use crate::State;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::icons;
use crate::views::library::{fmt_dur, format_badge};
use crate::views::player::{cover_inline, remote_badge};

/// How much horizontal room the track list has, in three tiers driven by the
/// content pane's own width (see `track_list`). Each tier reveals one more
/// column band: `Compact` (phone-width) folds artist under the title and drops
/// the loudness columns so the title keeps the space; `Standard` breaks out the
/// artist/album columns and the DR column; `Wide` additionally shows Integrated LUFS.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowWidth {
    Compact,
    Standard,
    Wide,
}

/// What the leading cell shows (when the row is not the now-playing one, which always shows
/// the play/pause glyph): the row's running position, or an explicit track number (an album
/// detail's per-disc numbering).
#[derive(Clone, Copy)]
pub(crate) enum TrackNumber {
    /// `index + 1`, the position within the visible list (Tracks, Genre, Artist top songs).
    RowIndex,
    /// A fixed number, e.g. an album track's number within its disc.
    Explicit(u32),
}

/// How a caller configures the shared [`track_row`]. The Tracks and Genre lists show the cover
/// thumbnail + artist/album columns; the Album detail shows a track number and no cover (the
/// album's own cover is the hero); the Artist "Top Songs" hides the artist column (it is
/// constant). The loudness (DR/LUFS) columns, the ⋯ menu, enqueue and play are shared by all.
#[derive(Clone, Copy)]
pub(crate) struct TrackRow {
    /// Show the 32px album thumbnail in the title column.
    pub(crate) show_cover: bool,
    /// The leading-cell number.
    pub(crate) number: TrackNumber,
    /// Show the artist column (and, when compact, the artist under the title).
    pub(crate) show_artist: bool,
    /// Show the album column.
    pub(crate) show_album: bool,
    /// Column-gating tier from the pane width.
    pub(crate) width: RowWidth,
    /// The row's "hidden from album" state, set only by the album detail page:
    /// `None` on every other surface (no such menu item, never dimmed),
    /// `Some(false)` a normal album row (offers "Hide from album"), `Some(true)` a
    /// hidden one (greyed and non-playing, offers "Show in album").
    pub(crate) album_hidden: Option<bool>,
}

/// The column-gating tier for a DETAIL page's track table (Genre / Album / Artist), from
/// its measured pane width (`page_key` is the page root's key, read from last frame's
/// layout). A mobile-width pane folds to `Compact` (the artist rides under the title, the
/// album/loudness columns drop) so a genre/playlist detail's three text columns do not
/// crush each other at phone widths; a roomy pane gets `Wide`, and the middle is
/// `Standard`. [`track_list`] keeps its own three-tier pick for the full-window Tracks
/// page. Returns `Standard` before the first layout (no measured width yet). The mobile
/// boundary routes through [`crate::ui::Viewport`], the app-wide width classifier.
///
/// [`track_list`]: crate::views::library::track_list
pub(crate) fn detail_row_width(cx: &Cx<State>, page_key: &str) -> RowWidth {
    match cx.layout_size(page_key) {
        Some([w, _]) if w > 760.0 => RowWidth::Wide,
        Some([w, _]) if crate::ui::Viewport::from_width(w).is_mobile() => RowWidth::Compact,
        _ => RowWidth::Standard,
    }
}

/// Whether a detail page's pane is mobile-width, i.e. its track table folds to
/// `Compact`. The detail hero reads this to stack its artwork over its text block,
/// so a page's hero and rows switch to the narrow layout on the same boundary.
pub(crate) fn detail_is_mobile(cx: &Cx<State>, page_key: &str) -> bool {
    matches!(detail_row_width(cx, page_key), RowWidth::Compact)
}

/// The Integrated-LUFS cell for a track row: `-14.0`, or `·` until the track is analyzed
/// (or if it is below the measurement gate / silent).
fn lufs_cell(t: &TrackView, p: &Palette) -> El {
    let label = match t.loudness {
        Some(l) if l.integrated_lufs.is_finite() => format!("{:.1}", l.integrated_lufs),
        _ => "·".to_string(),
    };
    text(label)
        .key(format!("lufs-{}", t.id))
        .font(type_::ITEM)
        .color(p.text_secondary)
        .w(64.0)
}

/// The DR value to show for a track row: `Some(dr)` for a finite analyzed reading,
/// else `None` (un-analyzed, or a non-finite reading, which falls back to the `·`
/// placeholder like `lufs_cell` and `album_dr`). `f32::round as i32` would otherwise
/// turn a NaN into `DR0` and an inf into `DR2147483647`, so the finite reading is
/// filtered here.
fn displayable_dr(loudness: Option<TrackLoudness>) -> Option<f32> {
    loudness.and_then(|l| l.dr.is_finite().then_some(l.dr))
}

/// The DR cell for a track row: `DR12`, color-banded by [`crate::views::signal_path::dr_color`]
/// (green dynamic, warm compressed), or `·` until analyzed. DR is an indicator, not a precise
/// quality score (it is crest factor, not true dynamic range).
fn dr_cell(t: &TrackView, p: &Palette) -> El {
    let (label, color) = match displayable_dr(t.loudness) {
        Some(dr) => (
            format!("DR{}", dr.round() as i32),
            crate::views::signal_path::dr_color(dr, p),
        ),
        None => ("·".to_string(), p.text_secondary),
    };
    text(label)
        .key(format!("dr-{}", t.id))
        .font(type_::ITEM)
        .color(color)
        .w(44.0)
}

#[cfg(test)]
thread_local! {
    /// Counts actual track-row BUILDS (each `memo` MISS), so a test can assert the shared
    /// row's memo holds: a steady re-render (e.g. a playback tick re-running the view) over
    /// an unchanged library/theme/playback reuses every mounted row and must not advance
    /// this. Test-only, so the shipped binary carries no counter. Mirrors
    /// `views::media_card::CARD_BUILDS`.
    static TRACK_ROW_BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Number of track-row builds since the last [`reset_track_row_builds`]. Test-only probe for
/// the "a steady re-render does not rebuild the rows" assertion (the list's memo holding).
#[cfg(test)]
pub(crate) fn track_row_builds() -> u64 {
    TRACK_ROW_BUILDS.with(std::cell::Cell::get)
}

/// Reset the track-row-build probe (see [`track_row_builds`]).
#[cfg(test)]
pub(crate) fn reset_track_row_builds() {
    TRACK_ROW_BUILDS.with(|c| c.set(0));
}

/// Bump the track-row-build probe from inside a row's `memo` closure (a cache miss = a real
/// build).
#[inline]
fn note_track_row_build() {
    #[cfg(test)]
    TRACK_ROW_BUILDS.with(|c| c.set(c.get() + 1));
}

/// One track row, memoized. `ids` is the id list of the *currently visible* (possibly
/// filtered) tracks, so playing starts a context over exactly what's on screen; `index` is
/// the row's position within it. `row_key` is the element key this row is mounted and found
/// by AND the `memo` cache id, so it must be unique within the list: the Tracks / Genre /
/// Album-detail / Artist lists pass `track-{id}` (a track appears once); a playlist, which
/// can list a track twice, passes its position `playlist-row-{i}`. `memo` applies `row_key`
/// as the built row's key, so the inner build sets none.
///
/// Memoized because a playback tick (or any unrelated state change) re-runs the whole view
/// every frame; without this, every mounted row rebuilds its text/cells/menu closures each
/// time. The version tuple captures everything the row's APPEARANCE and its play/menu
/// closures depend on (identity + position, playback state, theme/scale, the cover
/// generation, the displayed metadata and loudness, and the column spec); when unchanged,
/// `memo` reuses the mounted row. The tuple is nested because `Hash` is only implemented
/// for tuples up to arity 12.
#[allow(clippy::too_many_arguments)]
pub(crate) fn track_row(
    s: &State,
    p: &Palette,
    t: &TrackView,
    ids: &std::rc::Rc<[u32]>,
    index: usize,
    spec: &TrackRow,
    scale: f32,
    row_key: &str,
) -> El {
    use crate::views::queue::theme_token;
    // Fold the multi-artist credit list into the memo key so a row rebuilds when its
    // credits change even if the primary `t.artist` and the sampled fields are unchanged
    // (a re-scan can reuse an id with a different feature line). Cheap: credit lists are
    // empty for the single-artist majority, so this hashes nothing for them.
    let credit_hash = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        t.artists.len().hash(&mut h);
        for c in &t.artists {
            c.name.hash(&mut h);
            c.join_phrase.hash(&mut h);
            c.role.hash(&mut h);
        }
        h.finish()
    };
    let version = (
        (t.id, index, ids.len()),
        (
            s.now_playing_id == Some(t.id),
            s.playing,
            s.show_loudness_columns,
        ),
        (theme_token(p), scale.to_bits(), s.media.art_generation()),
        (
            t.title.as_deref(),
            t.artist.as_deref(),
            t.album.as_deref(),
            t.format.as_deref(),
            t.remote_source.as_deref(),
            credit_hash,
        ),
        (
            t.duration_secs.to_bits(),
            t.loudness
                .map(|l| (l.dr.to_bits(), l.integrated_lufs.to_bits())),
        ),
        (
            spec.show_cover,
            spec.show_artist,
            spec.show_album,
            match spec.width {
                RowWidth::Compact => 0u8,
                RowWidth::Standard => 1,
                RowWidth::Wide => 2,
            },
            match spec.number {
                TrackNumber::RowIndex => (0u8, 0u32),
                TrackNumber::Explicit(n) => (1u8, n),
            },
            // Rebuild when a row is hidden / shown so it greys (or un-greys) and its
            // menu item flips, even though the library and playback are unchanged.
            spec.album_hidden,
        ),
    );
    rune::memo(row_key.to_string(), version, move || {
        track_row_inner(s, p, t, ids, index, spec, scale)
    })
}

/// Navigate to the artist whose name is the pressed link's id. Shared by every artist
/// link (track rows, album header, now playing, queue).
pub(crate) fn open_artist(st: &mut State, id: &str) {
    crate::navigate_to(
        st,
        crate::Route::Artist,
        None,
        Some(id.to_string()),
        None,
        None,
    );
}

/// Turn a text El whose content is `name` into a Rune text LINK to that artist: only the
/// name's glyphs take the pointer (hand cursor), it is a Tab stop that Enter/Space
/// presses, and pressing it opens that artist's page (Rune hit-tests the innermost
/// target, so a surrounding clickable row still works). The caller styles the text
/// (font/colour/size); this only adds the link behaviour. The link id IS the artist
/// name. No background hover - the link is the affordance. Used app-wide so every artist
/// name is clickable.
pub(crate) fn link_to_artist(t: El, name: &str, p: &Palette) -> El {
    if name.is_empty() {
        return t;
    }
    t.link(
        rune::Link::new(0..name.len(), name.to_string())
            // Underline on hover and on keyboard focus (the affordance); nothing is
            // drawn at rest, so the name reads as plain text until pointed at.
            .hover(rune::LinkPaint::new().underline(p.fg))
            .focused(rune::LinkPaint::new().underline(p.fg)),
    )
    .link_cursor(Cursor::Pointer)
    .on_link(|st: &mut State, id: &str, _tx: &mut Tx| open_artist(st, id))
}

/// One artist name as a navigable link in the track-row body style.
fn artist_link(name: &str, p: &Palette) -> El {
    link_to_artist(
        text(name.to_string())
            .font(type_::ITEM)
            .color(p.text_secondary)
            .truncate(),
        name,
        p,
    )
}

/// Navigate to the album described by `r`. Shared by every album link (track rows, now
/// playing). Mirrors [`open_artist`].
pub(crate) fn open_album(st: &mut State, r: crate::AlbumRef) {
    crate::navigate_to(st, crate::Route::Album, Some(r), None, None, None);
}

/// Turn a text El whose content is the album name into a Rune LINK to that album: only the
/// name's glyphs take the pointer (hand cursor), it is a Tab stop that Enter/Space presses,
/// and pressing it opens that album's page (Rune hit-tests the innermost target, so a
/// surrounding clickable row still works). The caller styles the text; this only adds the
/// link behaviour. The captured [`crate::AlbumRef`] carries the durable uid, so the link
/// resolves to the same page an album card opens. Plain text for an empty name (no dead
/// link). Mirrors [`link_to_artist`]; used app-wide so every album name is clickable.
pub(crate) fn link_to_album(t: El, album: crate::AlbumRef, p: &Palette) -> El {
    if album.name.is_empty() {
        return t;
    }
    let len = album.name.len();
    t.link(
        rune::Link::new(0..len, album.name.clone())
            .hover(rune::LinkPaint::new().underline(p.fg))
            .focused(rune::LinkPaint::new().underline(p.fg)),
    )
    .link_cursor(Cursor::Pointer)
    .on_link(move |st: &mut State, _id: &str, _tx: &mut Tx| open_album(st, album.clone()))
}

/// One album name as a navigable link in the track-row body style, or plain text when the
/// track has no album title.
fn album_link(t: &TrackView, p: &Palette) -> El {
    let name = t.album.as_deref().unwrap_or_default();
    link_to_album(
        text(name.to_string())
            .font(type_::ITEM)
            .color(p.text_secondary)
            .truncate(),
        crate::AlbumRef {
            key: t.album_key,
            name: name.to_string(),
            album: t.album_ref,
        },
        p,
    )
}

/// Whether a role belongs on the track row's ARTIST line: Main (1), Featured (2) or
/// Performer (3). Composer (5), Producer (6) and Remixer (4) are NOT the performing
/// artist, so they stay out of the artist column (otherwise a track whose composer
/// equals its artist, the common game/anime-OST case, prints the name twice).
fn is_artist_line(role: u8) -> bool {
    matches!(role, 1..=3)
}

/// The artist column rendered as per-credit navigable links (`artist_link`), with the
/// join phrase (`" feat. "`, `", "`, ...) between names. An empty mid-list join falls
/// back to `", "` so two names can never run together. Used for a multi-performer
/// track; a single-artist track uses a single `artist_link` cell.
fn artist_links(credits: &[&ArtistCredit], p: &Palette) -> El {
    let mut r = row()
        .key("track-artist-links")
        .center_y()
        .grow(1.0)
        .min_w(0.0);
    let last = credits.len().saturating_sub(1);
    for (i, c) in credits.iter().enumerate() {
        r = r.child(artist_link(&c.name, p));
        if i < last {
            let phrase = if c.join_phrase.is_empty() {
                ", "
            } else {
                c.join_phrase.as_ref()
            };
            r = r.child(
                text(phrase.to_string())
                    .font(type_::ITEM)
                    .color(p.text_secondary),
            );
        }
    }
    r
}

/// The track row's real build (a `memo` MISS): see [`track_row`] for the memoization and the
/// `row_key` that keys the result.
fn track_row_inner(
    s: &State,
    p: &Palette,
    t: &TrackView,
    ids: &std::rc::Rc<[u32]>,
    index: usize,
    spec: &TrackRow,
    scale: f32,
) -> El {
    note_track_row_build();
    let compact = spec.width == RowWidth::Compact;
    let playing = s.now_playing_id == Some(t.id);
    // A row hidden from its album: greyed (`fx::DISABLED` opacity) and inert (no
    // row-click play, no hover play glyph, no pointer affordance), the way Spotify
    // greys a hidden track. Its ⋯ / right-click menu still works (to offer "Show
    // in album"). Only the album detail page ever sets this (`Some(true)`).
    let dimmed = spec.album_hidden == Some(true);
    // Copied out of the borrow so the `move` menu closures can own it; carried into
    // the menu target so the menu offers the "Hide / Show in album" item.
    let album_hidden = spec.album_hidden;
    // Share the ONE play-context list by `Rc`, never a per-row `Vec` copy: a Tracks /
    // genre page's context can be the whole (up to million-entry) visible set, and every
    // built row would otherwise clone it (here and once per menu trigger). Each closure
    // holds a cheap `Rc` clone and materializes a `Vec` only when it actually plays.
    let ids = std::rc::Rc::clone(ids);
    let start = index as u32;
    let tid = t.id; // Copy out of the borrow so the button/menu closures can own it.
    // The context menu is opened from two places (row right-click + the ⋯ button), each
    // an `Fn` that may fire repeatedly, so each gets its own `Rc` handle on the list.
    let menu_ids = std::rc::Rc::clone(&ids);
    let more_ids = std::rc::Rc::clone(&ids);
    let artist_nav = t.artist.as_deref().map(str::to_string);
    let album_nav = t.album.as_deref().map(|n| crate::AlbumRef {
        key: t.album_key,
        name: n.to_string(),
        album: t.album_ref,
    });
    // A remote track has no local file, so its menu hides the "open containing folder" group.
    let rc_remote = t.remote_source.is_some();
    let more_remote = rc_remote;
    let more_artist = artist_nav.clone();
    let more_album = album_nav.clone();
    let more_anchor = format!("track-more-{tid}");
    let artist = t.artist.as_deref().unwrap_or_default().to_string();
    // Accessible name for the whole row (keyboard focus / screen readers).
    let row_label = {
        let ti = t
            .title
            .clone()
            .unwrap_or_else(|| t!("library.unknown").to_string());
        if artist.is_empty() {
            ti
        } else {
            format!("{ti}, {artist}")
        }
    };

    let title = text(
        t.title
            .clone()
            .unwrap_or_else(|| t!("library.unknown").to_string()),
    )
    .font(type_::ITEM)
    .color(if playing { p.accent } else { p.fg })
    .truncate();
    // Compact (narrow pane) drops the artist/album columns, the old app's
    // TrackList hides them below `sm`, so the artist rides under the title as a
    // subtitle instead of disappearing. Wide keeps the title a single line.
    let title_block: El = if compact && spec.show_artist && !artist.is_empty() {
        col()
            .key("track-titleblock")
            .gap(space::XXS)
            .min_w(0.0)
            .grow(1.0)
            .child(title)
            .child(artist_link(&artist, p).font(type_::CAPTION))
    } else {
        title.grow(1.0).min_w(0.0)
    };
    // Cover + title hug each other, mirroring the old app's `flex items-center`
    // title column with its `w-8 h-8 rounded-lg` (32 px) thumbnail. The pair
    // grows to fill the title column; `min_w(0)` lets the title truncate.
    let mut title_col = row()
        .key("track-title")
        .gap(space::SM)
        .center_y()
        .grow(1.0)
        .min_w(0.0);
    // The cover thumbnail rides only when the caller asks for it (Tracks, Genre); the
    // Album / Artist detail hide it since the page already shows the album / artist cover.
    if spec.show_cover {
        title_col = title_col.child(
            el().key(format!("track-cover-{}", t.id))
                .child(cover_inline(s, Some(t.id), 32.0, radius::MD, p, scale)),
        );
    }
    let title_col = title_col.child(title_block);

    // No `.key(...)` here: the `track_row` wrapper's `memo` applies `row_key` as this row's
    // key (its `track-{id}` or `playlist-row-{i}`), which would otherwise be replaced anyway.
    let mut r = row()
        .role("button")
        .label(row_label)
        .focusable(true)
        // Track hover (and keyboard focus landing inside) so the trailing ⋯ button
        // fades in, the way Spotify reveals its row "more" affordance on hover.
        .hover_group_focus()
        // Tighter inter-column gap on a phone-width pane, where every pixel the chrome
        // gives back is title legibility.
        .gap(if compact { space::SM } else { space::MD })
        .center_y()
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM);
    // A hidden row does not play, so it drops the pointer cursor and hover/press
    // washes (its ⋯ button keeps its own) and reads as inert; a normal row keeps them.
    if !dimmed {
        r = r
            .cursor(Cursor::Pointer)
            .hover(p.fg.alpha(fx::HOVER))
            .press(p.fg.alpha(fx::PRESS));
    }
    if playing {
        // The now-playing row keeps a persistent accent wash, as the old app's
        // TrackList `isCurrentTrack ? bg-accent/20`.
        r = r.fill(p.accent.alpha(0.2));
    }
    // The leading number column is dropped on a phone-width pane when the row carries a
    // cover (Tracks/Genre/Playlist): the cover thumbnail is the visual anchor there, so the
    // running index is redundant and only steals width the title needs (Spotify/Apple Music
    // likewise drop it on mobile). Album/Artist detail keep it (no cover; the per-disc number
    // is the row's identity), as does every non-compact pane.
    // The leading cell. At rest it shows the track number; on row hover it cross-fades
    // to a PLAY button (Spotify-style "swap the index for play on hover"); and the
    // now-playing row shows the accent PLAY/PAUSE state glyph. Both layers (number +
    // glyph) are ALWAYS built with stable keys and the number stays in flow to anchor
    // the 28 px cell, so the now-playing swap diffs in place (it is memo-versioned on
    // the playback state) instead of remounting, and the hover reveal is a paint-time
    // `group_opacity` on the row's hover group, NOT a rebuild, so neither path flickers.
    // The glyph is a pure visual affordance: clicking anywhere on the row already plays
    // the track or toggles pause (see `on_press`), so it is not a separate focus target.
    // Dropped only on a phone-width pane that already carries a cover (the cover is the
    // anchor there; see `track_list`), same as before.
    if !(compact && spec.show_cover) {
        let n = match spec.number {
            TrackNumber::RowIndex => index as u32 + 1,
            TrackNumber::Explicit(num) => num,
        };
        // Visible at rest, fades out on hover; hidden outright while this row plays (the
        // glyph takes over). Kept in flow (opacity, not removal) so the cell never resizes.
        // Visible at rest, fades out on hover; hidden outright while this row plays
        // (the glyph takes over). A hidden/inert row has no play glyph, so its number
        // stays fully visible and never fades.
        let number = text(format!("{n}"))
            .key(format!("track-num-{}", t.id))
            .font(type_::ITEM)
            .color(p.text_secondary)
            .align(Align::Center)
            .group_opacity(if playing && !dimmed { 0.0 } else { 1.0 }, 0.0);
        let mut lead = el()
            .key(format!("track-lead-{}", t.id))
            .w(28.0)
            .center()
            .child(number);
        // The PLAY/PAUSE glyph overlay, omitted for an inert (hidden) row, which does
        // not play on click. PAUSE in accent while this row plays (shown at rest and
        // on hover); else a PLAY button that only reveals on hover. Pinned over the
        // cell so it shares the number's box with no layout shift.
        if !dimmed {
            let glyph = if playing && s.playing {
                &icons::PAUSE
            } else {
                &icons::PLAY
            };
            let mut glyph_overlay = el()
                .key(format!("track-play-{}", t.id))
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .center()
                .child(icon(glyph, 16.0).color(if playing { p.accent } else { p.fg }));
            if !playing {
                glyph_overlay = glyph_overlay.group_opacity(0.0, 1.0);
            }
            lead = lead.child(glyph_overlay);
        }
        r = r.child(lead);
    }
    r = r.child(title_col);
    // A subtle cloud badge for a track streaming from a remote source;
    // nothing renders for a local track, the unremarked default.
    if let Some(host) = &t.remote_source {
        r = r.child(remote_badge(t.id, host, p));
    }
    // The standard layout keeps the artist and album as their own columns (each only when
    // the caller wants it); the compact layout dropped the artist above (under the title).
    if !compact && spec.show_artist {
        // A multi-credit track gets per-artist navigable links (so "A feat. B" lets you
        // reach either); the single-artist majority keeps the plain truncating text cell.
        // Only the PERFORMING credits ride the artist column (composers/producers go to
        // the credits view), so a track whose composer equals its artist shows the name
        // once, not twice. Multiple performers get per-credit links; the common single
        // artist keeps the plain `t.artist` cell.
        let performers: Vec<&ArtistCredit> = t
            .artists
            .iter()
            .filter(|c| is_artist_line(c.role))
            .collect();
        r = if performers.len() > 1 {
            r.child(artist_links(&performers, p))
        } else if artist.is_empty() {
            r.child(
                text(artist) // arch-allow: an empty artist has no page to link to
                    .font(type_::ITEM)
                    .color(p.text_secondary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
        } else {
            r.child(artist_link(&artist, p).grow(1.0).min_w(0.0))
        };
    }
    if !compact && spec.show_album {
        r = r.child(album_link(t, p).grow(1.0).min_w(0.0));
    }
    // The FORMAT badge, mirroring the old app's column order (artist/album,
    // then FORMAT, then duration). Like Integrated LUFS, it only joins on a
    // wide pane: the standard tier's artist/album/duration/DR already fill its
    // width budget (a narrower sidebar panel, e.g. the Up Next queue, can pinch
    // a `> 760` content pane back below that threshold).
    if spec.width == RowWidth::Wide
        && let Some(fmt) = &t.format
    {
        r = r.child(
            el().key(format!("format-badge-{}", t.id))
                .w(52.0)
                .child(format_badge(fmt, p)),
        );
    }
    r = r.child(
        text(fmt_dur(t.duration_secs))
            .font(type_::ITEM)
            .color(p.text_secondary)
            .w(56.0),
    );
    // Audiophile loudness columns, mirroring the duration column (right-aligned, fixed
    // width). The whole pair is behind the Appearance "loudness columns" preference
    // (`show_loudness_columns`). When shown: DR is the headline indicator (narrow,
    // color-banded) from the Standard tier up; Integrated LUFS is secondary and only
    // joins on a WIDE pane, where there is room beside artist/album without crowding
    // them. Both drop on a Compact (phone-width) pane: at that width even the narrow DR
    // cell pinches the title down to a few glyphs, so the title keeps the space. Each
    // shows "·" until the background sweep analyzes the track.
    if s.show_loudness_columns && spec.width != RowWidth::Compact {
        r = r.child(dr_cell(t, p));
        if spec.width == RowWidth::Wide {
            r = r.child(lufs_cell(t, p));
        }
    }
    let r = r
        // The Spotify-style "more" (⋯) button: the single affordance replacing the
        // old inline `+`. It is transparent at rest (`group_opacity`) and fades in
        // while the row is hovered or keyboard-focused (the row is a
        // `hover_group_focus`), then opens the SAME context menu as a right-click,
        // anchored to drop from the button. Nested in the clickable row, but Rune
        // hit-tests to the innermost target, so pressing it opens the menu without
        // also starting playback. Kept `focusable` so Tab reaches it (arriving
        // reveals it), with its label for assistive tech.
        .child(
            el().key(format!("track-more-{}", t.id))
                .role("button")
                .label(t!("track.moreOptions").to_string())
                .focusable(true)
                .group_opacity(0.0, 1.0)
                .padding(space::SNUG)
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .hover(p.fg.alpha(fx::HOVER))
                .press(p.fg.alpha(fx::PRESS))
                .child(icon(&icons::MORE_HORIZONTAL, 16.0).color(p.text_secondary))
                .on_press(move |st: &mut State| {
                    crate::views::track_menu::open_track_menu(
                        st,
                        crate::views::track_menu::TrackMenu {
                            anchor: crate::views::track_menu::MenuAnchor::Below(
                                more_anchor.clone(),
                            ),
                            target: crate::views::track_menu::MenuTarget::Track {
                                id: tid,
                                ids: std::rc::Rc::clone(&more_ids),
                                start,
                                remote: more_remote,
                                artist: more_artist.clone(),
                                album: more_album.clone(),
                                album_hidden,
                            },
                        },
                    );
                }),
        )
        // Right-click anywhere on the row opens the same menu at the click point. One menu,
        // two triggers (see [`crate::views::track_menu`]).
        .on_secondary_press(move |st: &mut State, press: PointerPress, _tx: &mut Tx| {
            crate::views::track_menu::open_track_menu(
                st,
                crate::views::track_menu::TrackMenu {
                    anchor: crate::views::track_menu::MenuAnchor::At(press.x, press.y),
                    target: crate::views::track_menu::MenuTarget::Track {
                        id: tid,
                        ids: std::rc::Rc::clone(&menu_ids),
                        start,
                        remote: rc_remote,
                        artist: artist_nav.clone(),
                        album: album_nav.clone(),
                        album_hidden,
                    },
                },
            );
        });
    // A hidden row is inert: clicking it does nothing (it is excluded from the album's
    // play context, so there is no row to start), only its menu can act on it. Every
    // other row plays on click. The whole hidden row is greyed with `fx::DISABLED`.
    if dimmed {
        return r.opacity(fx::DISABLED);
    }
    r.on_press(move |st: &mut State| {
        // Clicking the row plays that track, or toggles pause/resume when it is already the
        // one playing, so re-clicking the current row pauses rather than restarting it. An
        // open context menu dismisses itself via its `on_any_press` and does NOT consume this
        // press, so the same click both closes the menu and plays the row.
        if st.now_playing_id == Some(tid) {
            st.host.send(Command::TogglePlay);
        } else {
            // Start this list as a new context from the clicked track. `play_track_in_context`
            // resets the queue, suppresses the end-of-queue radio, and (crucially) seats the
            // EXACT clicked track even when shuffle is on, where core would otherwise treat the
            // row index as a play-order position and start the wrong track.
            st.play_track_in_context(ids.to_vec(), start);
        }
    })
}

/// Uppercase column-header labels over the Tracks table (the old app's
/// TITLE/ARTIST/ALBUM/FORMAT/DURATION row), mirroring [`track_row`]'s own
/// per-tier column layout *exactly* (same `RowWidth` gating, same per-column
/// `.w(..)`/`.grow(1.0)`), so each label sits directly over its row's cells at
/// every pane width. Purely decorative text, so it carries no role/label of
/// its own; the leading `#`, the cover-thumbnail gap and the trailing
/// ⋯ more-button gap are blank spacers sized to match their row counterpart.
pub(crate) fn track_header_row(p: &Palette, spec: &TrackRow, show_loudness: bool) -> El {
    let compact = spec.width == RowWidth::Compact;
    let label = |s: String| text(s).font(type_::CAPTION).color(p.text_secondary);

    // The title header hugs a blank spacer the width of the row's cover
    // thumbnail, same gap, so TITLE lands over the row's title text rather
    // than over its cover (only when the rows carry a cover).
    let mut title_header = row()
        .key("tracks-header-title")
        .gap(space::SM)
        .center_y()
        .grow(1.0)
        .min_w(0.0);
    if spec.show_cover {
        title_header = title_header.child(el().key("tracks-header-cover-spacer").size(32.0, 32.0));
    }
    let title_header = title_header.child(
        label(t!("library.colTitle").to_uppercase())
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    );

    let mut r = row()
        .key("tracks-header")
        // Mirror the row's compact gap + dropped number column (see `track_row`), so the
        // header labels stay aligned over their cells.
        .gap(if compact { space::SM } else { space::MD })
        .center_y()
        .px(space::MD)
        .py(space::XS);
    if !(compact && spec.show_cover) {
        r = r.child(el().key("tracks-header-index").w(28.0));
    }
    r = r.child(title_header);
    if !compact && spec.show_artist {
        r = r.child(
            label(t!("library.colArtist").to_uppercase())
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    }
    if !compact && spec.show_album {
        r = r.child(
            label(t!("library.colAlbum").to_uppercase())
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    }
    if spec.width == RowWidth::Wide {
        r = r.child(
            el().key("tracks-header-format")
                .w(52.0)
                .child(label(t!("library.colFormat").to_uppercase())),
        );
    }
    r = r.child(label(t!("library.colDuration").to_uppercase()).w(56.0));
    // Mirror the row's loudness gating exactly: DR/LUFS drop on a Compact (phone-width)
    // pane so the header's columns line up over the rows' (see `track_row`).
    if show_loudness && !compact {
        r = r.child(label(t!("library.colDr").to_uppercase()).w(44.0));
        if spec.width == RowWidth::Wide {
            r = r.child(label(t!("library.colLufs").to_uppercase()).w(64.0));
        }
    }
    // A blank spacer the same size as the row's trailing ⋯ "more" button (icon +
    // its padding), so the header's trailing edge lines up with the rows'.
    r.child(
        el().key("tracks-header-more-spacer")
            .padding(space::SNUG)
            .child(icon(&icons::MORE_HORIZONTAL, 16.0).color(p.text_secondary.alpha(0.0))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Cx, Env, Runtime};
    use soul_player_host::PlayerHandle;

    fn loud(dr: f32) -> TrackLoudness {
        TrackLoudness {
            integrated_lufs: -14.0,
            lra: 5.0,
            true_peak_dbtp: -1.0,
            plr: 8.0,
            dr,
        }
    }

    /// The DR cell drops a non-finite reading to the `·` placeholder (matching
    /// `lufs_cell`), rather than rendering `DR0` (NaN) or `DR2147483647` (inf) that
    /// `round() as i32` would produce.
    #[test]
    fn displayable_dr_drops_a_non_finite_reading() {
        assert_eq!(displayable_dr(Some(loud(12.3))), Some(12.3));
        assert_eq!(displayable_dr(Some(loud(f32::NAN))), None);
        assert_eq!(displayable_dr(Some(loud(f32::INFINITY))), None);
        assert_eq!(displayable_dr(Some(loud(f32::NEG_INFINITY))), None);
        assert_eq!(displayable_dr(None), None);
    }

    // Two representative specs rendered through a real headless `Runtime`, so the
    // config flags are asserted against the actual element tree `track_row` emits.
    // `width: Wide` is pinned so the column gating is driven by the spec, not by the
    // probe viewport's measured width.

    /// The Tracks/Genre spec: cover thumbnail, running position, artist + album columns.
    const TRACKS_SPEC: TrackRow = TrackRow {
        show_cover: true,
        number: TrackNumber::RowIndex,
        show_artist: true,
        show_album: true,
        width: RowWidth::Wide,
        album_hidden: None,
    };

    /// The Album-detail spec: no cover (the album's own art is the hero), an explicit
    /// per-disc track number, and neither artist nor album column (both constant here).
    const ALBUM_SPEC: TrackRow = TrackRow {
        show_cover: false,
        number: TrackNumber::Explicit(7),
        show_artist: false,
        show_album: false,
        width: RowWidth::Wide,
        album_hidden: Some(false),
    };

    fn probe_track() -> TrackView {
        TrackView {
            id: 1,
            title: Some("Aria".into()),
            artist: Some("Composer".into()),
            album: Some("Amp".into()),
            duration_secs: 60.0,
            ..Default::default()
        }
    }

    fn probe_tracks(s: &State, _cx: &mut Cx<State>) -> El {
        let ids: std::rc::Rc<[u32]> = std::rc::Rc::from([1u32]);
        track_row(
            s,
            &crate::theme::night(),
            &s.library[0],
            &ids,
            0,
            &TRACKS_SPEC,
            2.0,
            &format!("track-{}", s.library[0].id),
        )
    }

    fn probe_album(s: &State, _cx: &mut Cx<State>) -> El {
        let ids: std::rc::Rc<[u32]> = std::rc::Rc::from([1u32]);
        track_row(
            s,
            &crate::theme::night(),
            &s.library[0],
            &ids,
            0,
            &ALBUM_SPEC,
            2.0,
            &format!("track-{}", s.library[0].id),
        )
    }

    fn rendered(view: fn(&State, &mut Cx<State>) -> El) -> Runtime<State> {
        let mut s = State::new(PlayerHandle::offline());
        s.library = vec![probe_track()];
        let mut rt = Runtime::new(
            s,
            view,
            (1000.0, 200.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        rt
    }

    fn texts(rt: &Runtime<State>) -> Vec<String> {
        rt.elements().into_iter().filter_map(|e| e.text).collect()
    }

    /// The Tracks spec shows the cover thumbnail; the Album spec hides it (the album
    /// detail already shows the album art as its hero).
    #[test]
    fn cover_is_shown_only_when_the_spec_asks_for_it() {
        assert!(
            rendered(probe_tracks).find("track-cover-1").is_some(),
            "Tracks spec (show_cover) renders the 32px thumbnail",
        );
        assert!(
            rendered(probe_album).find("track-cover-1").is_none(),
            "Album spec (no cover) omits the thumbnail",
        );
    }

    /// `RowIndex` numbers by list position (`index + 1`); `Explicit` shows the given
    /// number (an album track's per-disc number).
    #[test]
    fn leading_number_follows_the_spec() {
        let tracks = rendered(probe_tracks);
        assert_eq!(
            tracks
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("track-num-1"))
                .and_then(|e| e.text)
                .as_deref(),
            Some("1"),
            "RowIndex numbers by position (index 0 -> 1)",
        );
        let album = rendered(probe_album);
        assert_eq!(
            album
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("track-num-1"))
                .and_then(|e| e.text)
                .as_deref(),
            Some("7"),
            "Explicit(7) shows the given track number",
        );
    }

    /// The leading cell carries BOTH layers at once: the track-number text (shown at
    /// rest) and a play/pause glyph overlay (`track-play-{id}`) that the row's hover
    /// reveals. Keeping both built with stable keys is what lets the now-playing swap
    /// and the hover reveal happen without a remount/flicker.
    #[test]
    fn leading_cell_has_number_and_play_glyph_overlay() {
        let album = rendered(probe_album);
        assert!(
            album.find("track-num-1").is_some(),
            "the track-number layer is present",
        );
        assert!(
            album.find("track-play-1").is_some(),
            "the play/pause glyph overlay is present (revealed on hover)",
        );
    }

    /// While a row is the now-playing one it shows the glyph (pause when playing), and
    /// the number layer stays built (opacity 0) so the cell keeps its size, the swap
    /// diffing in place rather than remounting.
    #[test]
    fn the_now_playing_row_shows_the_glyph_over_the_number() {
        fn view(s: &State, cx: &mut Cx<State>) -> El {
            probe_album(s, cx)
        }
        let mut s = State::new(PlayerHandle::offline());
        s.library = vec![probe_track()];
        s.now_playing_id = Some(1);
        s.playing = true;
        let mut rt = Runtime::new(
            s,
            view,
            (1000.0, 200.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        assert!(
            rt.find("track-play-1").is_some(),
            "the now-playing row shows the play/pause glyph",
        );
        assert!(
            rt.find("track-num-1").is_some(),
            "the number layer stays built to anchor the cell size",
        );
    }

    /// The artist and album columns render only when the spec enables them. The Tracks
    /// spec shows both; the Album spec folds both away.
    #[test]
    fn artist_and_album_columns_follow_the_spec() {
        let tracks = texts(&rendered(probe_tracks));
        assert!(
            tracks.iter().any(|t| t == "Composer"),
            "Tracks spec shows the artist column",
        );
        assert!(
            tracks.iter().any(|t| t == "Amp"),
            "Tracks spec shows the album column",
        );
        let album = texts(&rendered(probe_album));
        assert!(
            !album.iter().any(|t| t == "Composer"),
            "Album spec hides the artist column",
        );
        assert!(
            !album.iter().any(|t| t == "Amp"),
            "Album spec hides the album column",
        );
    }

    /// A track carrying more than one credit renders each credited name as its own
    /// navigable button (so "Alice feat. Bob" lets you reach either artist), with the
    /// join phrase between them; a single-artist row keeps its one plain cell.
    #[test]
    fn a_multi_artist_row_links_each_credit() {
        fn multi(s: &State, _cx: &mut Cx<State>) -> El {
            let ids: std::rc::Rc<[u32]> = std::rc::Rc::from([1u32]);
            track_row(
                s,
                &crate::theme::night(),
                &s.library[0],
                &ids,
                0,
                &TRACKS_SPEC,
                2.0,
                "track-1",
            )
        }
        let mut t = probe_track();
        t.artist = Some("Alice".into());
        t.artists = vec![
            ArtistCredit {
                name: "Alice".into(),
                join_phrase: " feat. ".into(),
                role: 1,
                entity_key: "".into(),
            },
            ArtistCredit {
                name: "Bob".into(),
                join_phrase: "".into(),
                role: 2,
                entity_key: "".into(),
            },
        ];
        let mut s = State::new(PlayerHandle::offline());
        s.library = vec![t];
        let mut rt = Runtime::new(
            s,
            multi,
            (1000.0, 200.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        let labels = texts(&rt);
        assert!(labels.iter().any(|x| x == "Alice"), "primary credit shown");
        assert!(labels.iter().any(|x| x == "Bob"), "featured credit shown");
        assert!(
            labels.iter().any(|x| x == " feat. "),
            "join phrase rendered between credits"
        );
        let nav_buttons = rt
            .elements()
            .into_iter()
            .filter(|e| matches!(e.label.as_deref(), Some("Alice") | Some("Bob")))
            .count();
        assert!(
            nav_buttons >= 2,
            "each credited name is its own navigable button"
        );
    }

    /// Clicking a track row's artist name navigates to that artist's page (the link is
    /// found by its id = the artist name, then pressed). Covers every list that shares
    /// this row: Tracks, Album, Genre, Playlist.
    #[test]
    fn clicking_a_track_row_artist_opens_that_artist() {
        fn view(s: &State, _cx: &mut Cx<State>) -> El {
            let ids: std::rc::Rc<[u32]> = std::rc::Rc::from([1u32]);
            track_row(
                s,
                &crate::theme::night(),
                &s.library[0],
                &ids,
                0,
                &TRACKS_SPEC,
                2.0,
                "track-1",
            )
        }
        let mut t = probe_track();
        t.artist = Some("Zephyr Quartet".into()); // a distinctive, findable name
        t.artists = Vec::new(); // single-artist path
        let mut s = State::new(PlayerHandle::offline());
        s.library = vec![t];
        let mut rt = Runtime::new(
            s,
            view,
            (1000.0, 200.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        assert!(
            rt.state.route != crate::Route::Artist,
            "not on the artist page yet"
        );
        let (x, y) = rt
            .find("Zephyr Quartet")
            .expect("the artist name is a findable link");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert!(
            rt.state.route == crate::Route::Artist,
            "clicking the artist name navigates to the artist page"
        );
        assert_eq!(
            rt.state.open_artist.as_deref(),
            Some("Zephyr Quartet"),
            "and opens the clicked artist",
        );
    }

    /// Clicking a track row's album name navigates to that album's page (the link is found
    /// by its id = the album name, then pressed). Covers every list with an album column:
    /// Tracks, Genre, and an artist's Top Songs.
    #[test]
    fn clicking_a_track_row_album_opens_that_album() {
        fn view(s: &State, _cx: &mut Cx<State>) -> El {
            let ids: std::rc::Rc<[u32]> = std::rc::Rc::from([1u32]);
            track_row(
                s,
                &crate::theme::night(),
                &s.library[0],
                &ids,
                0,
                &TRACKS_SPEC,
                2.0,
                "track-1",
            )
        }
        let mut t = probe_track();
        t.album = Some("Album Two".into()); // a distinctive, findable name
        let mut s = State::new(PlayerHandle::offline());
        s.library = vec![t];
        let mut rt = Runtime::new(
            s,
            view,
            (1000.0, 200.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        assert!(
            rt.state.route != crate::Route::Album,
            "not on the album page yet"
        );
        let (x, y) = rt
            .find("Album Two")
            .expect("the album name is a findable link");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert!(
            rt.state.route == crate::Route::Album,
            "clicking the album name navigates to the album page"
        );
        assert_eq!(
            rt.state.open_album.as_ref().map(|r| r.name.as_str()),
            Some("Album Two"),
            "and opens the clicked album",
        );
    }

    /// The Tracks row carries the ⋯ "more" button (and no longer the inline `+`): the
    /// single trigger that opens the shared context menu on click.
    #[test]
    fn row_shows_the_more_button_not_the_plus() {
        let rt = rendered(probe_tracks);
        assert!(
            rt.find("track-more-1").is_some(),
            "the ⋯ more-options button is present",
        );
        assert!(
            rt.find("enqueue-1").is_none(),
            "the old inline + button is gone",
        );
        assert_eq!(
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("track-more-1"))
                .and_then(|e| e.label)
                .as_deref(),
            Some("More options"),
            "the ⋯ button is labelled for assistive tech",
        );
    }
}
