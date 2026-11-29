//! A playlist's detail page: the shared detail hero (cover/icon, name, "{n}
//! tracks · {duration}", Play All, rename, delete) over its track list.
//! Reuses `detail_hero`/`play_all_pill` (see `views::detail_page`) and the one
//! shared `views::track_row` (re-keyed per entry) for every entry whose durable
//! locator still resolves against the live library; an entry whose track has
//! moved, been deleted, or whose source went offline renders greyed from the
//! captured `PlaylistEntry::snapshot` instead, with no play affordance.
//! Mirrors `genres::genre_detail` for the detail-page shape.
#![forbid(unsafe_code)]

use std::borrow::Cow;

use rune::{
    Color, Cursor, Drag, El, FileDialogOptions, GrowthSpec, Icon, Phase, Picked, ScrollSpec, Tx,
    col, el, icon, row, text, text_input,
};
#[cfg(test)]
use soul_player_host::TrackLocator;

use crate::State;
use crate::playlists::{Playlist, PlaylistEntry, PlaylistId};
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::albums::fmt_total_dur;
use crate::views::detail_page::{HeroArt, detail_hero, enqueue_all_button, play_all_pill};
use crate::views::icons;
use crate::views::track_row::{RowWidth, TrackNumber, TrackRow, track_row};

/// A row control's square hit box (remove/up/down/rename/delete icons).
/// Mirrors `views::settings::profile_icon_btn`'s 28 pt box.
const CTRL_BTN: f32 = 28.0;
/// The icon glyph drawn inside a [`CTRL_BTN`] box.
const CTRL_ICON: f32 = 16.0;

/// Estimated playlist-row height (points) for the virtualized list: unvisited rows
/// use this until measured, seeding the scrollbar + mounted-window math on a long
/// playlist. A playlist row carries inline reorder controls, so it sits a touch
/// taller than a plain detail row.
const PLAYLIST_ROW_EST_H: f32 = 44.0;

/// Seed the rename buffer from playlist `id`'s current name, focus it with
/// everything selected (typing replaces), and open the inline editor. Mirrors
/// `start_dsp_rename`.
fn start_playlist_rename(s: &mut State, id: PlaylistId) {
    let current = s
        .playlists
        .get(id)
        .map(|pl| pl.name.clone())
        .unwrap_or_default();
    s.playlist_rename_buf = rune::TextEdit::new(current);
    s.playlist_rename_buf.focused = true;
    s.playlist_rename_buf.anchor = 0; // select-all: caret at end, anchor at start
    s.playlist_renaming = Some(id);
}

/// Commit the open rename: a blank/whitespace-only buffer is a no-op (the
/// playlist keeps its current name) rather than clearing it. Closes the
/// editor either way.
fn commit_playlist_rename(s: &mut State) {
    let Some(id) = s.playlist_renaming.take() else {
        return;
    };
    let name = s.playlist_rename_buf.text.trim().to_string();
    if !name.is_empty() {
        s.playlists.rename(id, &name);
    }
    s.playlist_rename_buf = rune::TextEdit::new("");
}

/// Close the rename editor without writing anything.
fn cancel_playlist_rename(s: &mut State) {
    s.playlist_renaming = None;
    s.playlist_rename_buf = rune::TextEdit::new("");
}

/// Open the delete-confirm step for playlist `id` (the Rename/Delete icons
/// are replaced by "Delete this playlist?" plus Delete/Cancel): a single
/// stray click on the Delete icon never deletes anything by itself.
fn request_playlist_delete(s: &mut State, id: PlaylistId) {
    s.playlist_delete_confirm = Some(id);
}

/// The confirm step's Delete action: delete the playlist and return to the
/// Playlists list (there is nothing left here to show).
fn confirm_playlist_delete(s: &mut State) {
    let Some(id) = s.playlist_delete_confirm.take() else {
        return;
    };
    s.playlists.delete(id);
    crate::go_back(s);
}

/// The confirm step's Cancel action: close it, deleting nothing.
fn cancel_playlist_delete(s: &mut State) {
    s.playlist_delete_confirm = None;
}

/// The tint a control's icon/glyph draws in: full `text_secondary` when
/// enabled, dimmed when not (the up/down boundary case).
fn ctrl_tint(p: &Palette, enabled: bool) -> Color {
    if enabled {
        p.text_secondary
    } else {
        p.text_secondary.alpha(0.35)
    }
}

/// A small icon-or-glyph control button: a [`CTRL_BTN`] box around `content`,
/// dimmed and inert (no role/focus/press) when `enabled` is false. Generalized
/// over `content` so both `Icon` glyphs (rename/delete/remove, which have a
/// dedicated `Icon`) and text glyphs (the up/down arrows, which don't) share
/// one implementation. Mirrors `views::settings::profile_icon_btn`.
fn ctrl_btn(
    key: String,
    label: String,
    enabled: bool,
    p: &Palette,
    content: El,
    on: impl Fn(&mut State) + 'static,
) -> El {
    let btn = el()
        .key(key)
        .role("button")
        .label(label)
        .focusable(enabled)
        .size(CTRL_BTN, CTRL_BTN)
        .center()
        .radius(radius::SM)
        .child(content);
    if enabled {
        btn.cursor(Cursor::Pointer)
            .hover(p.fg.alpha(fx::HOVER))
            .press(p.fg.alpha(fx::PRESS))
            .on_press(move |st: &mut State| on(st))
    } else {
        btn
    }
}

/// An icon-glyph control (remove/rename/delete/confirm/cancel): shorthand
/// over [`ctrl_btn`] for the common case of an `Icon` content.
fn icon_ctrl(
    key: String,
    glyph: &'static Icon,
    label: String,
    enabled: bool,
    p: &Palette,
    on: impl Fn(&mut State) + 'static,
) -> El {
    let tint = ctrl_tint(p, enabled);
    ctrl_btn(
        key,
        label,
        enabled,
        p,
        icon(glyph, CTRL_ICON).color(tint),
        on,
    )
}

/// Like [`icon_ctrl`], but routed through [`Tx`] rather than a plain
/// `&mut State` closure: the one control here that needs it ("Set cover",
/// which opens a file dialog). Always enabled; unlike `icon_ctrl`, there's no
/// disabled case to represent.
fn icon_ctrl_tx(
    key: String,
    glyph: &'static Icon,
    label: String,
    p: &Palette,
    on: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .size(CTRL_BTN, CTRL_BTN)
        .center()
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .child(icon(glyph, CTRL_ICON).color(p.text_secondary))
        .on_press_tx(move |st: &mut State, tx: &mut Tx| on(st, tx))
}

/// The "Set cover" control: opens an image-file dialog (jpg/jpeg/png/webp/gif)
/// and, if the user picks one, applies it as playlist `id`'s custom cover via
/// `PlaylistStore::set_custom_cover`. A set cover always wins over the
/// cover-track/icon fallback (see `page`'s `art` match), so from here on the
/// hero shows exactly what was picked.
fn set_cover_control(p: &Palette, id: PlaylistId) -> El {
    icon_ctrl_tx(
        "playlist-set-cover".to_string(),
        &icons::UPLOAD,
        t!("playlists.setCover").to_string(),
        p,
        move |_s: &mut State, tx: &mut Tx| {
            tx.open_file(
                FileDialogOptions {
                    title: t!("playlists.setCoverDialog").to_string(),
                    ..Default::default()
                }
                .filter(
                    "Images (*.jpg, *.jpeg, *.png, *.webp, *.gif)",
                    &["jpg", "jpeg", "png", "webp", "gif"],
                ),
                move |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        // A replaced cover overwrites `cover.<ext>` in place
                        // when the extension is unchanged, so the media cache's
                        // path-keyed memo (`media::MediaCache`) must be dropped
                        // for both the old and new path, otherwise the hero and
                        // the Playlists-list thumbnail keep showing the stale
                        // decode until restart.
                        let old = s.playlists.custom_cover_path(id);
                        if s.playlists.set_custom_cover(id, &path) {
                            if let Some(old) = old {
                                s.media.forget_path(&old);
                            }
                            if let Some(new) = s.playlists.custom_cover_path(id) {
                                s.media.forget_path(&new);
                            }
                        }
                    }
                },
            );
        },
    )
}

/// The "Remove cover" control: clears playlist `id`'s custom cover, falling
/// the hero back to its cover-track/icon default. Only rendered when a
/// custom cover is actually set (see `hero_actions`); there is nothing to
/// remove otherwise.
fn remove_cover_control(p: &Palette, id: PlaylistId) -> El {
    icon_ctrl(
        "playlist-remove-cover".to_string(),
        &icons::X,
        t!("playlists.removeCover").to_string(),
        true,
        p,
        move |st: &mut State| {
            let old = st.playlists.custom_cover_path(id);
            st.playlists.clear_custom_cover(id);
            if let Some(old) = old {
                st.media.forget_path(&old);
            }
        },
    )
}

/// The hero's action row: Play All (omitted entirely when nothing in the
/// playlist is playable, so a Play All click can never fire an empty
/// `PlayContext`), then either the Rename/Delete icon pair (itself preceded
/// by Set cover, plus Remove cover once one is set), an open inline rename
/// field, or an open delete-confirm prompt, per
/// `State::playlist_renaming`/`playlist_delete_confirm` for this playlist.
fn hero_actions(s: &State, p: &Palette, id: PlaylistId, play_ids: Vec<u32>) -> El {
    // Wrap the (up to 7) controls onto a second line on a narrow pane instead of
    // overflowing; on a wide pane they fit one line and never wrap.
    let mut r = row()
        .key("playlist-actions")
        .flex_wrap()
        .gap(space::SM)
        .center_y();
    if !play_ids.is_empty() {
        r = r
            .child(
                play_all_pill("playlist-play-all", play_ids.clone(), p)
                    .label(t!("playlists.playAll").to_string()),
            )
            .child(enqueue_all_button("detail-enqueue-all", play_ids, p));
    }

    if s.playlist_renaming == Some(id) {
        r = r
            .child(
                text_input(&s.playlist_rename_buf, type_::ITEM)
                    .key("playlist-rename-input")
                    .label(t!("playlists.rename").to_string())
                    .single_line()
                    .px(space::SM)
                    .py(space::XS)
                    .radius(radius::SM)
                    .fill(p.muted)
                    .color(p.fg)
                    .on_edit(|st: &mut State| &mut st.playlist_rename_buf)
                    .on_submit(|st: &mut State, _tx| commit_playlist_rename(st)),
            )
            .child(icon_ctrl(
                "playlist-rename-confirm".to_string(),
                &icons::CHECK,
                t!("settings.confirm").to_string(),
                true,
                p,
                commit_playlist_rename,
            ))
            .child(icon_ctrl(
                "playlist-rename-cancel".to_string(),
                &icons::X,
                t!("settings.cancel").to_string(),
                true,
                p,
                cancel_playlist_rename,
            ));
    } else if s.playlist_delete_confirm == Some(id) {
        r = r
            .child(
                text(t!("playlists.deleteConfirm").to_string())
                    .font(type_::ITEM)
                    .color(p.text_secondary),
            )
            .child(icon_ctrl(
                "playlist-delete-confirm".to_string(),
                &icons::TRASH,
                t!("playlists.delete").to_string(),
                true,
                p,
                confirm_playlist_delete,
            ))
            .child(icon_ctrl(
                "playlist-delete-cancel".to_string(),
                &icons::X,
                t!("settings.cancel").to_string(),
                true,
                p,
                cancel_playlist_delete,
            ));
    } else {
        r = r.child(set_cover_control(p, id));
        if s.playlists.custom_cover_path(id).is_some() {
            r = r.child(remove_cover_control(p, id));
        }
        r = r
            .child(el().w(1.0).h(16.0).radius(radius::FULL).fill(p.border))
            .child(icon_ctrl(
                "playlist-rename".to_string(),
                &icons::PENCIL,
                t!("playlists.rename").to_string(),
                true,
                p,
                move |st: &mut State| start_playlist_rename(st, id),
            ))
            .child(icon_ctrl(
                "playlist-delete".to_string(),
                &icons::TRASH,
                t!("playlists.delete").to_string(),
                true,
                p,
                move |st: &mut State| request_playlist_delete(st, id),
            ));
    }
    r
}

/// A playlist row whose locator no longer resolves: greyed out, built from
/// the entry's captured `snapshot` rather than a live `TrackView`, with no
/// play affordance (no role/focus/press: there's nothing to play). Keyed
/// the same as a resolving row, so a caller doesn't need to know which kind
/// a given index is.
fn unavailable_row(p: &Palette, i: usize, entry: &PlaylistEntry) -> El {
    let dim = p.text_secondary.alpha(0.5);
    row()
        .key(format!("playlist-row-{i}"))
        .grow(1.0)
        .min_w(0.0)
        .gap(space::MD)
        .px(space::MD)
        .py(space::SM)
        .center_y()
        .child(
            text(format!("{}", i + 1))
                .font(type_::ITEM)
                .color(dim)
                .w(28.0),
        )
        .child(
            col()
                .gap(space::XXS)
                .min_w(0.0)
                .grow(1.0)
                .child(
                    text(entry.snapshot.title.clone())
                        .font(type_::ITEM)
                        .color(dim)
                        .truncate(),
                )
                .child(
                    text(t!("playlists.unavailable").to_string())
                        .font(type_::CAPTION)
                        .color(dim),
                ),
        )
}

/// One playlist entry: the shared track row (reused, re-keyed to
/// `playlist-row-{i}`) when its locator still resolves, else [`unavailable_row`]
/// built from the captured snapshot. Either way, three sibling controls sit
/// beside it: move up/down (disabled at the respective end of the list) and
/// remove, which act on the entry's position regardless of availability,
/// since cleaning up a playlist shouldn't require the track to still exist.
#[allow(clippy::too_many_arguments)]
fn entry_row(
    s: &State,
    p: &Palette,
    id: PlaylistId,
    i: usize,
    last: usize,
    entry: &PlaylistEntry,
    resolved: Option<u32>,
    play_ids: &std::rc::Rc<[u32]>,
    play_index: Option<usize>,
    scale: f32,
) -> El {
    let track_el = resolved
        .and_then(|tid| s.track(tid))
        .map(|t| {
            // The shared track row, re-keyed to `playlist-row-{i}`: its own `track-{id}`
            // key would collide for a track added to the playlist twice, so the entry's
            // position owns the key (the inner cells sit under this unique parent, so
            // their id-based keys never collide as siblings). Lean config: no cover (the
            // playlist hero carries art), no artist/album columns (the reorder controls
            // would overflow them at narrow widths), numbered by position.
            track_row(
                s,
                p,
                t,
                play_ids,
                play_index.unwrap_or(0),
                &TrackRow {
                    show_cover: false,
                    number: TrackNumber::RowIndex,
                    show_artist: false,
                    show_album: false,
                    width: RowWidth::Standard,
                },
                scale,
            )
            .key(format!("playlist-row-{i}"))
            .grow(1.0)
        })
        .unwrap_or_else(|| unavailable_row(p, i, entry));

    let up_enabled = i > 0;
    let down_enabled = i < last;
    row()
        .key(format!("playlist-entry-{i}"))
        .gap(space::XS)
        .center_y()
        .child(grip_handle(i, id, p))
        .child(track_el)
        .child(ctrl_btn(
            format!("playlist-up-{i}"),
            t!("playlists.moveUp").to_string(),
            up_enabled,
            p,
            text("\u{2191}")
                .color(ctrl_tint(p, up_enabled))
                .font(type_::ITEM),
            move |st: &mut State| st.playlists.move_entry(id, i, i - 1),
        ))
        .child(ctrl_btn(
            format!("playlist-down-{i}"),
            t!("playlists.moveDown").to_string(),
            down_enabled,
            p,
            text("\u{2193}")
                .color(ctrl_tint(p, down_enabled))
                .font(type_::ITEM),
            move |st: &mut State| st.playlists.move_entry(id, i, i + 1),
        ))
        .child(icon_ctrl(
            format!("playlist-remove-{i}"),
            &icons::TRASH,
            t!("playlists.removeTrack").to_string(),
            true,
            p,
            move |st: &mut State| st.playlists.remove_entry(id, i),
        ))
}

/// The drag-reorder grip at the left of an entry row. Dragging it moves the
/// entry, committing `move_entry` on release. Rows vary in height (an
/// unavailable row differs from a track row), so the drop target snaps to
/// whichever entry the pointer is over via `Tx::element_at_in` (exact
/// regardless of row height), mirroring the Settings DSP-card reorder. The
/// up/down buttons remain as a keyboard-reachable fallback.
fn grip_handle(i: usize, id: PlaylistId, p: &Palette) -> El {
    el().key(format!("playlist-grip-{i}"))
        .role("button")
        .label(t!("playlists.reorder").to_string())
        .size(space::LG, space::XL)
        .center()
        .cursor(Cursor::Pointer)
        .child(icon(&icons::GRIP, 12.0).color(p.text_secondary.alpha(0.6)))
        .on_drag(
            move |st: &mut State, d: &mut Drag, tx: &mut Tx| match d.phase {
                Phase::Down => st.playlist_drag = Some((i, i)),
                Phase::Move => {
                    let [px, py] = d.window_point();
                    tx.element_at_in("playlist-tracks", px, py, |st: &mut State, picked, _tx| {
                        let Some((from, cur)) = st.playlist_drag else {
                            return;
                        };
                        // Snap to the entry under the pointer; keep the current
                        // target when off the rows (gaps/edges).
                        let to = picked
                            .as_ref()
                            .and_then(playlist_entry_index_from_pick)
                            .unwrap_or(cur);
                        st.playlist_drag = Some((from, to));
                    });
                }
                Phase::Up => {
                    if let Some((from, to)) = st.playlist_drag.take() {
                        // Escape mid-drag (or any cancelled gesture) must ABORT the
                        // reorder, not commit it, the move persists to disk. Mirrors the
                        // slider's `d.cancelled()` check.
                        if !d.cancelled() {
                            st.playlists.move_entry(id, from, to);
                        }
                    }
                }
            },
        )
}

/// Recover the entry index from an `element_at_in` pick by finding the
/// `playlist-entry-{i}` segment in the picked element's key path.
fn playlist_entry_index_from_pick(picked: &Picked) -> Option<usize> {
    picked.path().split('/').find_map(|seg| {
        seg.strip_prefix("playlist-entry-")
            .and_then(|n| n.parse::<usize>().ok())
    })
}

/// The fallback body when no playlist is open, or the open id has vanished
/// (e.g. deleted from elsewhere): an empty placeholder (the way back now lives
/// in the shared titlebar).
fn missing_playlist() -> El {
    col()
        .key("playlist-detail")
        .grow(1.0)
        .min_h(0.0)
        .padding(space::PANE)
}

/// A playlist's detail page: a back link, the shared hero (cover/icon,
/// "PLAYLIST" eyebrow, name, "{n} tracks · {duration}", Play All, rename,
/// delete), then its track list. The playlist is `State::open_playlist`,
/// looked up in `State::playlists`; its entries' durable locators are
/// resolved against the live library ONCE per render via
/// `host.resolve_locators`.
/// Placeholder entry rows shown while a playlist's resolution builds off the UI thread
/// (F-P1). Same `playlist-tracks` key, `playlist-entry-{i}` row keys, and row stride as
/// the real virtualized list, so the scroll viewport and height are identical across the
/// swap; each row is a muted cover + title bar (no data, no cover request).
fn playlist_skeleton_rows(p: &Palette, count: usize) -> El {
    let fill = p.muted;
    col()
        .key("playlist-tracks")
        .role("list")
        .gap(space::XXS)
        .growth(GrowthSpec::default())
        .virtual_rows(
            count,
            PLAYLIST_ROW_EST_H,
            move |_s: &State, i: usize| Cow::Owned(format!("playlist-entry-{i}")),
            move |_s: &State, i: usize| {
                row()
                    .key(format!("playlist-entry-{i}"))
                    .center_y()
                    .gap(space::MD)
                    .py(space::SM)
                    .child(
                        el().key("skeleton-cover")
                            .size(36.0, 36.0)
                            .radius(radius::SM)
                            .fill(fill),
                    )
                    .child(
                        el().key("skeleton-line")
                            .h(12.0)
                            .w(240.0)
                            .radius(radius::SM)
                            .fill(fill),
                    )
            },
        )
        .virtual_rows_version(0u8)
}

pub fn page(s: &State, p: &Palette, scale: f32, vp: crate::ui::Viewport) -> El {
    let Some(id) = s.open_playlist else {
        return missing_playlist();
    };
    let playlist: &Playlist = match s.playlists.get(id) {
        Some(pl) => pl,
        None => return missing_playlist(),
    };

    // Resolve the playlist against the live library (memoized by the library + playlist
    // fingerprints), built OFF the UI thread on a cold first visit (F-P1): resolving
    // rebuilds a whole-catalog locator map (O(library)), which would stall the first
    // paint. Until it lands, `resolved_opt` is `None` and the page paints the hero +
    // placeholder rows (a DATA gate, not a layout one: the list is already virtualized).
    let resolved_opt = s.resolved_playlist_ready(id);

    // Duration needs the resolution; show the track count (always known) alone until it
    // lands, rather than a misleading 0:00.
    let meta = match &resolved_opt {
        Some(resolved) => format!(
            "{} · {}",
            crate::views::library::tracks_label(playlist.entries.len()),
            fmt_total_dur(resolved.total_secs)
        ),
        None => crate::views::library::tracks_label(playlist.entries.len()),
    };

    // A user-set custom cover always wins over the cover-track/icon fallback,
    // matching the Playlists list page's own precedence (`playlists::playlist_cover`).
    let art = match s.playlists.custom_cover_path(id) {
        Some(path) => HeroArt::Image {
            path,
            circular: false,
        },
        // The first playable track's cover (its embedded art, else a generated fallback, resolved
        // off the UI thread by the shared `cover` path): no synchronous `has_art` probe gates the
        // hero (F1, nav-instant). An empty / not-yet-resolved playlist still shows the music glyph.
        None => match resolved_opt
            .as_ref()
            .and_then(|r| r.play_ids.first().copied())
        {
            Some(cid) => HeroArt::Cover {
                id: cid,
                circular: false,
            },
            None => HeroArt::Icon(&icons::MUSIC),
        },
    };

    // Play/enqueue act on the resolved context; empty until it lands (the hero's actions
    // then stream in with the rows).
    let play_ids = resolved_opt
        .as_ref()
        .map(|r| r.play_ids.clone())
        .unwrap_or_default();
    let hero = detail_hero(
        s,
        p,
        scale,
        "playlist",
        art,
        t!("playlists.eyebrow").to_uppercase(),
        playlist.name.clone(),
        None, // remote_source: a playlist spans sources, never one remote host
        None, // subtitle
        meta,
        Some(&crate::views::icons::CLOCK),
        hero_actions(s, p, id, play_ids),
        None, // playlists manage their cover via their own hero actions
        vp.is_mobile(),
    );

    // Fixed hero on top, then the VIRTUALIZED entry list below in its own scroll
    // viewport: only the on-screen window of rows is built (and only those rows
    // touch `s.track`), so a thousand-entry playlist stays smooth. The build closure
    // captures the memoized resolution (an Rc) and looks up only its own entry.
    // Mirrors `genres::genre_detail`.
    let top = col()
        .key("playlist-detail-top")
        .padding(space::PANE)
        .child(hero);

    let body: El = match &resolved_opt {
        // Resolution still building off the UI thread (F-P1): placeholder rows, same key
        // + stride as the real list so the scroll viewport is identical across the swap.
        None => playlist_skeleton_rows(p, playlist.entries.len()),
        Some(_) if playlist.entries.is_empty() => {
            col().key("playlist-tracks").px(space::PANE).py(space::SM)
        }
        Some(resolved) => {
            let count = playlist.entries.len();
            let last = count - 1;
            let pal = *p;
            let build_resolved = resolved.clone();
            // One shared play context for every row (the resolution's Vec copied once).
            let build_play: std::rc::Rc<[u32]> = resolved.play_ids.as_slice().into();
            col()
                .key("playlist-tracks")
                .role("list")
                .gap(space::XXS)
                .growth(GrowthSpec::default())
                .virtual_rows(
                    count,
                    PLAYLIST_ROW_EST_H,
                    // Key each row the SAME as `entry_row`'s own wrapper key
                    // (`playlist-entry-{i}`), so the drag hit-test's pick-parsing and
                    // every finder keep resolving a row by its entry index, and the row
                    // doesn't collide with its inner `playlist-row-{i}` track element.
                    move |_s: &State, i: usize| Cow::Owned(format!("playlist-entry-{i}")),
                    move |s: &State, i: usize| {
                        let Some(pl) = s.playlists.get(id) else {
                            return el().key(format!("playlist-entry-{i}"));
                        };
                        entry_row(
                            s,
                            &pal,
                            id,
                            i,
                            last,
                            &pl.entries[i],
                            build_resolved.resolved[i],
                            &build_play,
                            build_resolved.play_index_of[i],
                            scale,
                        )
                    },
                )
                // Positional keys (`playlist-entry-{i}`), no per-row memo, content rebuilt
                // each commit: a constant version lets a re-commit skip the per-row key
                // call, O(window) instead of O(playlist length).
                .virtual_rows_version(0u8)
        }
    };

    col()
        .key("playlist-detail")
        .grow(1.0)
        .min_h(0.0)
        .child(top)
        .child(
            col()
                .key("playlist-tracks-scroll")
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(24.0)
                .grow(1.0)
                .min_h(0.0)
                .px(space::PANE)
                .child(body),
        )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rune::{Cx, Env, FileDialogKind, Ime, Key, KeyEvent, Mods, Runtime};
    use soul_player_host::{Command, PlayerHandle, TrackSnapshot, TrackView};

    use super::*;
    use crate::playlists::PlaylistStore;
    use crate::{Route, config};

    fn testdata_dir() -> PathBuf {
        // app -> repo-root/testdata
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../testdata")
    }

    fn test_view(s: &State, cx: &mut Cx<State>) -> El {
        let p = crate::current_palette(s, cx.system_dark());
        let scale = cx.env().scale;
        // Classify the page's own width so a narrow-window test exercises the mobile
        // hero, mirroring how `content_pane` derives the viewport.
        let w = cx
            .layout_size("playlist-detail")
            .map(|[w, _]| w)
            .filter(|w| *w > 0.0)
            .unwrap_or(1100.0);
        page(s, &p, scale, crate::ui::Viewport::from_width(w))
    }

    fn env() -> Env {
        Env {
            system_dark: true,
            scale: 2.0,
        }
    }

    fn click(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt
            .find(key)
            .unwrap_or_else(|| panic!("element {key} not found"));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    }

    /// Whether any rendered element's text contains `needle`.
    fn shows(rt: &Runtime<State>, needle: &str) -> bool {
        rt.elements()
            .into_iter()
            .any(|e| e.text.as_deref().is_some_and(|t| t.contains(needle)))
    }

    /// Whether the element keyed `key` carries a play affordance (the button
    /// role the shared `track_row`/row controls attach): false for a plain,
    /// non-interactive row like [`unavailable_row`].
    fn row_is_playable(rt: &Runtime<State>, key: &str) -> bool {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .is_some_and(|e| e.role == "button")
    }

    fn entry_from(v: &TrackView, locator: TrackLocator) -> PlaylistEntry {
        PlaylistEntry {
            locator,
            snapshot: TrackSnapshot {
                title: v.title.clone().unwrap_or_default(),
                artist: v.artist.as_deref().unwrap_or_default().to_string(),
                album: v.album.as_deref().unwrap_or_default().to_string(),
                duration_secs: v.duration_secs.round() as u32,
                track_no: None,
                disc_no: None,
            },
            mbid: None,
            track_ref: None,
            audio_key: None,
        }
    }

    /// A playlist over the first two tracks of the real scanned testdata
    /// library (so their durable locators resolve against a real
    /// `PlayerHandle`), already open as `Route::Playlist`. Created on disk
    /// BEFORE `State::new` so its own `PlaylistStore::load()` picks it up
    /// (the same trick `main.rs`'s own playlist nav test uses). Caller must
    /// hold `config::use_test_config_dir()` for the duration.
    fn runtime_playlist_over_library() -> (Runtime<State>, PlaylistId) {
        let host = PlayerHandle::recording();
        let views = host.open_folder(&testdata_dir()).expect("scan testdata/");
        let loc_a = host.locator_of(views[0].id).expect("a resolves");
        let loc_b = host.locator_of(views[1].id).expect("b resolves");
        let mut store = PlaylistStore::load();
        let id = store.create("Mix");
        store.add_entry(id, entry_from(&views[0], loc_a));
        store.add_entry(id, entry_from(&views[1], loc_b));

        let mut s = State::new(host);
        s.route = Route::Playlist;
        s.open_playlist = Some(id);
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env());
        rt.frame(0.0);
        (rt, id)
    }

    /// Skeleton-first with the OFF-THREAD whole-catalog resolution wired (F-P1): the cold first
    /// frame paints placeholder entry rows (muted covers, NOT playable); once the warmer
    /// settles, the rows resolve to real, playable entries and the real resolved count. Asserts
    /// the skeleton-vs-real distinction and the real count (not `is_some`). The Playlist detail's
    /// analogue of the browse grids' always-run skeleton tests.
    #[test]
    fn playlist_detail_shows_a_skeleton_until_the_off_thread_resolution_lands() {
        let _cfg = config::use_test_config_dir();
        let host = PlayerHandle::recording();
        let views = host.open_folder(&testdata_dir()).expect("scan testdata/");
        let loc_a = host.locator_of(views[0].id).expect("a resolves");
        let loc_b = host.locator_of(views[1].id).expect("b resolves");
        let mut store = PlaylistStore::load();
        let id = store.create("Mix");
        store.add_entry(id, entry_from(&views[0], loc_a));
        store.add_entry(id, entry_from(&views[1], loc_b));

        let mut s = State::new(host);
        s.warmer.wire(); // the whole-catalog resolution now builds off the UI thread
        s.route = Route::Playlist;
        s.open_playlist = Some(id);
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env());

        let skeleton_covers = |rt: &Runtime<State>| {
            rt.elements()
                .iter()
                .filter(|e| e.key.as_deref() == Some("skeleton-cover"))
                .count()
        };
        // Cold: the resolution has not landed -> placeholder rows (muted covers). The real,
        // playable `playlist-row-0` track element is absent (a skeleton row is keyed
        // `playlist-entry-0` only, with no inner playable element).
        rt.frame(0.0);
        assert!(
            skeleton_covers(&rt) > 0,
            "the cold first frame paints placeholder entry rows"
        );
        assert!(
            !row_is_playable(&rt, "playlist-row-0"),
            "no real, playable track row before the resolution lands"
        );

        // Settle the warmer (the resolution lands + is pumped) + one frame.
        rt.update(|s: &mut State, _tx: &mut rune::Tx| s.settle_warm());
        rt.frame(1.0);
        assert_eq!(
            skeleton_covers(&rt),
            0,
            "the placeholder rows are gone once the resolution lands"
        );
        assert!(
            row_is_playable(&rt, "playlist-row-0"),
            "the real rows resolve to playable track entries once the resolution lands"
        );
        assert_eq!(
            rt.state
                .resolved_playlist_ready(id)
                .expect("resolved after settle")
                .play_ids
                .len(),
            2,
            "both entries resolve in the real model"
        );
    }

    /// A playlist holding exactly one entry whose locator never resolves,
    /// titled `title` in its captured snapshot, backed by `host`. Caller
    /// must hold `config::use_test_config_dir()` for the duration.
    fn runtime_playlist_with_one_missing_entry_on(
        host: PlayerHandle,
        title: &str,
    ) -> (Runtime<State>, PlaylistId) {
        let mut store = PlaylistStore::load();
        let id = store.create("Haunted");
        store.add_entry(
            id,
            PlaylistEntry {
                locator: TrackLocator::Local {
                    path: "D:/nowhere/gone.flac".into(),
                },
                snapshot: TrackSnapshot {
                    title: title.to_string(),
                    artist: "Nobody".into(),
                    album: "Void".into(),
                    duration_secs: 180,
                    track_no: None,
                    disc_no: None,
                },
                mbid: None,
                track_ref: None,
                audio_key: None,
            },
        );

        let mut s = State::new(host);
        s.route = Route::Playlist;
        s.open_playlist = Some(id);
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env());
        rt.frame(0.0);
        (rt, id)
    }

    /// Same as [`runtime_playlist_with_one_missing_entry_on`], backed by a
    /// plain `offline()` handle (no library, nothing recorded) for tests
    /// that only care about rendering, not what gets sent.
    fn runtime_playlist_with_one_missing_entry(title: &str) -> (Runtime<State>, PlaylistId) {
        runtime_playlist_with_one_missing_entry_on(PlayerHandle::offline(), title)
    }

    /// A temp directory unique to this call (process id + atomic counter),
    /// so parallel tests in this binary never collide. Mirrors
    /// `playlists::store`'s own test helper of the same shape.
    fn temp_source_dir() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "soul_rune_playlist_detail_cover_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Write a tiny but real PNG (just the 8-byte file signature; it never
    /// needs to decode, only to exist as a `.png` file under the size cap)
    /// to a fresh temp dir and return its path. Mirrors `playlists::store`'s
    /// own `write_temp_png` test helper.
    fn write_temp_png() -> PathBuf {
        const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        let path = temp_source_dir().join("source.png");
        std::fs::write(&path, PNG_SIGNATURE).unwrap();
        path
    }

    /// A real, decodable `w`x`h` RGB PNG with a per-call tint, written to a fresh
    /// temp dir. Unlike [`write_temp_png`]'s signature stub, the media cache can
    /// actually decode this, so a call-site test can observe that a replaced cover
    /// re-decodes to a DIFFERENT content-addressed id. Different dimensions per call
    /// also give the custom-cover file a different size, so the size+mtime disk stamp
    /// differs and never serves a stale thumb.
    fn write_real_cover_png(w: u32, h: u32, tint: u8) -> PathBuf {
        let mut img = image::RgbImage::new(w, h);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgb([
                (x as u8).wrapping_add(tint),
                (y as u8).wrapping_add(tint),
                tint,
            ]);
        }
        let path = temp_source_dir().join("source.png");
        img.save(&path).unwrap();
        path
    }

    /// Same as [`runtime_playlist_over_library`], but with a custom cover
    /// image applied before the page ever renders, so the hero must prefer
    /// [`HeroArt::Image`] over the cover-track it would otherwise pick.
    fn runtime_playlist_over_library_with_custom_cover() -> (Runtime<State>, PlaylistId) {
        let host = PlayerHandle::recording();
        let views = host.open_folder(&testdata_dir()).expect("scan testdata/");
        let loc_a = host.locator_of(views[0].id).expect("a resolves");
        let mut store = PlaylistStore::load();
        let id = store.create("Mix");
        store.add_entry(id, entry_from(&views[0], loc_a));
        assert!(
            store.set_custom_cover(id, &write_temp_png()),
            "the custom cover applies"
        );

        let mut s = State::new(host);
        s.route = Route::Playlist;
        s.open_playlist = Some(id);
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env());
        rt.frame(0.0);
        (rt, id)
    }

    /// A playlist with three entries: two whose locators resolve against the
    /// real scanned testdata library (first and third) and one in between
    /// (second) that never resolves. Lets a test assert that remove/move act
    /// on the full entry-list index (matching the rendered row index, which
    /// includes unavailable rows), not an availability-filtered index.
    fn runtime_playlist_mixed_availability() -> (Runtime<State>, PlaylistId) {
        let host = PlayerHandle::recording();
        let views = host.open_folder(&testdata_dir()).expect("scan testdata/");
        let loc_a = host.locator_of(views[0].id).expect("a resolves");
        let loc_c = host.locator_of(views[1].id).expect("c resolves");
        let mut store = PlaylistStore::load();
        let id = store.create("Mixed");
        store.add_entry(id, entry_from(&views[0], loc_a));
        store.add_entry(
            id,
            PlaylistEntry {
                locator: TrackLocator::Local {
                    path: "D:/nowhere/gone.flac".into(),
                },
                snapshot: TrackSnapshot {
                    title: "Ghost Song".into(),
                    artist: "Nobody".into(),
                    album: "Void".into(),
                    duration_secs: 180,
                    track_no: None,
                    disc_no: None,
                },
                mbid: None,
                track_ref: None,
                audio_key: None,
            },
        );
        store.add_entry(id, entry_from(&views[1], loc_c));

        let mut s = State::new(host);
        s.route = Route::Playlist;
        s.open_playlist = Some(id);
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env());
        rt.frame(0.0);
        (rt, id)
    }

    #[test]
    fn play_all_issues_playcontext_with_resolved_ids_in_order() {
        let _g = config::use_test_config_dir();
        let (mut rt, id) = runtime_playlist_over_library();
        let locators: Vec<TrackLocator> = rt
            .state
            .playlists
            .get(id)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.locator.clone())
            .collect();
        let expected_ids: Vec<u32> = rt
            .state
            .host
            .resolve_locators(&locators)
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(
            expected_ids.len(),
            2,
            "both entries resolve against the scanned library"
        );

        click(&mut rt, "playlist-play-all");
        let cmd = rt
            .state
            .host
            .recorded_commands()
            .last()
            .cloned()
            .expect("Play All sent a command");
        match cmd {
            Command::PlayContext { ids, start: 0 } => assert_eq!(
                ids, expected_ids,
                "Play All plays exactly the playlist's resolved ids, in entry order"
            ),
            other => panic!("expected PlayContext starting at 0, got {other:?}"),
        }
    }

    /// Architecture invariant: the play queue is a stable SNAPSHOT decoupled
    /// from playlists. Editing a playlist you are currently playing MUST NOT
    /// mutate the active queue, no playlist-mutation path may issue a
    /// playback/queue command. This guards against anyone wiring a playlist
    /// edit into the queue (the "live-context" model the target audiophile
    /// community explicitly rejects). Play the playlist (which snapshots the
    /// queue via `PlayContext`), then add a track to that SAME playlist through
    /// the production handler, and assert no further command was issued.
    #[test]
    fn editing_a_playing_playlist_does_not_mutate_the_queue() {
        let _g = config::use_test_config_dir();
        let (mut rt, id) = runtime_playlist_over_library();

        click(&mut rt, "playlist-play-all");
        let after_play = rt.state.host.recorded_commands().len();
        assert!(
            after_play >= 1,
            "Play All issued the queue snapshot (PlayContext)"
        );

        // A library track that is NOT already in the playlist.
        let in_playlist: Vec<u32> = {
            let locs: Vec<TrackLocator> = rt
                .state
                .playlists
                .get(id)
                .unwrap()
                .entries
                .iter()
                .map(|e| e.locator.clone())
                .collect();
            rt.state
                .host
                .resolve_locators(&locs)
                .into_iter()
                .flatten()
                .collect()
        };
        let extra = rt
            .state
            .library
            .iter()
            .map(|t| t.id)
            .find(|tid| !in_playlist.contains(tid))
            .expect("the testdata library has a third track to add");

        // Add it to the playing playlist via the SAME handler the UI uses.
        crate::views::add_to_playlist::add_track_to_playlist(&mut rt.state, extra, id);
        rt.frame(0.0);

        assert_eq!(
            rt.state.playlists.get(id).unwrap().entries.len(),
            3,
            "the track was actually added to the playlist (so the edit happened)"
        );
        assert_eq!(
            rt.state.host.recorded_commands().len(),
            after_play,
            "ADR 0001: editing a playing playlist must issue NO queue/playback command \
             (snapshot, not live-context)"
        );
    }

    /// Architecture invariant (ADR 0001), remove side: removing a track from a
    /// playlist you are currently playing likewise must not mutate the active
    /// queue snapshot, the snapshot is intentionally stable.
    #[test]
    fn removing_from_a_playing_playlist_does_not_mutate_the_queue() {
        let _g = config::use_test_config_dir();
        let (mut rt, id) = runtime_playlist_over_library();

        click(&mut rt, "playlist-play-all");
        let after_play = rt.state.host.recorded_commands().len();
        assert!(after_play >= 1, "Play All issued the queue snapshot");

        rt.state.playlists.remove_entry(id, 0);
        rt.frame(0.0);

        assert_eq!(
            rt.state.playlists.get(id).unwrap().entries.len(),
            1,
            "the entry was actually removed (so the edit happened)"
        );
        assert_eq!(
            rt.state.host.recorded_commands().len(),
            after_play,
            "ADR 0001: removing from a playing playlist must issue NO queue/playback command"
        );
    }

    #[test]
    fn play_all_is_absent_and_sends_nothing_when_every_entry_is_unavailable() {
        let _g = config::use_test_config_dir();
        let (rt, _id) =
            runtime_playlist_with_one_missing_entry_on(PlayerHandle::recording(), "Ghost Song");
        assert!(
            rt.find("playlist-play-all").is_none(),
            "no Play All pill is rendered when nothing in the playlist is playable"
        );
        assert!(
            rt.state.host.recorded_commands().is_empty(),
            "no PlayContext (empty or otherwise) is ever sent for an all-unavailable playlist"
        );
    }

    #[test]
    fn dragging_a_grip_reorders_the_entry() {
        let _g = config::use_test_config_dir();
        let (mut rt, id) = runtime_playlist_mixed_availability(); // A, unavailable B, C
        let before: Vec<TrackLocator> = rt
            .state
            .playlists
            .get(id)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.locator.clone())
            .collect();
        assert_eq!(before.len(), 3);
        // Drag entry 0's grip down onto entry 2: snap-to-hovered -> move_entry(0, 2)
        // -> [B, C, A]. The drag works on the entry index regardless of row
        // availability (B is an unavailable row but still has a grip).
        let (gx, gy0) = rt.find("playlist-grip-0").expect("grip 0 renders");
        let (_, gy2) = rt.find("playlist-grip-2").expect("grip 2 renders");
        rt.pointer_down(gx, gy0);
        rt.pointer_move(gx, gy2);
        rt.frame(0.0);
        rt.pointer_up(gx, gy2);
        rt.frame(0.0);
        let after: Vec<TrackLocator> = rt
            .state
            .playlists
            .get(id)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.locator.clone())
            .collect();
        assert_eq!(
            after,
            vec![before[1].clone(), before[2].clone(), before[0].clone()],
            "dragging entry 0 onto entry 2 moves it to the end"
        );
    }

    #[test]
    fn remove_and_move_act_on_the_full_entry_list_index_not_an_availability_filtered_one() {
        let _g = config::use_test_config_dir();
        let (mut rt, id) = runtime_playlist_mixed_availability();
        let locators_before: Vec<TrackLocator> = rt
            .state
            .playlists
            .get(id)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.locator.clone())
            .collect();
        assert_eq!(locators_before.len(), 3, "A, unavailable B, C");

        // Row index 1 is the UNAVAILABLE middle entry (it still occupies a
        // rendered row, per `unavailable_row`), not the availability-filtered
        // "second playable track" (which would be C). Removing row 1 must
        // drop B, leaving [A, C].
        click(&mut rt, "playlist-remove-1");
        let after_remove: Vec<TrackLocator> = rt
            .state
            .playlists
            .get(id)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.locator.clone())
            .collect();
        assert_eq!(
            after_remove,
            vec![locators_before[0].clone(), locators_before[2].clone()],
            "removing entry-list index 1 drops B (the unavailable one), not C"
        );

        // The two remaining entries are both playable now; move_entry still
        // runs on the full (post-removal) entry-list index.
        click(&mut rt, "playlist-down-0");
        let after_move: Vec<TrackLocator> = rt
            .state
            .playlists
            .get(id)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.locator.clone())
            .collect();
        assert_eq!(
            after_move,
            vec![locators_before[2].clone(), locators_before[0].clone()],
            "moving entry-list index 0 down swaps the remaining pair to [C, A]"
        );
    }

    #[test]
    fn removing_a_row_updates_the_store_and_persists() {
        let _g = config::use_test_config_dir();
        let (mut rt, id) = runtime_playlist_over_library();
        click(&mut rt, "playlist-remove-0");
        assert_eq!(rt.state.playlists.get(id).unwrap().entries.len(), 1);
        assert_eq!(PlaylistStore::load().get(id).unwrap().entries.len(), 1);
    }

    #[test]
    fn an_unavailable_track_renders_greyed_from_snapshot_and_is_not_playable() {
        let _g = config::use_test_config_dir();
        let (rt, _id) = runtime_playlist_with_one_missing_entry("Ghost Song");
        assert!(shows(&rt, "Ghost Song"), "the snapshot title still renders");
        assert!(
            !row_is_playable(&rt, "playlist-row-0"),
            "an unavailable row has no play affordance"
        );
        assert!(!shows(&rt, "Nobody"), "unavailable rows show no artist");
    }

    #[test]
    fn deleting_requires_confirm_then_returns_to_the_list() {
        let _g = config::use_test_config_dir();
        let (mut rt, id) = runtime_playlist_over_library();
        click(&mut rt, "playlist-delete");
        assert!(
            PlaylistStore::load().get(id).is_some(),
            "a single click on Delete must not delete"
        );
        // The confirm row is a brand-new subtree (replacing the Rename/Delete
        // icons), so it enter-animates from opacity 0; settle instantly so it's
        // pickable (matches the settle_all pattern used elsewhere in this app).
        rt.settle_all();
        rt.frame(0.0);
        click(&mut rt, "playlist-delete-confirm");
        assert!(
            PlaylistStore::load().get(id).is_none(),
            "confirm deletes it"
        );
        assert!(
            matches!(rt.state.route, Route::Playlists),
            "and returns to the list"
        );
    }

    #[test]
    fn delete_cancel_keeps_the_playlist() {
        let _g = config::use_test_config_dir();
        let (mut rt, id) = runtime_playlist_over_library();
        click(&mut rt, "playlist-delete");
        rt.settle_all();
        rt.frame(0.0);
        click(&mut rt, "playlist-delete-cancel");
        assert_eq!(rt.state.playlist_delete_confirm, None);
        assert!(PlaylistStore::load().get(id).is_some());
    }

    #[test]
    fn rename_commits_a_trimmed_name_and_persists() {
        let _g = config::use_test_config_dir();
        let (mut rt, id) = runtime_playlist_over_library();
        click(&mut rt, "playlist-rename");
        rt.ime(Ime::Commit("  Road Trip  ".to_string()));
        rt.frame(0.0);
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(
            rt.state.playlist_renaming, None,
            "the editor closes on confirm"
        );
        assert_eq!(rt.state.playlists.get(id).unwrap().name, "Road Trip");
        assert_eq!(PlaylistStore::load().get(id).unwrap().name, "Road Trip");
    }

    #[test]
    fn rename_cancel_leaves_the_name_untouched() {
        let _g = config::use_test_config_dir();
        let (mut rt, id) = runtime_playlist_over_library();
        click(&mut rt, "playlist-rename");
        rt.settle_all();
        rt.frame(0.0);
        click(&mut rt, "playlist-rename-cancel");
        assert_eq!(rt.state.playlist_renaming, None);
        assert_eq!(rt.state.playlists.get(id).unwrap().name, "Mix");
    }

    /// A playlist with a custom cover set renders the hero as
    /// `HeroArt::Image` (keyed `playlist-hero-image`), not the cover-track
    /// hero it would otherwise pick for a playlist whose first track has art.
    #[test]
    fn custom_cover_renders_the_hero_image_element() {
        let _g = config::use_test_config_dir();
        let (rt, _id) = runtime_playlist_over_library_with_custom_cover();
        assert!(
            rt.find("playlist-hero-image").is_some(),
            "a custom cover renders the keyed hero image element"
        );
        assert!(
            rt.find("playlist-cover").is_none(),
            "the custom cover takes precedence over the cover-track hero"
        );
    }

    /// Without a custom cover, the hero falls back to the existing
    /// cover-track/icon logic: no `playlist-hero-image` element at all.
    #[test]
    fn no_custom_cover_falls_back_to_the_existing_hero() {
        let _g = config::use_test_config_dir();
        let (rt, _id) = runtime_playlist_over_library();
        assert!(
            rt.find("playlist-hero-image").is_none(),
            "no custom cover set means no hero image element renders"
        );
    }

    /// Virtualization: a large playlist builds only the on-screen window of entry
    /// rows (plus a margin), not every entry, so the detail page stays smooth at a
    /// thousand-plus entries. Mirrors `track_list` / `genre_detail` virtualization.
    #[test]
    fn playlist_detail_virtualizes_a_large_playlist() {
        let _g = config::use_test_config_dir();
        let host = PlayerHandle::recording();
        let views = host.open_folder(&testdata_dir()).expect("scan testdata/");
        let loc_a = host.locator_of(views[0].id).expect("a resolves");
        let mut store = PlaylistStore::load();
        let id = store.create("Big");
        // 400 entries (the same resolving track repeated): a non-virtualized list
        // would mount 400 rows.
        for _ in 0..400 {
            store.add_entry(id, entry_from(&views[0], loc_a.clone()));
        }
        let mut s = State::new(host);
        s.route = Route::Playlist;
        s.open_playlist = Some(id);
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env());
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        let built = rt
            .elements()
            .iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("playlist-entry-"))
            })
            .count();
        assert!(built > 0, "some rows mount");
        assert!(
            built < 400,
            "virtualized: only a window of 400 entries mounts, got {built}"
        );
    }

    /// Quantifies the streaming resolver at scale: resolving a 1000-entry playlist
    /// against a 100k/1M-track catalog is a single pass that holds only the
    /// playlist's own keys (O(playlist) memory, never O(catalog)). `#[ignore]`d; run
    /// `cargo test -p soul-player-rune bench_playlist_resolve -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_playlist_resolve_streaming_at_scale() {
        use soul_player_host::ResolvedPlaylist;
        fn mk(key: &str) -> PlaylistEntry {
            PlaylistEntry {
                locator: TrackLocator::Local { path: key.into() },
                snapshot: TrackSnapshot {
                    title: key.into(),
                    artist: String::new(),
                    album: String::new(),
                    duration_secs: 180,
                    track_no: None,
                    disc_no: None,
                },
                mbid: None,
                track_ref: None,
                audio_key: None,
            }
        }
        // 999 entries scattered through the catalog plus one ABSENT, so the pass
        // can't early-exit (the realistic "a track went missing" case = a full scan).
        let mut entries: Vec<PlaylistEntry> =
            (0..999u32).map(|i| mk(&format!("k{}", i * 100))).collect();
        entries.push(mk("absent-key"));
        for &n in &[100_000u32, 1_000_000] {
            let t0 = std::time::Instant::now();
            let r = ResolvedPlaylist::resolve(
                &entries,
                (0..n).map(|i| {
                    (
                        TrackLocator::Local {
                            path: format!("k{i}"),
                        }
                        .key(),
                        i,
                        Some(180.0),
                    )
                }),
            );
            eprintln!(
                "catalog={n:>9}  playlist=1000 (1 missing)  streaming resolve {:?} ({} available, O(playlist) mem)",
                t0.elapsed(),
                r.available_count()
            );
        }
    }

    /// End-to-end: pressing **Set cover** opens an open-file dialog; answering
    /// it with a picked image applies it as the playlist's custom cover.
    /// Exercises the real `playlist-set-cover` button → `tx.open_file` → the
    /// runtime's scripted dialog → `PlaylistStore::set_custom_cover`, mirroring
    /// `main.rs`'s `e2e_importing_an_autoeq_profile_through_the_button`.
    #[test]
    fn set_cover_through_the_scripted_file_dialog_applies_the_picked_image() {
        let _g = config::use_test_config_dir();
        let (mut rt, id) = runtime_playlist_over_library();
        assert!(
            rt.state.playlists.custom_cover_path(id).is_none(),
            "no custom cover yet"
        );

        click(&mut rt, "playlist-set-cover");
        rt.frame(0.0);
        let (kind, _opts) = rt.file_dialog().expect("Set cover opens a file dialog");
        assert_eq!(kind, FileDialogKind::Open);

        let picked = write_temp_png();
        rt.resolve_file_dialog(Some(picked)).unwrap();
        rt.frame(0.0);

        let cover = rt
            .state
            .playlists
            .custom_cover_path(id)
            .expect("the picked image applied as the custom cover");
        assert!(cover.exists(), "the stored cover file exists on disk");
    }

    /// **Remove cover** is absent before any custom cover is set, appears once
    /// one is, and pressing it clears the cover again (falling the hero back
    /// to its cover-track/icon default).
    #[test]
    fn remove_cover_control_is_absent_then_present_then_clears_the_cover() {
        let _g = config::use_test_config_dir();
        let (mut rt, id) = runtime_playlist_over_library();
        assert!(
            rt.find("playlist-remove-cover").is_none(),
            "no remove-cover control before any cover is set"
        );

        assert!(rt.state.playlists.set_custom_cover(id, &write_temp_png()));
        rt.invalidate();
        rt.frame(0.0);
        assert!(
            rt.find("playlist-remove-cover").is_some(),
            "the control appears once a custom cover is set"
        );
        // A brand-new subtree (it just appeared), so it enter-animates from
        // opacity 0; settle instantly so it's pickable (matches the
        // settle_all pattern the delete-confirm test above uses).
        rt.settle_all();
        rt.frame(0.0);

        click(&mut rt, "playlist-remove-cover");
        assert!(
            rt.state.playlists.custom_cover_path(id).is_none(),
            "pressing it clears the cover"
        );
        assert!(
            rt.find("playlist-remove-cover").is_none(),
            "and the control disappears again"
        );
    }

    /// Replacing a custom cover with a DIFFERENT image saved under the SAME
    /// extension (`.png` -> `.png`) overwrites `cover.png` in place
    /// (`PlaylistStore::set_custom_cover`), so the destination `PathBuf` is
    /// identical before and after. `media::MediaCache` memoizes the decoded
    /// texture by that path (keyed by path, not content), so the "Set cover"
    /// callback must `forget_path` it; otherwise the hero (and the
    /// Playlists-list thumbnail) would keep showing the first cover's decode
    /// until restart.
    ///
    /// `rune::Image`'s id is content-addressed (`rune::ImageId`), so a real
    /// decode of two DIFFERENT source images produces two DIFFERENT ids. If the
    /// stale path were never forgotten, the second render would serve the memory
    /// entry keyed by the unchanged path (the first id). The two fixtures differ
    /// in dimensions, so the disk thumb stamp (size+mtime) differs too and never
    /// serves a stale cached thumb.
    #[test]
    fn set_cover_control_forgets_the_stale_path_on_same_extension_replace() {
        let _g = config::use_test_config_dir();
        let (mut rt, id) = runtime_playlist_over_library();
        // `Runtime::new` doesn't run `AppSpec::setup` (only the real app does),
        // so wire the media cache here, mirroring `player::tests`.
        rt.state.media.wire(std::sync::Arc::new(|| {}));

        // First Set cover with a real, decodable PNG.
        click(&mut rt, "playlist-set-cover");
        rt.frame(0.0);
        rt.file_dialog().expect("Set cover opens a file dialog");
        rt.resolve_file_dialog(Some(write_real_cover_png(4, 4, 0x20)))
            .unwrap();
        // Render so the hero's `cover_from_path` schedules the decode on the
        // pool, then settle it into the cache (headless: no app handle to pump).
        rt.frame(0.0);
        rt.state.media.settle();
        let cover_path = rt.state.playlists.custom_cover_path(id).expect("cover set");
        let first_id = rt
            .state
            .media
            .cached_path_id(&cover_path)
            .expect("rendering the hero after Set cover decodes the cover");

        // Replace with a DIFFERENT image under the same extension: the store
        // overwrites `cover.png` in place, so the destination path is
        // unchanged (the bug's exact repro case).
        click(&mut rt, "playlist-set-cover");
        rt.frame(0.0);
        rt.file_dialog()
            .expect("Set cover opens a file dialog again");
        rt.resolve_file_dialog(Some(write_real_cover_png(6, 6, 0x80)))
            .unwrap();
        rt.frame(0.0);
        rt.state.media.settle();

        let cover_path_after = rt
            .state
            .playlists
            .custom_cover_path(id)
            .expect("cover is still set after the replace");
        assert_eq!(
            cover_path, cover_path_after,
            "a same-extension replace overwrites the identical destination path"
        );
        let second_id = rt
            .state
            .media
            .cached_path_id(&cover_path)
            .expect("rendering the hero after the replace re-decodes the cover");
        assert_ne!(
            first_id, second_id,
            "the call site must forget the old path so the replaced file's different bytes \
             produce a different content-addressed id, not the first cover's stale one"
        );
    }
}
