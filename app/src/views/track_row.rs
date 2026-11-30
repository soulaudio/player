//! The **one** track-row component. A single configurable row (and its matching
//! header) is reused by the Tracks list, the Genre detail, and the Album / Artist
//! detail pages, so every track list looks and behaves identically. Callers vary it
//! through a [`TrackRow`] spec (cover thumbnail vs a leading number, which columns
//! show); the Spotify-style hover "more" (⋯) button and the row's right-click both
//! open ONE shared context menu. An arch test (`track_rows_only_use_the_shared_component`)
//! forbids any other file from re-implementing a track row.
#![forbid(unsafe_code)]

use rune::{
    Align, Cursor, Cx, El, PointerPress, PopupItem, PopupMenu, Tx, col, el, icon, row, text,
};
use soul_player_host::{Command, TrackLoudness, TrackView};

use crate::State;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::icons;
use crate::views::library::{fmt_dur, format_badge};
use crate::views::player::{cover, remote_badge};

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

/// The per-track context menu, shared by the row's right-click and the ⋯ "more"
/// button so BOTH triggers show exactly the same actions (as Spotify's row does:
/// one menu, several ways to open it). "Go to artist" / "Go to album" appear only
/// when the track carries that metadata. "Add to playlist" is a native menu ITEM
/// opening the themed `views::add_to_playlist` overlay (not a `PopupMenu::picker`,
/// which the arch test bans only for selection dropdowns).
fn track_menu(has_artist: bool, has_album: bool) -> PopupMenu {
    let mut m = PopupMenu::new()
        .item(PopupItem::new("play", t!("player.play").to_string()))
        .item(PopupItem::new(
            "play-next",
            t!("library.playNext").to_string(),
        ))
        .item(PopupItem::new(
            "enqueue",
            t!("library.addToQueue").to_string(),
        ));
    if has_artist {
        m = m.item(PopupItem::new(
            "go-to-artist",
            t!("track.goToArtist").to_string(),
        ));
    }
    if has_album {
        m = m.item(PopupItem::new(
            "go-to-album",
            t!("track.goToAlbum").to_string(),
        ));
    }
    m.item(PopupItem::new(
        "add-to-playlist",
        t!("playlists.addTo").to_string(),
    ))
}

/// The pick handler shared by the row's right-click and the ⋯ button: dispatches the
/// chosen [`track_menu`] item. `play_ids`/`start` drive Play (the visible context);
/// `tid` the single-track actions; `artist`/`album` the navigation items. `FnOnce`
/// since each opened menu resolves once; the callers clone the captured data per open.
fn track_pick(
    tid: u32,
    play_ids: Vec<u32>,
    start: u32,
    artist: Option<String>,
    album: Option<crate::AlbumRef>,
) -> impl FnOnce(&mut State, Option<&str>, &mut Tx) {
    move |st: &mut State, picked, _tx: &mut Tx| match picked {
        Some("play") => st.host.send(Command::PlayContext {
            ids: play_ids,
            start,
        }),
        Some("play-next") => st.host.send(Command::PlayNext(tid)),
        Some("enqueue") => st.host.send(Command::Enqueue(tid)),
        Some("go-to-artist") => {
            if let Some(a) = artist {
                crate::navigate_to(st, crate::Route::Artist, None, Some(a), None, None);
            }
        }
        Some("go-to-album") => {
            if let Some(a) = album {
                crate::navigate_to(st, crate::Route::Album, Some(a), None, None, None);
            }
        }
        Some("add-to-playlist") => crate::open_add_to_playlist(st, tid),
        _ => {}
    }
}

/// One track row. `ids` is the id list of the *currently visible* (possibly
/// filtered) tracks, so playing starts a context over exactly what's on screen;
/// `index` is the row's position within it.
pub(crate) fn track_row(
    s: &State,
    p: &Palette,
    t: &TrackView,
    ids: &std::rc::Rc<[u32]>,
    index: usize,
    spec: &TrackRow,
    scale: f32,
) -> El {
    let compact = spec.width == RowWidth::Compact;
    let playing = s.now_playing_id == Some(t.id);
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
    });
    let has_artist = artist_nav.is_some();
    let has_album = album_nav.is_some();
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
            .child(
                text(artist.clone())
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .truncate(),
            )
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
        title_col = title_col.child(el().key(format!("track-cover-{}", t.id)).child(cover(
            s,
            Some(t.id),
            32.0,
            radius::MD,
            p,
            scale,
        )));
    }
    let title_col = title_col.child(title_block);

    let mut r = row()
        .key(format!("track-{}", t.id))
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
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS));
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
    if !(compact && spec.show_cover) {
        r = r.child(
            // The now-playing row shows a play/pause state glyph in the accent
            // colour (pause while playing, click the row to pause; play when paused);
            // other rows show their track number. The old app's TrackList swaps
            // the index for a play/pause button on the current/hovered row.
            if playing {
                text(if s.playing { "⏸" } else { "▶" }).color(p.accent)
            } else {
                let n = match spec.number {
                    TrackNumber::RowIndex => index as u32 + 1,
                    TrackNumber::Explicit(n) => n,
                };
                text(format!("{n}")).color(p.text_secondary)
            }
            .key(format!("track-num-{}", t.id))
            .font(type_::ITEM)
            .align(Align::Center)
            .w(28.0),
        );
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
        r = r.child(
            text(artist)
                .font(type_::ITEM)
                .color(p.text_secondary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    }
    if !compact && spec.show_album {
        r = r.child(
            text(t.album.as_deref().unwrap_or_default())
                .font(type_::ITEM)
                .color(p.text_secondary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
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
    r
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
                .on_press_tx(move |_st: &mut State, tx: &mut Tx| {
                    tx.popup_menu(
                        track_menu(has_artist, has_album),
                        more_anchor.clone(),
                        track_pick(
                            tid,
                            more_ids.to_vec(),
                            start,
                            more_artist.clone(),
                            more_album.clone(),
                        ),
                    );
                }),
        )
        // Right-click anywhere on the row opens the same menu, anchored at the click
        // point. One menu, two triggers (see [`track_menu`]).
        .on_secondary_press(move |_st: &mut State, press: PointerPress, tx: &mut Tx| {
            tx.popup_menu(
                track_menu(has_artist, has_album),
                press,
                track_pick(
                    tid,
                    menu_ids.to_vec(),
                    start,
                    artist_nav.clone(),
                    album_nav.clone(),
                ),
            );
        })
        .on_press(move |st: &mut State| {
            // Clicking the row plays that track, or toggles pause/resume when it is
            // already the one playing, so re-clicking the current row pauses rather
            // than restarting it.
            let cmd = if st.now_playing_id == Some(tid) {
                Command::TogglePlay
            } else {
                Command::PlayContext {
                    ids: ids.to_vec(),
                    start,
                }
            };
            st.host.send(cmd);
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
    };

    /// The Album-detail spec: no cover (the album's own art is the hero), an explicit
    /// per-disc track number, and neither artist nor album column (both constant here).
    const ALBUM_SPEC: TrackRow = TrackRow {
        show_cover: false,
        number: TrackNumber::Explicit(7),
        show_artist: false,
        show_album: false,
        width: RowWidth::Wide,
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
            &crate::theme::palette(true),
            &s.library[0],
            &ids,
            0,
            &TRACKS_SPEC,
            2.0,
        )
    }

    fn probe_album(s: &State, _cx: &mut Cx<State>) -> El {
        let ids: std::rc::Rc<[u32]> = std::rc::Rc::from([1u32]);
        track_row(
            s,
            &crate::theme::palette(true),
            &s.library[0],
            &ids,
            0,
            &ALBUM_SPEC,
            2.0,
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

    /// `track_menu` shows Go-to-artist / Go-to-album only when the track carries that
    /// metadata; the core actions (play/next/queue/playlist) are always present.
    #[test]
    fn track_menu_shows_navigation_only_with_metadata() {
        let full = track_menu(true, true);
        for id in ["play", "play-next", "enqueue", "add-to-playlist"] {
            assert!(full.find(id).is_some(), "core action {id} is present");
        }
        assert!(full.find("go-to-artist").is_some());
        assert!(full.find("go-to-album").is_some());

        let bare = track_menu(false, false);
        assert!(
            bare.find("go-to-artist").is_none(),
            "no artist -> no go-to-artist item",
        );
        assert!(
            bare.find("go-to-album").is_none(),
            "no album -> no go-to-album item",
        );
        assert!(bare.find("play").is_some(), "core actions remain");
    }

    fn blank_view(_s: &State, _cx: &mut Cx<State>) -> El {
        el().key("root")
    }

    /// The shared pick handler (used by both the right-click and the ⋯ button) fires the
    /// right action: Play sends a `PlayContext` over the visible ids; Go-to-artist /
    /// Go-to-album navigate to the matching detail page.
    #[test]
    fn track_pick_plays_and_navigates() {
        let mut rt = Runtime::new(
            State::new(PlayerHandle::recording()),
            blank_view,
            (800.0, 200.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );

        rt.update(|st: &mut State, tx: &mut Tx| {
            track_pick(1, vec![1, 2, 3], 0, Some("Composer".into()), None)(st, Some("play"), tx)
        });
        assert_eq!(
            rt.state.host.recorded_commands().last(),
            Some(&Command::PlayContext {
                ids: vec![1, 2, 3],
                start: 0,
            }),
            "Play starts a context over the visible ids",
        );

        rt.update(|st: &mut State, tx: &mut Tx| {
            track_pick(1, vec![1], 0, Some("Composer".into()), None)(st, Some("go-to-artist"), tx)
        });
        assert!(matches!(rt.state.route, crate::Route::Artist));
        assert_eq!(rt.state.open_artist.as_deref(), Some("Composer"));

        rt.update(|st: &mut State, tx: &mut Tx| {
            track_pick(1, vec![1], 0, None, Some(crate::AlbumRef::by_name("Amp")))(
                st,
                Some("go-to-album"),
                tx,
            )
        });
        assert!(matches!(rt.state.route, crate::Route::Album));
        assert_eq!(
            rt.state.open_album.as_ref().map(|a| a.name.as_str()),
            Some("Amp"),
        );
    }
}
