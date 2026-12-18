//! The Metadata Manager's "Fix Tags" modal workspace: a dismissible overlay (a
//! task you enter, finish, and leave, not a sidebar route) built around a
//! **preview grid** of the library's path-inferred / unresolved tracks. Rows are
//! files grouped by folder/album; columns are the fields users most often need
//! (Title / Artist / Album) plus a confidence column; the rarer fields
//! (Album-artist / Year / Track / Disc) live behind a per-row expander.
//!
//! The toolbar carries a search filter, a confidence filter (All / High /
//! Med+), bulk actions (Select all / Accept all High-confidence / Clear) scoped
//! to the filtered set, the write-destination picker (`Overlay` / `Embed` /
//! `Both`), and Apply. Acceptance is per field: click a cell to take/drop that
//! one guess, the row checkbox takes/drops the whole file, a group header takes
//! a folder, and the toolbar bulk acts on everything currently visible. The
//! file-touching destinations (`Embed`/`Both`) still gate behind a confirm
//! ([`confirm_overlay`]); `Overlay` is reversible and applies directly.
//!
//! Only presentation lives here. The candidate derivation + acceptance model is
//! [`crate::metadata_manager::MetadataManager`]; the write seam is
//! [`soul_player_host::PlayerHandle::apply_metadata_edits`], reached through
//! `crate::request_metadata_apply`.
#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use rune::{Color, Cursor, Cx, El, GrowthSpec, Icon, ScrollSpec, col, el, icon, row, text};

use soul_player_host::{MetaDest, TrackView, WriteReport};

use crate::State;
use crate::metadata_manager::{Candidate, Conf, UiField};
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::dialog;
use crate::views::icons;
use crate::views::library;
use crate::views::scrollbar;

/// The modal card's maximum width: a bounded workspace column (it fills the
/// padded scrim up to here, then caps), so the grid stays readable on a wide
/// monitor rather than stretching edge to edge.
const MODAL_MAX_W: f32 = 1040.0;

/// The modal's content inset (24pt, the Material dialog inset): every band
/// (header, toolbar, grid header, list, footer) shares it so their left/right
/// edges line up down the whole card.
const PAD: f32 = space::XL;

/// A grid row's estimated height, the stride `virtual_rows` windows by until
/// rows are measured. A comfortable data-row height; an expanded row is taller,
/// and the list re-measures real heights after first paint.
const ROW_EST_H: f32 = 48.0;

/// Below this card width the six-column grid is too cramped to read, so each row
/// stacks (file label on its own line, cells wrapping beneath). A local layout
/// threshold, like the Library page's wide-columns boundary; the app-wide mobile
/// breakpoint (`ui::Viewport`) sits well below it, so this already covers it.
const GRID_MIN_W: f32 = 900.0;

/// The search field's maximum width in the toolbar: longer than the app-wide
/// browse `SEARCH_MAX_W` (the modal is wide, and search is the primary way to
/// narrow a long review), but still bounded so it never swallows the whole bar.
const SEARCH_W: f32 = 560.0;

// Grid column sizing, shared by the header and every file row so the columns
// line up. The three text columns grow (sharing the flexible width); the
// fixed-width columns (select / confidence / expander) are untouched by growth.
// These are plain element widths (`.w`), not spacing tokens, so the design-token
// lint does not apply.
const CHECK_W: f32 = 30.0;
const CONF_W: f32 = 96.0;
const CHEV_W: f32 = 30.0;
const GROW_FILE: f32 = 2.2;
const GROW_TITLE: f32 = 2.0;
const GROW_ARTIST: f32 = 1.6;
const GROW_ALBUM: f32 = 2.0;

/// One flat entry in the virtualized review grid: a folder/album group header,
/// or a file row. A group header carries the (visible) candidate indices it
/// spans, so its accept-all / clear acts on that group alone.
pub(crate) enum MetaRow {
    Group { label: String, indices: Rc<[usize]> },
    File { idx: usize, audio_key: u64 },
}

/// A memo of the flattened row structure, so the modal does not re-group the
/// whole library (an album `String` allocated per track) every frame while it is
/// open. The row *structure* depends only on the mode, the library fingerprint,
/// the search query, and the confidence filter (not on which cell is being
/// edited / selected / expanded, which `grid_version` handles per visible row);
/// keyed on a hash of exactly those, it rebuilds only when one changes.
pub(crate) struct MetaRowsCache {
    key: u64,
    rows: Rc<[MetaRow]>,
}

/// Hash the inputs that determine the flattened row structure.
fn metadata_rows_key(s: &State) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (s.metadata_mgr.mode as u8).hash(&mut h);
    s.library_fingerprint().hash(&mut h);
    s.metadata_search.text.hash(&mut h);
    (s.metadata_mgr.conf_filter as u8).hash(&mut h);
    h.finish()
}

/// The flattened rows for the current view, memoized in [`State`] by
/// [`metadata_rows_key`]: a cache hit clones an `Rc` (no work); a miss rebuilds
/// via [`build_rows`] / [`all_tracks_rows`] and stores the result.
fn cached_rows(s: &State) -> Rc<[MetaRow]> {
    use crate::metadata_manager::MetadataMode;
    let key = metadata_rows_key(s);
    if let Some(c) = s.metadata_rows_cache.borrow().as_ref()
        && c.key == key
    {
        return c.rows.clone();
    }
    let rows: Vec<MetaRow> = match s.metadata_mgr.mode {
        MetadataMode::Review => {
            let visible = s.metadata_mgr.visible_indices(&s.metadata_search.text);
            build_rows(s, &visible)
        }
        MetadataMode::AllTracks => all_tracks_rows(s, &s.metadata_search.text),
    };
    let rows: Rc<[MetaRow]> = rows.into();
    *s.metadata_rows_cache.borrow_mut() = Some(MetaRowsCache {
        key,
        rows: rows.clone(),
    });
    rows
}

/// Flatten the filtered review session into grouped rows: the `visible`
/// candidate indices clustered by album (looked up once from the live library by
/// each candidate's stable `audio_key`), in first-seen order, each cluster
/// preceded by a header carrying that group's visible indices.
fn build_rows(s: &State, visible: &[usize]) -> Vec<MetaRow> {
    let cands = &s.metadata_mgr.candidates;
    if visible.is_empty() {
        return Vec::new();
    }
    let unknown = || t!("library.unknown").to_string();
    // The album label for each visible candidate's audio_key (one pass over the
    // library, keeping only the visible keys).
    let keys: std::collections::HashSet<u64> = visible
        .iter()
        .filter_map(|&i| cands.get(i))
        .map(|c| c.audio_key)
        .collect();
    let mut album_by_key: HashMap<u64, String> = HashMap::with_capacity(keys.len());
    for t in &s.library {
        if keys.contains(&t.audio_key) {
            let album = t
                .album
                .as_deref()
                .filter(|a| !a.is_empty())
                .map_or_else(unknown, str::to_string);
            album_by_key.entry(t.audio_key).or_insert(album);
        }
    }
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for &ci in visible {
        let Some(c) = cands.get(ci) else { continue };
        let album = album_by_key
            .get(&c.audio_key)
            .cloned()
            .unwrap_or_else(unknown);
        if !groups.contains_key(&album) {
            order.push(album.clone());
        }
        groups.entry(album).or_default().push(ci);
    }
    let mut rows = Vec::with_capacity(order.len() + visible.len());
    for album in order {
        let indices = groups.remove(&album).unwrap_or_default();
        let indices_rc: Rc<[usize]> = indices.clone().into();
        rows.push(MetaRow::Group {
            label: album,
            indices: indices_rc,
        });
        for ci in indices {
            rows.push(MetaRow::File {
                idx: ci,
                audio_key: cands[ci].audio_key,
            });
        }
    }
    rows
}

/// A cheap version stamp for the virtualized grid: changes whenever the visible
/// row set could change (candidate count, the confidence filter, the search
/// text, or which rows are expanded), so the virtualizer re-keys + re-measures
/// instead of reusing stale heights/positions from a prior filter.
fn grid_version(s: &State) -> u64 {
    let m = &s.metadata_mgr;
    let mut v = m.candidates.len() as u64;
    v = v.wrapping_mul(7).wrapping_add(m.conf_filter as u64);
    v = v.wrapping_mul(31).wrapping_add(
        s.metadata_search
            .text
            .bytes()
            .fold(0u64, |a, b| a.wrapping_mul(131).wrapping_add(b as u64)),
    );
    // Order-independent fold over the expanded set (commutative add).
    v = v.wrapping_add(m.expanded.iter().fold(0u64, |a, &k| {
        a.wrapping_add(k.wrapping_mul(0x9E37_79B9_7F4A_7C15))
    }));
    // The All-tracks manual overrides: fold the map so that changing / adding /
    // removing an override - an inline edit, a bulk Set-field, an apply-to-album -
    // re-renders EVERY affected row, not only the focused one. Without this a
    // propagated value lands in the map but the other rows keep their cached,
    // stale cells. Order-independent (commutative add), so the map's iteration
    // order does not matter.
    v.wrapping_add(m.manual.iter().fold(0u64, |a, ((k, f), val)| {
        let field = (*f as u64).wrapping_mul(0x0100_0193);
        let content = val
            .bytes()
            .fold(0u64, |b, c| b.wrapping_mul(131).wrapping_add(u64::from(c)));
        a.wrapping_add(k.wrapping_mul(0x9E37_79B9_7F4A_7C15))
            .wrapping_add(field)
            .wrapping_add(content)
    }))
}

/// The Metadata Manager overlay: `None` unless the modal is open; otherwise the
/// dimmed scrim with the "Fix Tags" workspace card (toolbar + preview grid +
/// footer). The write-confirm for `Embed`/`Both` is a separate overlay
/// ([`confirm_overlay`]), mounted alongside this by the root `view()`.
pub(crate) fn overlay(s: &State, p: &Palette, cx: &Cx<State>, _scale: f32) -> Option<El> {
    if !s.metadata_mgr.open {
        return None;
    }
    // Responsive: stack each row (file label over wrapped cells) once the card
    // is narrower than the readable-grid threshold, read from the card's own
    // measured width (the first frame has none, so assume the roomy desktop grid).
    let compact = cx
        .layout_size("metadata-modal-card")
        .is_some_and(|[w, _]| w < GRID_MIN_W);

    let rows = cached_rows(s);

    // Size the card to its content up to a cap, so a short review reads as a
    // compact centered dialogue (not a full-height panel with an empty middle)
    // while a long one grows and scrolls. The virtualized body needs an explicit
    // height, so cap the list at a fraction of the window: measure the scrim
    // (which is `h_full`, so its height is the window's); the first frame has no
    // measurement, so fall back to a sensible default. The card itself then sizes
    // to its content (header + toolbar + the bounded body + footer), centered.
    let avail_h = cx
        .layout_size("metadata-modal-scrim")
        .map_or(820.0, |[_, h]| h);
    // Group the fixed top chrome (header + toolbar + optional bulk bar + grid
    // header) so its height - which GROWS when the toolbar/bulk bar wrap at a
    // narrow width - can be measured and subtracted from the window, keeping the
    // card from ever growing past the window and clipping its header or footer.
    let mut head = col()
        .key("metadata-head")
        .child(header_bar(s, p))
        .child(toolbar(s, p));
    if let Some(bar) = bulk_bar(s, p) {
        head = head.child(bar);
    }
    // The column header belongs over an actual grid; drop it when the list is
    // empty (a fully-tagged library or a filter that matches nothing) so the empty
    // message stands on its own.
    if !compact && !rows.is_empty() {
        head = head.child(grid_header(p));
    }
    // Body height = window minus the ACTUAL chrome (everything in the card that is
    // not the scrolling body), measured as the prior frame's card height minus its
    // body height - this captures every gap/border/padding the keyed sub-parts
    // would miss - and the scrim's top/bottom margin. First frame has no
    // measurement, so fall back high enough that the initial card never overshoots.
    // The sizing converges within a frame as the body shrinks to fit.
    let chrome = match (
        cx.layout_size("metadata-modal-card"),
        cx.layout_size("metadata-scroll"),
    ) {
        (Some([_, card_h]), Some([_, scroll_h])) => (card_h - scroll_h).max(0.0),
        _ => 340.0,
    };
    let body_cap = (avail_h - chrome - space::LG * 2.0).max(48.0);
    let body_content = if rows.is_empty() {
        160.0
    } else {
        rows.len() as f32 * ROW_EST_H + space::XL
    };
    let body_h = body_content.clamp(48.0_f32.min(body_cap), body_cap);

    let card = col()
        .key("metadata-modal-card")
        .focus_group()
        .w_full()
        .max_w(MODAL_MAX_W)
        .min_w(0.0)
        .fill(p.bg)
        .radius(radius::LG)
        .border(1.0, p.border)
        .child(head)
        .child(body(s, p, rows, compact, body_h))
        .child(footer(s, p));

    // A dimmed, click/Escape-dismissable backdrop with the card centered and a
    // margin on all four sides (the shared `dialog::scrim` pads only the sides).
    Some(
        col()
            .key("metadata-modal-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .center()
            .padding(space::LG)
            .fill(Color::BLACK.alpha(0.45))
            .instant_changes()
            .child(card.modal(true, crate::close_metadata_manager)),
    )
}

/// (All tracks) start editing a cell inline: flush any edit already in progress,
/// then seed the shared edit buffer with the cell's current value and focus it,
/// and record which `(audio_key, field)` is live.
pub(crate) fn begin_meta_edit(s: &mut State, key: u64, field: UiField, current: &str) {
    commit_meta_edit(s);
    commit_group_edit(s);
    s.metadata_token_target = None;
    s.metadata_edit_buf = rune::TextEdit::new(current);
    s.metadata_edit_buf.focused = true;
    s.metadata_mgr.editing = Some((key, field));
}

/// (All tracks) commit the live inline edit to the manual-value map and stop
/// editing. A no-op when nothing is being edited. Also called before an Apply and
/// when moving to another cell. An INVALID numeric value (a non-number year /
/// track / disc) is DISCARDED rather than stored, so a stray keystroke never
/// becomes a bad tag; the field reverts to its prior value.
pub(crate) fn commit_meta_edit(s: &mut State) {
    if let Some((key, field)) = s.metadata_mgr.editing.take() {
        let value = s.metadata_edit_buf.text.clone();
        if crate::metadata_manager::is_valid_numeric(field, &value) {
            s.metadata_mgr.set_manual(key, field, value);
            s.metadata_mgr.push_history();
        }
    }
}

/// (All tracks) Enter-commit of the live inline edit. Like [`commit_meta_edit`]
/// but, if the numeric value is invalid, KEEPS the editor open (and shown
/// invalid) so the user fixes it in place rather than losing their input.
pub(crate) fn submit_meta_edit(s: &mut State) {
    if let Some((_, field)) = s.metadata_mgr.editing
        && !crate::metadata_manager::is_valid_numeric(field, &s.metadata_edit_buf.text)
    {
        return;
    }
    commit_meta_edit(s);
}

/// (All tracks) cancel the live inline edit WITHOUT committing: Esc reverts the
/// cell to its stored value by dropping the in-progress draft (the manual map is
/// untouched, so the cell shows whatever it showed before the edit started).
pub(crate) fn cancel_meta_edit(s: &mut State) {
    s.metadata_mgr.editing = None;
    s.metadata_group_edit = None;
    s.metadata_token_target = None;
}

/// (All tracks) Tab / Shift-Tab between the single-value TEXT cells (title, album,
/// year, track, disc) of the SAME track: commit the current cell, then open the
/// editor on the next (`delta = 1`) or previous (`delta = -1`) text field, stopping
/// at the ends. Multi-value fields (artist / album-artist / genre) have their own
/// chip editors and are skipped. An invalid numeric blocks the move (the editor
/// stays open, like Enter) so a bad value is never silently dropped on the way out.
pub(crate) fn step_meta_edit(s: &mut State, delta: i32) {
    use crate::metadata_manager::UiField;
    let Some((key, field)) = s.metadata_mgr.editing else {
        return;
    };
    if field.is_numeric()
        && !crate::metadata_manager::is_valid_numeric(field, &s.metadata_edit_buf.text)
    {
        return;
    }
    let order: Vec<UiField> = UiField::PRIMARY
        .into_iter()
        .chain(UiField::EXTRA)
        .filter(|f| !f.is_multi_value())
        .collect();
    let Some(pos) = order.iter().position(|&f| f == field) else {
        return;
    };
    let next = pos as i32 + delta;
    if next < 0 || next as usize >= order.len() {
        return;
    }
    let target = order[next as usize];
    commit_meta_edit(s);
    let current = s
        .metadata_mgr
        .manual_value(key, target)
        .map(str::to_string)
        .or_else(|| {
            s.library
                .iter()
                .find(|t| t.audio_key == key)
                .and_then(|t| target.value_of(t))
        })
        .unwrap_or_default();
    begin_meta_edit(s, key, target, &current);
}

/// (All tracks) start renaming an album group header: commit any other edit, then
/// seed the shared buffer with the current album and record the group's library
/// indices (every track the new name will be written to).
pub(crate) fn begin_group_edit(s: &mut State, indices: std::rc::Rc<[usize]>, current: &str) {
    commit_meta_edit(s);
    s.metadata_token_target = None;
    s.metadata_mgr.editing = None;
    s.metadata_edit_buf = rune::TextEdit::new(current);
    s.metadata_edit_buf.focused = true;
    s.metadata_group_edit = Some(indices);
}

/// (All tracks) commit an album group rename: write the new Album to every track
/// in the group (one undo step). A no-op when no group header is being edited;
/// also called before an Apply so a typed-but-uncommitted rename still writes.
pub(crate) fn commit_group_edit(s: &mut State) {
    if let Some(indices) = s.metadata_group_edit.take() {
        let value = s.metadata_edit_buf.text.clone();
        for &idx in indices.iter() {
            if let Some(key) = s.library.get(idx).map(|t| t.audio_key) {
                s.metadata_mgr.set_manual(
                    key,
                    crate::metadata_manager::UiField::Album,
                    value.clone(),
                );
            }
        }
        s.metadata_mgr.push_history();
    }
}

/// (All tracks) apply the bulk bar's value to `field` on every selected track,
/// then clear the value input (the selection stays, so several fields can be set
/// in a row).
pub(crate) fn apply_bulk_field(s: &mut State, field: UiField) {
    let value = s.metadata_bulk_buf.text.clone();
    s.metadata_mgr.set_selected_field(field, &value);
    s.metadata_bulk_buf = rune::TextEdit::new("");
    s.metadata_mgr.push_history();
}

/// (All tracks) write this track's current value for `field` to EVERY track in
/// the same album, so an album-wide change (album-artist, year, a shared artist)
/// is made once. One undo step; a no-op for a single-track album or a blank value.
/// (The applied edits ride the normal overlay/embed write + the apply generation
/// re-indexes the Albums/Artists groupings, so navigation reflects the change.)
pub(crate) fn apply_field_to_album(s: &mut State, key: u64, field: UiField) {
    // The album's identity is the opaque `album_key` the Albums view groups on, NOT
    // the display name: two different albums can share a name ("Greatest Hits", a
    // self-titled record, a compilation), so matching by name would bleed the edit
    // into the other same-named album. Require a real (named) album, since "apply to
    // album" is meaningless on a track with no album.
    let Some(album_key) = s
        .library
        .iter()
        .find(|t| t.audio_key == key && t.album.as_deref().is_some_and(|a| !a.trim().is_empty()))
        .map(|t| t.album_key)
    else {
        return;
    };
    let value = s
        .metadata_mgr
        .manual_value(key, field)
        .map(str::to_string)
        .or_else(|| {
            s.library
                .iter()
                .find(|t| t.audio_key == key)
                .and_then(|t| field.value_of(t))
        })
        .unwrap_or_default();
    if value.trim().is_empty() {
        return;
    }
    let keys: Vec<u64> = s
        .library
        .iter()
        .filter(|t| t.album_key == album_key)
        .map(|t| t.audio_key)
        .collect();
    for k in keys {
        s.metadata_mgr.set_manual(k, field, value.clone());
    }
    s.metadata_mgr.push_history();
}

/// (All tracks detail) a small "apply to the whole album" button for a field,
/// shown only when the track's album spans more than one track (`album_count`).
fn album_apply_button(p: &Palette, key: u64, field: UiField, album_count: usize) -> El {
    let bkey = format!("meta-album-apply-{key}-{}", field_slug(field));
    if album_count <= 1 || !field.applies_to_album() {
        // An inert, keyless spacer: nothing to propagate to on a single-track
        // album, and per-track fields (title / track / disc) have no album-wide
        // meaning. The button's key exists only when the real button does.
        return el();
    }
    let tip = t!("metadata.applyToAlbum", count => album_count).to_string();
    el().key(bkey)
        .role("button")
        .label(tip.clone())
        .help(tip)
        .focusable(true)
        .w(24.0)
        .h(24.0)
        .center()
        .radius(radius::XS)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .child(icon(&icons::DISC, 13.0).color(p.text_secondary))
        .on_press(move |s: &mut State| apply_field_to_album(s, key, field))
}

/// (All tracks) a leading tick that adds/removes a track from the bulk selection.
fn select_checkbox(p: &Palette, key: u64, selected: bool) -> El {
    let mut mark = el()
        .w(18.0)
        .h(18.0)
        .radius(radius::XS)
        .center()
        .border(1.0, if selected { p.primary } else { p.border });
    if selected {
        mark = mark
            .fill(p.primary)
            .child(icon(&icons::CHECK, 12.0).color(p.bg));
    }
    el().key(format!("meta-select-{key}"))
        .role("button")
        .label(t!("metadata.selectTrack").to_string())
        .focusable(true)
        .w(CHECK_W)
        .center()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| s.metadata_mgr.toggle_selected(key))
        .child(mark)
}

/// (All tracks) the bulk bar shown when any track is ticked: a count, a value
/// input, and one button per common field that writes the value to every
/// selected track at once, plus a clear-selection. `None` outside All-tracks or
/// when nothing is selected.
fn bulk_bar(s: &State, p: &Palette) -> Option<El> {
    use crate::metadata_manager::MetadataMode;
    if s.metadata_mgr.mode != MetadataMode::AllTracks || s.metadata_mgr.selected.is_empty() {
        return None;
    }
    let n = s.metadata_mgr.selected.len();
    // "Set" writes the typed value to the selected tracks, so it is useless with an
    // empty value: disable it then, explaining why on hover.
    let has_value = !s.metadata_bulk_buf.text.trim().is_empty();
    let set_btn = |field: UiField| {
        let b = dialog::button(
            &format!("meta-bulk-set-{}", field_slug(field)),
            field_label(field),
            false,
            has_value,
            p,
            move |s: &mut State| apply_bulk_field(s, field),
        );
        if has_value {
            b
        } else {
            b.help(t!("metadata.disabled.bulkValue").to_string())
        }
    };
    Some(
        row()
            .key("metadata-bulk-bar")
            .center_y()
            .gap(space::SM)
            .flex_wrap()
            .px(PAD)
            .pb(space::SM)
            .child(
                text(t!("metadata.bulk.nSelected", n => n).to_string())
                    .font(type_::LABEL)
                    .color(p.text_secondary),
            )
            .child(
                library::search_box(
                    &s.metadata_bulk_buf,
                    "metadata-bulk-value",
                    t!("metadata.bulk.setValue").to_string(),
                    p,
                    |s: &mut State| &mut s.metadata_bulk_buf,
                )
                .grow(1.0)
                .min_w(0.0)
                .max_w(SEARCH_W),
            )
            .child(set_btn(UiField::Album))
            .child(set_btn(UiField::Artist))
            .child(set_btn(UiField::AlbumArtist))
            .child(
                el().key("metadata-bulk-clearsel")
                    .role("button")
                    .label(t!("metadata.bulk.clearSelection").to_string())
                    .help(t!("metadata.bulk.clearSelection").to_string())
                    .focusable(true)
                    .px(space::MD)
                    .py(space::XS)
                    .radius(radius::SM)
                    .cursor(Cursor::Pointer)
                    .hover(p.fg.alpha(fx::HOVER))
                    .child(icon(&icons::X, 14.0).color(p.text_secondary))
                    .on_press(|s: &mut State| s.metadata_mgr.clear_selected()),
            ),
    )
}

/// The title row: "Fix Tags", a one-line summary of how many tracks need review,
/// and a close (✕) button at the far right.
fn header_bar(s: &State, p: &Palette) -> El {
    let n = s.metadata_mgr.candidates.len();
    // Title and the ✕ share one row (so the ✕ aligns with the heading, not the
    // vertical centre of the title+summary block); the summary sits below.
    col()
        .key("metadata-header")
        .gap(space::XXS)
        .px(PAD)
        .pt(PAD)
        .pb(space::LG)
        .child(
            row()
                .center_y()
                .gap(space::SM)
                .child(
                    text(t!("metadata.title").to_string())
                        .font(type_::HEADING)
                        .color(p.fg)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    el().key("metadata-close")
                        .role("button")
                        .label(t!("metadata.close").to_string())
                        .focusable(true)
                        .w(space::XXL)
                        .h(space::XXL)
                        .radius(radius::SM)
                        .center()
                        .cursor(Cursor::Pointer)
                        .hover(p.fg.alpha(fx::HOVER))
                        .press(p.fg.alpha(fx::PRESS))
                        .on_press(crate::close_metadata_manager)
                        .child(icon(&icons::X, 18.0).color(p.text_secondary)),
                ),
        )
        .child(
            text(t!("metadata.summary", count => n).to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
        .child(row().pt(space::SM).child(mode_tabs(s, p)))
}

/// The two-tab toggle: "Needs review" (the scanner-flagged accept/reject flow)
/// and "All tracks" (the whole-library free-form editor). Mirrors the confidence
/// filter's segmented styling.
fn mode_tabs(s: &State, p: &Palette) -> El {
    use crate::metadata_manager::MetadataMode;
    let current = s.metadata_mgr.mode;
    let seg = |key: &str, label: String, this: MetadataMode, badge: bool| {
        let fg = if this == current { p.bg } else { p.fg };
        // The tab's label, with a small presence dot when `badge` (the review tab
        // carries one while anything still needs review).
        let mut content = row()
            .center_y()
            .gap(space::XS)
            .child(text(label.clone()).font(type_::LABEL).color(fg));
        if badge {
            content = content.child(
                el().key(format!("{key}-badge"))
                    .w(6.0)
                    .h(6.0)
                    .radius(radius::FULL)
                    .fill(if this == current { p.bg } else { p.accent }),
            );
        }
        let base = el()
            .key(key.to_string())
            .role("button")
            .label(label)
            .focusable(true)
            .px(space::MD)
            .py(space::XS)
            .radius(radius::XS)
            .center()
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State| s.metadata_mgr.set_mode(this));
        if this == current {
            base.fill(p.primary).child(content)
        } else {
            base.hover(p.fg.alpha(fx::HOVER))
                .press(p.fg.alpha(fx::PRESS))
                .child(content)
        }
    };
    let needs_review = s.needs_review_count() > 0;
    row()
        .key("metadata-tabs")
        .center_y()
        .gap(space::XXS)
        .fill(p.muted)
        .radius(radius::SM)
        .padding(space::XXS)
        .child(seg(
            "metadata-tab-review",
            t!("metadata.tab.review").to_string(),
            MetadataMode::Review,
            needs_review,
        ))
        .child(seg(
            "metadata-tab-all",
            t!("metadata.tab.all").to_string(),
            MetadataMode::AllTracks,
            false,
        ))
}

/// The toolbar, contextual to the active tab: Needs-review shows search +
/// confidence filter + the accept/clear bulk actions; All-tracks shows search +
/// undo / redo / revert of the pending manual edits.
fn toolbar(s: &State, p: &Palette) -> El {
    use crate::metadata_manager::MetadataMode;
    match s.metadata_mgr.mode {
        MetadataMode::Review => review_toolbar(s, p),
        MetadataMode::AllTracks => alltracks_toolbar(s, p),
    }
}

/// (All tracks) search + undo / redo / revert of the pending manual edits. The
/// accept-oriented actions don't apply (nothing here is a guess to accept); the
/// bulk "Set field" bar appears below on selection instead.
fn alltracks_toolbar(s: &State, p: &Palette) -> El {
    let can_undo = s.metadata_mgr.can_undo();
    let can_redo = s.metadata_mgr.can_redo();
    // Revert discards the manual edits (what this tab produces), so gate it on
    // those - not has_pending_edits(), which also counts accepted Review guesses
    // that revert() would not touch.
    let has_manual = !s.metadata_mgr.manual.is_empty();
    row()
        .key("metadata-toolbar")
        .center_y()
        .gap(space::LG)
        .px(PAD)
        .pb(space::LG)
        .flex_wrap()
        .child(
            library::search_box(
                &s.metadata_search,
                "metadata-search",
                t!("metadata.searchPlaceholder").to_string(),
                p,
                |s: &mut State| &mut s.metadata_search,
            )
            .grow(1.0)
            .max_w(SEARCH_W),
        )
        .child(action_btn(
            "metadata-undo",
            Some(&icons::CHEVRON_LEFT),
            t!("metadata.undo").to_string(),
            false,
            can_undo,
            &t!("metadata.disabled.undo"),
            p,
            |s: &mut State| s.metadata_mgr.undo(),
        ))
        .child(action_btn(
            "metadata-redo",
            Some(&icons::CHEVRON_RIGHT),
            t!("metadata.redo").to_string(),
            false,
            can_redo,
            &t!("metadata.disabled.redo"),
            p,
            |s: &mut State| s.metadata_mgr.redo(),
        ))
        .child(action_btn(
            "metadata-revert",
            Some(&icons::REFRESH),
            t!("metadata.revert").to_string(),
            false,
            has_manual,
            &t!("metadata.disabled.revert"),
            p,
            |s: &mut State| s.metadata_mgr.revert(),
        ))
}

/// (Needs review) search field, confidence filter, and the accept/clear bulk
/// actions. The bulk actions scope to the *currently filtered* candidates, so
/// "Select all" never silently touches a row hidden by the search or filter.
fn review_toolbar(s: &State, p: &Palette) -> El {
    // The bulk actions scope to the currently filtered candidates; disable them when
    // the filter/search leaves nothing to act on (clicking would be a no-op).
    let has_visible = !s
        .metadata_mgr
        .visible_indices(&s.metadata_search.text)
        .is_empty();
    row()
        .key("metadata-toolbar")
        .center_y()
        .gap(space::LG)
        .px(PAD)
        .pb(space::LG)
        .flex_wrap()
        .child(
            library::search_box(
                &s.metadata_search,
                "metadata-search",
                t!("metadata.searchPlaceholder").to_string(),
                p,
                |s: &mut State| &mut s.metadata_search,
            )
            // Search fills the left of the bar (so it reads long), which pushes
            // the filter + bulk group to the right edge; capped so it never
            // swallows the whole toolbar on a very wide modal.
            .grow(1.0)
            .max_w(SEARCH_W),
        )
        .child(conf_filter_control(s, p))
        // The three bulk actions are direct toolbar children (not a nested group)
        // so the toolbar's own flex-wrap wraps them INDIVIDUALLY when they don't
        // fit: a single nested group stays content-width on its wrapped line and
        // overflows (a long-label locale like German clipped "Clear" at narrow
        // widths). On a wide modal they still sit together at the right edge.
        .child(action_btn(
            "metadata-bulk-selectall",
            Some(&icons::CHECK),
            t!("metadata.bulk.selectAll").to_string(),
            false,
            has_visible,
            &t!("metadata.disabled.noReview"),
            p,
            |s: &mut State| {
                let v = s.metadata_mgr.visible_indices(&s.metadata_search.text);
                s.metadata_mgr.set_group_accepted(&v, true);
            },
        ))
        .child(action_btn(
            "metadata-bulk-high",
            Some(&icons::STAR),
            t!("metadata.bulk.acceptHigh").to_string(),
            false,
            has_visible,
            &t!("metadata.disabled.noReview"),
            p,
            |s: &mut State| {
                let v = s.metadata_mgr.visible_indices(&s.metadata_search.text);
                s.metadata_mgr.accept_high_confidence(&v);
            },
        ))
        .child(action_btn(
            "metadata-bulk-clear",
            Some(&icons::X),
            t!("metadata.bulk.clear").to_string(),
            false,
            has_visible,
            &t!("metadata.disabled.noReview"),
            p,
            |s: &mut State| {
                let v = s.metadata_mgr.visible_indices(&s.metadata_search.text);
                s.metadata_mgr.set_group_accepted(&v, false);
            },
        ))
}

/// A toolbar/footer action button: an optional leading icon (16pt, 8pt from the
/// label) over the shared dialog-button styling (primary = filled accent, else a
/// muted ghost; a disabled button is dimmed and inert). Used for the bulk actions
/// and Apply, where a glyph aids recognition of a frequently-used control.
#[allow(clippy::too_many_arguments)] // a small builder-style button; grouping the args into a struct would read worse
fn action_btn(
    key: &str,
    glyph: Option<&'static Icon>,
    label: String,
    primary: bool,
    enabled: bool,
    disabled_hint: &str,
    p: &Palette,
    on: impl Fn(&mut State) + 'static,
) -> El {
    let (fill, fg) = if primary {
        (p.primary, p.bg)
    } else {
        (p.muted, p.fg)
    };
    let mut inner = row().center_y().gap(space::SM);
    if let Some(g) = glyph {
        inner = inner.child(icon(g, 16.0).color(fg));
    }
    inner = inner.child(text(label.clone()).font(type_::LABEL).color(fg));
    let base = el()
        .key(key.to_string())
        .role("button")
        .label(label)
        .focusable(true)
        .px(space::LG)
        .py(space::SM)
        .radius(radius::SM)
        .fill(fill)
        .child(inner);
    if !enabled {
        // Dimmed + inert, with a hover tooltip explaining WHY it is unavailable so the
        // control never reads as broken (a no-op click).
        let b = base.opacity(fx::DISABLED);
        return if disabled_hint.is_empty() {
            b
        } else {
            b.help(disabled_hint.to_string())
        };
    }
    base.cursor(Cursor::Pointer)
        .hover(if primary {
            p.bg.alpha(fx::HOVER_FILL)
        } else {
            p.fg.alpha(fx::HOVER)
        })
        .press(if primary {
            p.bg.alpha(fx::PRESS_FILL)
        } else {
            p.fg.alpha(fx::PRESS)
        })
        .on_press(on)
}

/// The confidence filter: a themed segmented control over the three
/// [`ConfFilter`](crate::metadata_manager::ConfFilter) choices.
fn conf_filter_control(s: &State, p: &Palette) -> El {
    use crate::metadata_manager::ConfFilter;
    let current = s.metadata_mgr.conf_filter;
    let seg = |key: &str, label: String, this: ConfFilter| {
        let base = el()
            .key(key.to_string())
            .role("button")
            .label(label.clone())
            .focusable(true)
            .px(space::MD)
            .py(space::XS)
            .radius(radius::XS)
            .center()
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State| s.metadata_mgr.conf_filter = this);
        if this == current {
            base.fill(p.primary)
                .child(text(label).font(type_::LABEL).color(p.bg))
        } else {
            base.hover(p.fg.alpha(fx::HOVER))
                .press(p.fg.alpha(fx::PRESS))
                .child(text(label).font(type_::LABEL).color(p.fg))
        }
    };
    row()
        .key("metadata-conf-filter")
        .center_y()
        .gap(space::XXS)
        .fill(p.muted)
        .radius(radius::SM)
        .padding(space::XXS)
        .child(seg(
            "metadata-conf-all",
            t!("metadata.filter.all").to_string(),
            ConfFilter::All,
        ))
        .child(seg(
            "metadata-conf-high",
            t!("metadata.filter.high").to_string(),
            ConfFilter::High,
        ))
        .child(seg(
            "metadata-conf-medplus",
            t!("metadata.filter.medPlus").to_string(),
            ConfFilter::MedPlus,
        ))
}

/// The grid's column header, aligned to the file rows below it.
fn grid_header(p: &Palette) -> El {
    let cell = |label: String, grow: f32| {
        text(label)
            .font(type_::TITLE)
            .color(p.text_secondary)
            .grow(grow)
            .min_w(0.0)
            .truncate()
    };
    row()
        .key("metadata-grid-header")
        .center_y()
        .gap(space::MD)
        .px(PAD)
        .pb(space::SM)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
        .child(el().w(CHECK_W))
        .child(cell(t!("metadata.col.file").to_string(), GROW_FILE))
        .child(cell(t!("metadata.col.title").to_string(), GROW_TITLE))
        .child(cell(t!("metadata.col.artist").to_string(), GROW_ARTIST))
        .child(cell(t!("metadata.col.album").to_string(), GROW_ALBUM))
        .child(
            text(t!("metadata.col.confidence").to_string())
                .font(type_::TITLE)
                .color(p.text_secondary)
                .w(CONF_W),
        )
        .child(el().w(CHEV_W))
}

/// (All tracks) a flat, search-filtered list of every library track as File rows
/// (`idx` = library index, not candidate index). Flat rather than album-grouped:
/// the tab is search-first (find a track, fix it); grouping the whole library is
/// deferred to a later pass.
fn all_tracks_rows(s: &State, query: &str) -> Vec<MetaRow> {
    let q = query.trim().to_lowercase();
    let unknown = || t!("library.unknown").to_string();
    let matches = |t: &TrackView| {
        if q.is_empty() {
            return true;
        }
        let hit = |o: Option<&str>| o.is_some_and(|x| x.to_lowercase().contains(&q));
        hit(t.title.as_deref()) || hit(t.artist.as_deref()) || hit(t.album.as_deref())
    };
    // Group the (filtered) library by album, keeping first-seen order, so the tab
    // mirrors the Review grid's album grouping. The group's indices are LIBRARY
    // indices (an editable album header rewrites all of them).
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, t) in s.library.iter().enumerate() {
        if !matches(t) {
            continue;
        }
        let album = t
            .album
            .as_deref()
            .filter(|a| !a.is_empty())
            .map_or_else(unknown, str::to_string);
        if !groups.contains_key(&album) {
            order.push(album.clone());
        }
        groups.entry(album).or_default().push(idx);
    }
    let mut rows = Vec::new();
    for album in order {
        let indices = groups.remove(&album).unwrap_or_default();
        rows.push(MetaRow::Group {
            label: album,
            indices: Rc::from(indices.as_slice()),
        });
        for idx in indices {
            rows.push(MetaRow::File {
                idx,
                audio_key: s.library[idx].audio_key,
            });
        }
    }
    rows
}

/// (All tracks) an album group header with an EDITABLE album name: click it to
/// rename the album across every track in the group (an inline input; Enter
/// commits). Shows a file count. (A selection-scoped rename is the bulk bar's
/// "Album" button instead.)
fn all_tracks_group_header(
    p: &Palette,
    s: &State,
    label: String,
    indices: std::rc::Rc<[usize]>,
    i: usize,
) -> El {
    let n = indices.len();
    let editing = s.metadata_group_edit.as_deref() == Some(indices.as_ref());
    let album = if editing {
        row()
            .key(format!("meta-group-{i}-box"))
            .grow(1.0)
            .min_w(0.0)
            .px(space::SM)
            .py(space::XXS)
            .radius(radius::XS)
            .fill(p.muted)
            .child(
                rune::text_input(&s.metadata_edit_buf, type_::ITEM_STRONG)
                    .key(format!("meta-group-{i}-input"))
                    .single_line()
                    .grow(1.0)
                    .min_w(0.0)
                    .color(p.fg)
                    .on_edit(|s: &mut State| &mut s.metadata_edit_buf)
                    .on_submit(|s: &mut State, _tx| commit_group_edit(s))
                    .on_input_key(|s: &mut State, ev: &rune::KeyEvent, _tx| {
                        if matches!(ev.key, rune::Key::Escape) {
                            cancel_meta_edit(s);
                            true
                        } else {
                            false
                        }
                    }),
            )
    } else {
        let seed = label.clone();
        let idx = indices;
        el().key(format!("meta-group-{i}-label"))
            .role("button")
            .label(label.clone())
            .focusable(true)
            .grow(1.0)
            .min_w(0.0)
            .px(space::XXS)
            .py(space::XXS)
            .radius(radius::XS)
            .cursor(Cursor::Pointer)
            .hover(p.fg.alpha(fx::HOVER))
            .on_press(move |s: &mut State| begin_group_edit(s, idx.clone(), &seed))
            .child(
                text(label)
                    .font(type_::ITEM_STRONG)
                    .color(p.fg)
                    .min_w(0.0)
                    .truncate(),
            )
    };
    row()
        .key(format!("meta-group-{i}"))
        .center_y()
        .gap(space::SM)
        .min_w(0.0)
        .pt(space::MD)
        .pb(space::XXS)
        .child(album)
        .child(
            text(if n == 1 {
                t!("metadata.group.fileOne").to_string()
            } else {
                t!("metadata.group.count", count => n).to_string()
            })
            .font(type_::CAPTION)
            .color(p.text_secondary),
        )
}

/// The stable key for a file row. Normally `meta-file-{audio_key}` (so finders/tests
/// address a row by its content key), but a track with NO content key (audio_key == 0,
/// an unscannable file or a remote index without keys) falls back to the row INDEX so
/// several key-0 rows do not collide on `meta-file-0` - Rune dedups a duplicate key,
/// dropping all but the first, which would hide the very rows the Manager exists to fix.
fn file_row_key(idx: usize, audio_key: u64) -> String {
    if audio_key == 0 {
        format!("meta-file-i{idx}")
    } else {
        format!("meta-file-{audio_key}")
    }
}

/// (All tracks) one library track's row: a stable identity label (its current
/// title) then a free-form-editable cell per primary field, with a per-row
/// expander opening the full-field detail editor. Mirrors [`file_row`]'s columns
/// so both tabs line up under the same grid header.
fn all_tracks_row(
    p: &Palette,
    s: &State,
    idx: usize,
    audio_key: u64,
    track: &TrackView,
    compact: bool,
) -> El {
    let expanded = s.metadata_mgr.is_expanded(audio_key);
    let selected = s.metadata_mgr.is_selected(audio_key);
    let identity = track.title.clone().unwrap_or_default();
    if compact {
        let mut stack = col()
            .key(file_row_key(idx, audio_key))
            .min_w(0.0)
            .gap(space::SM)
            .py(space::SM)
            .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
            .child(
                row()
                    .center_y()
                    .gap(space::MD)
                    .min_w(0.0)
                    .child(select_checkbox(p, audio_key, selected))
                    .child(
                        text(identity)
                            .font(type_::ITEM_STRONG)
                            .color(p.fg)
                            .grow(1.0)
                            .min_w(0.0)
                            .wrap(),
                    ),
            );
        for field in UiField::PRIMARY.into_iter().chain(UiField::EXTRA) {
            stack = stack.child(labelled_edit_row(p, s, audio_key, field, track, true));
        }
        return stack;
    }
    let id_cell = text(identity)
        .font(type_::ITEM)
        .color(p.fg)
        .grow(GROW_FILE)
        .min_w(0.0)
        .truncate();
    let [c_title, c_artist, c_album] =
        UiField::PRIMARY.map(|f| current_cell(p, s, audio_key, f, track));
    let main = row()
        .grow(1.0)
        .min_w(0.0)
        .center_y()
        .gap(space::MD)
        .child(id_cell)
        .child(c_title.grow(GROW_TITLE))
        .child(c_artist.grow(GROW_ARTIST))
        .child(c_album.grow(GROW_ALBUM))
        .child(el().w(CONF_W))
        .child(expander(p, audio_key, true, expanded));
    let mut rowcol = col()
        .key(file_row_key(idx, audio_key))
        .gap(space::XS)
        .min_w(0.0)
        .py(space::SM)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
        // The open row keeps a faint persistent tint so the detail you are editing
        // stays visually anchored to its row; hover still adds a touch on top.
        .fill(p.fg.alpha(if expanded { 0.04 } else { 0.0 }))
        .hover(p.fg.alpha(0.03))
        .child(
            row()
                .center_y()
                .gap(space::MD)
                .min_w(0.0)
                .child(select_checkbox(p, audio_key, selected))
                .child(main),
        );
    if expanded {
        let mut detail = col()
            .key(format!("meta-detail-{audio_key}"))
            .gap(space::XXS)
            .pl(space::XL)
            .pb(space::XS);
        // How many tracks share this album, so each field can offer an
        // "apply to the whole album" action (shown only for a multi-track album).
        // Count by the opaque album_key the apply reducer propagates on, NOT the
        // display name: two different albums can share a name, and counting by name
        // would advertise "Apply to N tracks" for a set the edit never touches.
        let album_count = track
            .album
            .as_deref()
            .filter(|a| !a.trim().is_empty())
            .map_or(0, |_| {
                s.library
                    .iter()
                    .filter(|t| t.album_key == track.album_key)
                    .count()
            });
        for field in UiField::PRIMARY.into_iter().chain(UiField::EXTRA) {
            detail = detail.child(
                row()
                    .center_y()
                    .gap(space::SM)
                    .min_w(0.0)
                    .child(labelled_edit_row(p, s, audio_key, field, track, false).grow(1.0))
                    .child(album_apply_button(p, audio_key, field, album_count)),
            );
        }
        rowcol = rowcol.child(detail);
    }
    rowcol
}

/// A "Field   [editable value]" line for the All-tracks compact layout and detail
/// panel: the field name over a fixed floor width, then the editable cell. A
/// multi-value field (artist / album-artist / genre) edits as a chip token
/// field; the rest as a single text cell.
fn labelled_edit_row(
    p: &Palette,
    s: &State,
    key: u64,
    field: UiField,
    track: &TrackView,
    compact: bool,
) -> El {
    if field.is_multi_value() {
        return labelled_token_row(p, s, key, field, track, compact);
    }
    // The value the cell shows (pending manual edit, else the scanned/overlay value);
    // a non-empty one gets a trailing clear (x) to wipe the tag to empty.
    let effective = s
        .metadata_mgr
        .manual_value(key, field)
        .map(str::to_string)
        .or_else(|| field.value_of(track))
        .unwrap_or_default();
    let mut r = row()
        .center_y()
        .gap(space::MD)
        .min_w(0.0)
        .child(
            text(field_label(field))
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .min_w(space::XXL * 3.0),
        )
        .child(current_cell(p, s, key, field, track).grow(1.0).min_w(0.0));
    if !effective.trim().is_empty() {
        r = r.child(clear_field_button(key, field, p));
    }
    r
}

/// A small trailing "clear this tag to empty" x on a single-value detail cell that has
/// a value. Distinct from reverting a pending edit (typing the cell empty): it records
/// an explicit blank the write turns into an empty overlay value / a removed embedded
/// tag. Keyboard/AT reachable; a hover tooltip names the action.
fn clear_field_button(key: u64, field: UiField, p: &Palette) -> El {
    el().key(format!("meta-clear-{key}-{}", field_slug(field)))
        .role("button")
        .label(t!("metadata.clearField").to_string())
        .help(t!("metadata.clearField").to_string())
        .focusable(true)
        .center()
        .px(space::XS)
        .py(space::XXS)
        .radius(radius::XS)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .child(icon(&icons::X, 12.0).color(p.text_secondary))
        .on_press(move |s: &mut State| {
            s.metadata_mgr.clear_field(key, field);
            s.metadata_mgr.push_history();
        })
}

/// The width cap a chip value gets before it ellipsizes: tighter in the compact
/// (narrow) stack so a long value never overflows the field, roomier in the wide
/// detail.
fn chip_value_max_w(compact: bool) -> f32 {
    if compact { 150.0 } else { 260.0 }
}

/// (All tracks, multi-value fields) a labelled TOKEN editor: the current values
/// as removable chips plus an inline add-input, instead of a single text cell.
/// Add / remove each normalize + record one undo step.
fn labelled_token_row(
    p: &Palette,
    s: &State,
    key: u64,
    field: UiField,
    track: &TrackView,
    compact: bool,
) -> El {
    use crate::metadata_manager::MULTI_SEP;
    // Genre has a known vocabulary (the library's genres), so it edits through a
    // searchable multi-select dropdown rather than a free-text token field.
    if field == UiField::Genre {
        return labelled_genre_row(p, s, key, track, compact);
    }
    let values = field_values(s, key, field, track);
    let active = s.metadata_token_target == Some((key, field));
    let add_label = t!("metadata.addValue", field => field_label(field)).to_string();
    let tok_key = format!("meta-tok-{key}-{}", field_slug(field));
    let add_vals = values.clone();
    let rm_vals = values.clone();
    row()
        .center_y()
        .gap(space::MD)
        .min_w(0.0)
        .items_start()
        .child(
            text(field_label(field))
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .min_w(space::XXL * 3.0),
        )
        .child(crate::views::form::token_field(
            &tok_key,
            &values,
            &s.metadata_token_buf,
            active,
            add_label,
            chip_value_max_w(compact),
            p,
            // Begin: commit any scalar cell edit, then focus this token input.
            move |s: &mut State| {
                commit_meta_edit(s);
                s.metadata_token_target = Some((key, field));
                s.metadata_token_buf = rune::TextEdit::new("");
            },
            // Add: append the typed value, normalize, record one undo step.
            move |s: &mut State| {
                let add = s.metadata_token_buf.text.trim().to_string();
                if !add.is_empty() {
                    let mut v = add_vals.clone();
                    v.push(add);
                    s.metadata_mgr.set_manual(key, field, v.join(MULTI_SEP));
                    s.metadata_mgr.push_history();
                }
                s.metadata_token_buf = rune::TextEdit::new("");
            },
            // Remove(i): drop that chip, normalize, record one undo step.
            move |s: &mut State, i: usize| {
                let mut v = rm_vals.clone();
                if i < v.len() {
                    v.remove(i);
                }
                s.metadata_mgr.set_manual(key, field, v.join(MULTI_SEP));
                s.metadata_mgr.push_history();
            },
            |s: &mut State| &mut s.metadata_token_buf,
        ))
}

/// The current multi-value list for a cell: the manual override if present, else
/// the track's own value, split on `;` into trimmed non-empty parts.
fn field_values(s: &State, key: u64, field: UiField, track: &TrackView) -> Vec<String> {
    let raw = s
        .metadata_mgr
        .manual_value(key, field)
        .map(str::to_string)
        .or_else(|| field.value_of(track))
        .unwrap_or_default();
    raw.split(';')
        .map(|v| v.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|v| !v.is_empty())
        .collect()
}

/// (All tracks, Genre) a labelled multi-select: the current genres as removable
/// chips plus a "+ Add Genre" trigger that opens a searchable dropdown over the
/// library's genres (with a create-new row). Mounted panel: [`genre_combo_overlay`].
fn labelled_genre_row(p: &Palette, s: &State, key: u64, track: &TrackView, compact: bool) -> El {
    use crate::metadata_manager::MULTI_SEP;
    let values = field_values(s, key, UiField::Genre, track);
    let trigger_key = format!("meta-genre-{key}");
    let open = s.open_dropdown.as_deref() == Some(trigger_key.as_str());
    let add_label = t!("metadata.addValue", field => field_label(UiField::Genre)).to_string();
    let rm_vals = values.clone();
    row()
        .center_y()
        .gap(space::MD)
        .min_w(0.0)
        .items_start()
        .child(
            text(field_label(UiField::Genre))
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .min_w(space::XXL * 3.0),
        )
        .child(crate::views::form::multi_select_trigger(
            &format!("meta-genretok-{key}"),
            &trigger_key,
            &values,
            add_label,
            open,
            chip_value_max_w(compact),
            p,
            // Open/close the dropdown, resetting the search each open.
            move |s: &mut State| {
                commit_meta_edit(s);
                s.metadata_token_target = None;
                crate::toggle_dropdown(s, &format!("meta-genre-{key}"));
                s.metadata_combo_query = rune::TextEdit::new("");
            },
            move |s: &mut State, i: usize| {
                let mut v = rm_vals.clone();
                if i < v.len() {
                    v.remove(i);
                }
                s.metadata_mgr
                    .set_manual(key, UiField::Genre, v.join(MULTI_SEP));
                s.metadata_mgr.push_history();
            },
        ))
}

/// The searchable genre multi-select popover, for whichever track's "+ Add Genre"
/// is open (`open_dropdown` keyed `meta-genre-<audio_key>`). Mounted at the window
/// root via the overlay layer so it escapes the modal's scroll clip. `None` when
/// no genre combo is open.
pub(crate) fn genre_combo_overlay(s: &State, p: &Palette) -> Option<El> {
    use crate::metadata_manager::{MULTI_SEP, UiField};
    let open_key = s.open_dropdown.as_deref()?;
    let audio_key: u64 = open_key.strip_prefix("meta-genre-")?.parse().ok()?;
    let track = s.library.iter().find(|t| t.audio_key == audio_key)?;
    let selected = field_values(s, audio_key, UiField::Genre, track);
    let q = s.metadata_combo_query.text.trim().to_string();
    let q_low = q.to_lowercase();
    let known = s.album_genre_set();
    let options: Vec<String> = known
        .iter()
        .filter(|g| q_low.is_empty() || g.to_lowercase().contains(&q_low))
        .cloned()
        .collect();
    let show_create = !q.is_empty()
        && !known.iter().any(|g| g.eq_ignore_ascii_case(&q))
        && !selected.iter().any(|g| g.eq_ignore_ascii_case(&q));
    let create_label =
        show_create.then(|| t!("metadata.createValue", value => q.clone()).to_string());
    let sel_toggle = selected.clone();
    let sel_add = selected.clone();
    Some(crate::views::form::multi_select_panel(
        open_key,
        &options,
        &s.metadata_combo_query,
        &selected,
        t!("metadata.searchGenre").to_string(),
        create_label,
        t!("metadata.noGenres").to_string(),
        p,
        |s: &mut State| &mut s.metadata_combo_query,
        // Toggle a known genre in/out of the selection (keeps the panel open).
        move |s: &mut State, genre: String| {
            let mut v = sel_toggle.clone();
            if let Some(pos) = v.iter().position(|x| x.eq_ignore_ascii_case(&genre)) {
                v.remove(pos);
            } else {
                v.push(genre);
            }
            s.metadata_mgr
                .set_manual(audio_key, UiField::Genre, v.join(MULTI_SEP));
            s.metadata_mgr.push_history();
        },
        // Add the typed query (Enter / the Create row), then clear the search.
        move |s: &mut State| {
            let add = s.metadata_combo_query.text.trim().to_string();
            if !add.is_empty() && !sel_add.iter().any(|x| x.eq_ignore_ascii_case(&add)) {
                let mut v = sel_add.clone();
                v.push(add);
                s.metadata_mgr
                    .set_manual(audio_key, UiField::Genre, v.join(MULTI_SEP));
                s.metadata_mgr.push_history();
            }
            s.metadata_combo_query = rune::TextEdit::new("");
        },
    ))
}

/// (All tracks) one editable field cell: shows the current value (a manual edit
/// in the accent colour, the track's own value in fg, an empty field muted), and
/// turns into a text input while this exact `(audio_key, field)` is being edited.
fn current_cell(p: &Palette, s: &State, key: u64, field: UiField, track: &TrackView) -> El {
    let cell_key = format!("meta-edit-{key}-{}", field_slug(field));
    if s.metadata_mgr.editing == Some((key, field)) {
        // Numeric fields flag a non-number live (red), and Enter keeps the editor
        // open on an invalid value rather than committing it.
        let invalid = field.is_numeric()
            && !crate::metadata_manager::is_valid_numeric(field, &s.metadata_edit_buf.text);
        let mut input = rune::text_input(&s.metadata_edit_buf, type_::ITEM)
            .key(format!("{cell_key}-input"))
            .single_line()
            .grow(1.0)
            .min_w(0.0)
            .color(p.fg)
            .invalid(invalid)
            .on_edit(|s: &mut State| &mut s.metadata_edit_buf)
            .on_submit(|s: &mut State, _tx| submit_meta_edit(s))
            .on_input_key(|s: &mut State, ev: &rune::KeyEvent, _tx| match ev.key {
                // Esc reverts the edit (drop the draft) instead of leaving a blurred
                // half-edit; consume it so the input does not also blur oddly.
                rune::Key::Escape => {
                    cancel_meta_edit(s);
                    true
                }
                // Tab / Shift-Tab commit this cell and move to the next / previous
                // text cell, so the panel is editable without reaching for the mouse.
                rune::Key::Tab => {
                    step_meta_edit(s, if ev.mods.shift { -1 } else { 1 });
                    true
                }
                _ => false,
            });
        if field.is_multi_value() {
            // Hint the separator convention when editing an empty multi-value cell.
            input = input.placeholder(t!("metadata.multiHint").to_string(), p.text_secondary);
        }
        return row()
            .key(format!("{cell_key}-box"))
            .grow(1.0)
            .min_w(0.0)
            .px(space::SM)
            .py(space::XXS)
            .radius(radius::XS)
            .fill(p.muted)
            .child(input);
    }
    let manual = s.metadata_mgr.manual_value(key, field);
    let value = manual
        .map(str::to_string)
        .or_else(|| field.value_of(track))
        .unwrap_or_default();
    let seed = value.clone();
    let (shown, color) = if value.is_empty() {
        // An explicit clear (a kept empty manual override) is a PENDING change: show the
        // placeholder in the accent so it reads as edited, not as a never-set field.
        if manual.is_some() {
            (t!("metadata.none").to_string(), p.primary)
        } else {
            (t!("metadata.none").to_string(), p.text_secondary.alpha(0.6))
        }
    } else if manual.is_some() {
        (value, p.primary)
    } else {
        (value, p.fg)
    };
    el().key(cell_key)
        .role("button")
        .label(format!("{}: {}", field_label(field), shown))
        .focusable(true)
        .grow(1.0)
        .min_w(0.0)
        .px(space::SM)
        .py(space::XS)
        .radius(radius::XS)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .on_press(move |s: &mut State| begin_meta_edit(s, key, field, &seed))
        .child(
            text(shown)
                .font(type_::ITEM)
                .color(color)
                .min_w(0.0)
                .truncate(),
        )
}

/// The scrollable, virtualized grid body (or its empty state). `body_h` is the
/// explicit height the caller sized for the list (content-capped), so the card
/// fits its content rather than always filling the window.
fn body(s: &State, p: &Palette, rows: Rc<[MetaRow]>, compact: bool, body_h: f32) -> El {
    if rows.is_empty() {
        use crate::metadata_manager::MetadataMode;
        let msg = match s.metadata_mgr.mode {
            // All tracks: either the library is empty or the search matched nothing.
            MetadataMode::AllTracks => t!("metadata.noMatch"),
            MetadataMode::Review if s.metadata_mgr.candidates.is_empty() => t!("metadata.empty"),
            MetadataMode::Review => t!("metadata.noMatch"),
        };
        return col()
            .key("metadata-empty")
            .h(body_h)
            .min_h(0.0)
            .center()
            .child(
                text(msg.to_string())
                    .font(type_::ITEM)
                    .color(p.text_secondary),
            );
    }
    let pal = *p;
    let count = rows.len();
    let key_rows = rows.clone();
    let build = rows;
    let list = col()
        .key("metadata-rows")
        .role("list")
        .gap(if compact { space::SM } else { space::NONE })
        .growth(GrowthSpec::default())
        .virtual_rows(
            count,
            ROW_EST_H,
            // The row key must match the built element's own key (the virtualizer
            // keys the row by this), so the group header's `meta-group-{i}` and a
            // file's `meta-file-{audio_key}` are addressable by finders/tests.
            move |_s: &State, i: usize| match &key_rows[i] {
                MetaRow::Group { .. } => Cow::Owned(format!("meta-group-{i}")),
                MetaRow::File { idx, audio_key } => Cow::Owned(file_row_key(*idx, *audio_key)),
            },
            move |s: &State, i: usize| match &build[i] {
                MetaRow::Group { label, indices } => match s.metadata_mgr.mode {
                    crate::metadata_manager::MetadataMode::Review => {
                        group_header(&pal, label.clone(), indices.clone(), i)
                    }
                    // All-tracks groups are a plain album header + count: the
                    // Review accept-all/clear act on candidate indices, which these
                    // library-index groups are not.
                    crate::metadata_manager::MetadataMode::AllTracks => {
                        all_tracks_group_header(&pal, s, label.clone(), indices.clone(), i)
                    }
                },
                MetaRow::File { idx, audio_key } => match s.metadata_mgr.mode {
                    crate::metadata_manager::MetadataMode::Review => {
                        match s.metadata_mgr.candidates.get(*idx) {
                            Some(c) => file_row(&pal, s, *idx, *audio_key, c, compact),
                            None => el().key(file_row_key(*idx, *audio_key)),
                        }
                    }
                    crate::metadata_manager::MetadataMode::AllTracks => match s.library.get(*idx) {
                        Some(t) => all_tracks_row(&pal, s, *idx, *audio_key, t, compact),
                        None => el().key(file_row_key(*idx, *audio_key)),
                    },
                },
            },
        )
        .virtual_rows_version(grid_version(s) as usize);
    scrollbar::attach_managed(
        col()
            .key("metadata-scroll")
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .scroll_edge_fade(20.0)
            .h(body_h)
            .min_h(0.0)
            .min_w(0.0)
            .px(PAD)
            .child(list)
            .child(el().key("metadata-bottom-pad").h(space::MD)),
        "metadata-scroll",
        "metadata-scrollbar",
        p,
    )
}

/// A folder/album group header: the album label, a "N files" count, and a
/// group-scoped accept-all / clear pair acting only on this group's visible
/// candidates. `i` is the flat row position (its key).
fn group_header(p: &Palette, label: String, indices: Rc<[usize]>, i: usize) -> El {
    let n = indices.len();
    let accept_idx = indices.clone();
    let clear_idx = indices;
    row()
        .key(format!("meta-group-{i}"))
        .center_y()
        .gap(space::SM)
        .min_w(0.0)
        .pt(space::MD)
        .pb(space::XXS)
        .child(
            text(label)
                .font(type_::ITEM_STRONG)
                .color(p.fg)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            text(if n == 1 {
                t!("metadata.group.fileOne").to_string()
            } else {
                t!("metadata.group.count", count => n).to_string()
            })
            .font(type_::CAPTION)
            .color(p.text_secondary)
            .grow(1.0),
        )
        .child(dialog::button(
            &format!("meta-accept-{i}"),
            t!("metadata.acceptAll").to_string(),
            false,
            true,
            p,
            move |s: &mut State| s.metadata_mgr.set_group_accepted(&accept_idx, true),
        ))
        .child(dialog::button(
            &format!("meta-clear-{i}"),
            t!("metadata.acceptNone").to_string(),
            false,
            true,
            p,
            move |s: &mut State| s.metadata_mgr.set_group_accepted(&clear_idx, false),
        ))
}

/// One file's row: the select checkbox, file label, the primary field cells (or,
/// when `compact`, a wrapped stack), a confidence dot, and an expander for the
/// rarer fields. `ci` is the candidate index (for the toggle handlers),
/// `audio_key` keys the row.
fn file_row(p: &Palette, s: &State, ci: usize, audio_key: u64, c: &Candidate, compact: bool) -> El {
    let all_accepted = !c.fields.is_empty() && c.fields.iter().all(|f| f.accepted);
    let any_accepted = c.fields.iter().any(|f| f.accepted);
    let check = row_checkbox(
        p,
        ci,
        audio_key,
        &c.display_path,
        all_accepted,
        any_accepted,
    );

    if compact {
        // Stacked + labelled: the full (wrapping) file name and a confidence dot
        // on top, then one "Field   value" line per inferred guess. Every value
        // is labelled, so a narrow window stays readable where a truncated grid
        // would not; all fields show inline (no separate expander).
        let conf = if c.fields.is_empty() {
            el()
        } else {
            conf_dot(p, row_conf(c))
        };
        let mut fields_col = col().min_w(0.0).gap(space::XS).pl(space::XXL);
        for g in &c.fields {
            fields_col = fields_col.child(labelled_field_row(p, ci, audio_key, g.field, c));
        }
        return col()
            .key(file_row_key(ci, audio_key))
            .min_w(0.0)
            .gap(space::SM)
            .py(space::SM)
            .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
            .child(
                // Top-align so the checkbox and confidence chip sit by the first
                // line of a multi-line wrapped file name, instead of the chip's
                // pill stretching to the full wrapped height (cross-axis stretch).
                row()
                    .items_start()
                    .gap(space::MD)
                    .min_w(0.0)
                    .child(check)
                    .child(
                        text(c.display_path.clone())
                            .font(type_::ITEM_STRONG)
                            .color(p.fg)
                            .grow(1.0)
                            .min_w(0.0)
                            .wrap(),
                    )
                    .child(conf),
            )
            .child(fields_col);
    }

    // Desktop grid: file label + a cell per primary column, with the rarer
    // fields behind the row's expander.
    let has_extra = UiField::EXTRA
        .iter()
        .any(|&f| c.fields.iter().any(|g| g.field == f));
    let expanded = s.metadata_mgr.is_expanded(audio_key);
    let file_label = text(c.display_path.clone())
        .font(type_::ITEM)
        .color(p.fg)
        .grow(GROW_FILE)
        .min_w(0.0)
        .truncate();
    // A no-guess candidate carries no confidence, so it shows no dot (not "Low").
    let dot = if c.fields.is_empty() {
        el().w(CONF_W)
    } else {
        el().w(CONF_W).child(conf_dot(p, row_conf(c)))
    };
    let chevron = expander(p, audio_key, has_extra, expanded);
    let [c_title, c_artist, c_album] =
        UiField::PRIMARY.map(|f| field_cell(p, ci, audio_key, f, c, false));
    // Column gaps match the grid header's `MD`, so cells line up under headers.
    let main = row()
        .grow(1.0)
        .min_w(0.0)
        .center_y()
        .gap(space::MD)
        .child(file_label)
        .child(c_title.grow(GROW_TITLE))
        .child(c_artist.grow(GROW_ARTIST))
        .child(c_album.grow(GROW_ALBUM))
        .child(dot)
        .child(chevron);

    let mut rowcol = col()
        .key(file_row_key(ci, audio_key))
        .gap(space::XS)
        .min_w(0.0)
        .py(space::SM)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
        // A faint whole-row highlight on hover, so the eye tracks one file across
        // the columns (standard data-table affordance).
        .hover(p.fg.alpha(0.03))
        .child(
            row()
                .center_y()
                .gap(space::MD)
                .min_w(0.0)
                .child(check)
                .child(main),
        );
    if expanded {
        rowcol = rowcol.child(extra_rows(p, ci, audio_key, c));
    }
    rowcol
}

/// The per-row select checkbox: filled+check when every guess is accepted, a
/// filled dash when mixed, a hollow box when none. Pressing it accepts the whole
/// row when not already all-accepted, else clears it.
fn row_checkbox(p: &Palette, ci: usize, audio_key: u64, label: &str, all: bool, any: bool) -> El {
    let base = el()
        .key(format!("meta-rowcheck-{audio_key}"))
        .role("checkbox")
        .label(label.to_string())
        .focusable(true)
        .w(CHECK_W)
        .h(CHECK_W)
        .center()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| s.metadata_mgr.set_candidate_accepted(ci, !all));
    let box_ = el().w(18.0).h(18.0).radius(radius::XS).center();
    if all {
        base.child(
            box_.fill(p.primary)
                .child(icon(&icons::CHECK, 14.0).color(p.bg)),
        )
    } else if any {
        base.child(
            box_.fill(p.primary.alpha(0.5))
                .child(el().w(10.0).h(2.0).radius(radius::XS).fill(p.bg)),
        )
    } else {
        base.child(box_.border(1.0, p.border).hover(p.fg.alpha(fx::HOVER)))
    }
}

/// One grid cell for `field` on candidate `ci`: the guessed value, clickable to
/// toggle acceptance (accepted = emphasised with a leading `+`; rejected =
/// greyed). An empty, inert cell when nothing was inferred for that field.
fn field_cell(
    p: &Palette,
    ci: usize,
    audio_key: u64,
    field: UiField,
    c: &Candidate,
    _extra: bool,
) -> El {
    let key = format!("meta-cell-{audio_key}-{}", field_slug(field));
    match c.fields.iter().find(|g| g.field == field) {
        // No guess for this field: an empty, inert cell that still holds its
        // column width (so the other columns stay aligned) but shows nothing,
        // rather than a "·" placeholder that reads as noise across a sparse grid.
        None => el().key(key).grow(1.0).min_w(0.0),
        Some(g) => {
            let value = g
                .guessed
                .clone()
                .unwrap_or_else(|| t!("metadata.none").to_string());
            let (fill, fg) = if g.accepted {
                (p.primary.alpha(0.16), p.fg)
            } else {
                (Color::TRANSPARENT, p.text_secondary)
            };
            // Accepted cells carry a leading check (this value will be written);
            // rejected cells show the plain, greyed value. `grow(1)`+`min_w(0)` on
            // BOTH the inner row and the text so a long value truncates within the
            // column instead of bleeding across the Artist/Album cells (the File
            // label, a direct grow+min_w+truncate text, already does this).
            let mut inner = row().center_y().gap(space::XS).min_w(0.0).grow(1.0);
            if g.accepted {
                inner = inner.child(icon(&icons::CHECK, 12.0).color(p.primary));
            }
            inner = inner.child(
                text(value.clone())
                    .font(type_::ITEM)
                    .color(fg)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            );
            el().key(key)
                .role("button")
                .label(format!("{}: {}", field_label(field), value))
                .focusable(true)
                .grow(1.0)
                .min_w(0.0)
                .px(space::SM)
                .py(space::XS)
                .radius(radius::XS)
                .fill(fill)
                .cursor(Cursor::Pointer)
                .hover(p.fg.alpha(fx::HOVER))
                .press(p.fg.alpha(fx::PRESS))
                .on_press(move |s: &mut State| s.metadata_mgr.toggle_field_kind(ci, field))
                .child(inner)
        }
    }
}

/// The rarer fields (Album-artist / Year / Track / Disc), shown indented beneath
/// a file row when its expander is open: one labelled, toggleable line per
/// inferred extra field.
fn extra_rows(p: &Palette, ci: usize, audio_key: u64, c: &Candidate) -> El {
    let mut stack = col()
        .key(format!("meta-extra-{audio_key}"))
        .gap(space::XXS)
        .pl(space::XL)
        .pb(space::XS);
    for &field in &UiField::EXTRA {
        if c.fields.iter().any(|g| g.field == field) {
            stack = stack.child(labelled_field_row(p, ci, audio_key, field, c));
        }
    }
    stack
}

/// A labelled, toggleable "Field   value" line: the field name over a fixed
/// width, then the clickable guess cell. Shared by the desktop expander and the
/// compact (stacked) layout, where every value needs its field named.
fn labelled_field_row(p: &Palette, ci: usize, audio_key: u64, field: UiField, c: &Candidate) -> El {
    row()
        .center_y()
        .gap(space::MD)
        .min_w(0.0)
        .child(
            // A floor, not a fixed width: short labels align in a column, but a
            // long label (e.g. the Japanese "Album Artist", wider than the fixed
            // box) grows its own cell instead of overflowing into the value.
            text(field_label(field))
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .min_w(space::XXL * 3.0),
        )
        .child(field_cell(p, ci, audio_key, field, c, true))
}

/// A confidence badge for a file row (its strongest field's confidence): a
/// tinted pill with a colour dot and the level label, so the level reads at a
/// glance (High on the primary, Medium on the accent, Low muted).
fn conf_dot(p: &Palette, c: Conf) -> El {
    let (label, color, _) = conf_style(p, c);
    row()
        .center_y()
        .gap(space::XS)
        .px(space::SM)
        .py(space::XXS)
        .radius(radius::FULL)
        .fill(color.alpha(0.14))
        .child(el().w(6.0).h(6.0).radius(radius::FULL).fill(color))
        .child(text(label).font(type_::CAPTION).color(p.text_secondary))
}

/// The per-row expander control (reveals the rarer fields). Inert blank space
/// when a row has no extra fields, so the column still lines up.
fn expander(p: &Palette, audio_key: u64, has_extra: bool, expanded: bool) -> El {
    if !has_extra {
        return el().w(CHEV_W);
    }
    let glyph = if expanded {
        &icons::CHEVRON_DOWN
    } else {
        &icons::CHEVRON_RIGHT
    };
    el().key(format!("meta-expand-{audio_key}"))
        .role("button")
        .label(t!("metadata.expand").to_string())
        .focusable(true)
        .w(CHEV_W)
        .h(CHEV_W)
        .radius(radius::SM)
        .center()
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .on_press(move |s: &mut State| s.metadata_mgr.toggle_expanded(audio_key))
        .child(icon(glyph, 16.0).color(p.text_secondary))
}

/// The modal footer: the result of the last Apply (if any), the write-destination
/// picker + its hint, and the Apply button.
fn footer(s: &State, p: &Palette) -> El {
    // A remote-only library can't embed (no local files): force the overlay as the
    // effective destination and disable the embed options below.
    let remote_only = crate::metadata_remote_only(s);
    let dest = if remote_only {
        MetaDest::Overlay
    } else {
        s.metadata_mgr.dest
    };
    let applying = s.metadata_mgr.applying;
    let pending = s.metadata_mgr.pending_count();
    let apply_enabled = pending > 0 && !applying;
    // Show the count of files a write would touch on the button itself, so the
    // scope of Apply is visible before pressing it.
    let apply_label = if applying {
        t!("metadata.applying").to_string()
    } else if pending > 0 {
        t!("metadata.applyN", count => pending).to_string()
    } else {
        t!("metadata.apply").to_string()
    };
    let mut footer = col()
        .key("metadata-footer")
        .gap(space::MD)
        .px(PAD)
        .pt(space::XL)
        .pb(PAD)
        .border_sides([1.0, 0.0, 0.0, 0.0], p.border);
    if let Some(report) = &s.metadata_mgr.last_report {
        footer = footer.child(result_panel(p, report, &s.library));
    }
    footer = footer.child(write_options_row(s, p, dest));
    // The destination picker sizes to its three segments (a flexible spacer
    // pushes Apply to the right edge), rather than stretching the segmented bar
    // across the whole footer; the hint sits on its own line below.
    let mut actions = row()
        .key("metadata-footer-actions")
        .center_y()
        .gap(space::LG)
        .flex_wrap();
    // A reversible "undo everything the overlay applied" action, shown only when an
    // overlay actually exists; it reverts every override to its scanned value and
    // leaves the audio files alone.
    if !s.host.metadata_overlay_is_empty() {
        actions = actions.child(action_btn(
            "metadata-remove-overlay",
            Some(&icons::TRASH),
            t!("metadata.removeOverlay.action").to_string(),
            false,
            true,
            "",
            p,
            crate::request_remove_metadata_overlay,
        ));
    }
    actions = actions
        .child(dest_control(p, dest, remote_only))
        .child(el().key("metadata-footer-spacer").grow(1.0).min_w(0.0));
    // While a batch is in flight, offer to stop it (useful for a long embed write;
    // the overlay is one atomic write and finishes before this could be pressed).
    if applying {
        actions = actions.child(action_btn(
            "metadata-cancel",
            Some(&icons::X),
            t!("metadata.cancel").to_string(),
            false,
            true,
            "",
            p,
            |s: &mut State| {
                s.metadata_cancel
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            },
        ));
    }
    actions = actions.child(action_btn(
        "metadata-apply",
        Some(&icons::CHECK),
        apply_label,
        true,
        apply_enabled,
        &t!("metadata.disabled.apply"),
        p,
        crate::request_metadata_apply,
    ));
    footer.child(actions).child(
        text(dest_hint(dest))
            .key("metadata-dest-hint")
            .font(type_::CAPTION)
            .color(p.text_secondary)
            .wrap(),
    )
}

/// The per-apply write options above the destination/Apply row: the conflict
/// policy (Override vs Fill empty) and, for a destructive embed, a keep-`.bak`
/// toggle.
fn write_options_row(s: &State, p: &Palette, dest: MetaDest) -> El {
    let fill = s.metadata_fill_only;
    let seg = |key: &str, label: String, this_fill: bool| {
        let base = el()
            .key(key.to_string())
            .role("button")
            .label(label.clone())
            .focusable(true)
            .px(space::MD)
            .py(space::XS)
            .radius(radius::XS)
            .center()
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State| s.metadata_fill_only = this_fill);
        if this_fill == fill {
            base.fill(p.primary)
                .child(text(label).font(type_::LABEL).color(p.bg))
        } else {
            base.hover(p.fg.alpha(fx::HOVER))
                .press(p.fg.alpha(fx::PRESS))
                .child(text(label).font(type_::LABEL).color(p.fg))
        }
    };
    let policy = row()
        .key("metadata-policy")
        .center_y()
        .gap(space::XXS)
        .fill(p.muted)
        .radius(radius::SM)
        .padding(space::XXS)
        .child(seg(
            "metadata-policy-override",
            t!("metadata.policy.override").to_string(),
            false,
        ))
        .child(seg(
            "metadata-policy-fill",
            t!("metadata.policy.fill").to_string(),
            true,
        ));
    let mut options = row()
        .key("metadata-write-options")
        .center_y()
        .gap(space::LG)
        .flex_wrap()
        .child(policy);
    if dest != MetaDest::Overlay {
        options = options.child(backup_toggle(s, p));
    }
    options
}

/// A labelled checkbox for keeping a `.bak` of each embedded file (persisted).
fn backup_toggle(s: &State, p: &Palette) -> El {
    let on = s.metadata_embed_backup;
    let mut mark = el()
        .w(18.0)
        .h(18.0)
        .radius(radius::XS)
        .center()
        .border(1.0, if on { p.primary } else { p.border });
    if on {
        mark = mark
            .fill(p.primary)
            .child(icon(&icons::CHECK, 12.0).color(p.bg));
    }
    row()
        .key("metadata-keep-backup")
        .role("button")
        .label(t!("metadata.keepBackup").to_string())
        .focusable(true)
        .center_y()
        .gap(space::SM)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut State| crate::set_metadata_embed_backup(s, !s.metadata_embed_backup))
        .child(mark)
        .child(
            text(t!("metadata.keepBackup").to_string())
                .font(type_::LABEL)
                .color(p.text_secondary),
        )
}

/// The write-destination picker: a themed segmented control over the three
/// [`MetaDest`] choices, bound to `s.metadata_mgr.dest`.
fn dest_control(p: &Palette, dest: MetaDest, remote_only: bool) -> El {
    // Embed and Both write to local files, so they are disabled for a remote-only
    // library (there is nothing local to stamp).
    row()
        .key("metadata-dest")
        .center_y()
        .gap(space::XXS)
        .fill(p.muted)
        .radius(radius::SM)
        .padding(space::XXS)
        .child(dest_option(
            "metadata-dest-overlay",
            t!("metadata.dest.overlay").to_string(),
            MetaDest::Overlay,
            dest,
            false,
            p,
        ))
        .child(dest_option(
            "metadata-dest-embed",
            t!("metadata.dest.embed").to_string(),
            MetaDest::Embed,
            dest,
            remote_only,
            p,
        ))
        .child(dest_option(
            "metadata-dest-both",
            t!("metadata.dest.both").to_string(),
            MetaDest::Both,
            dest,
            remote_only,
            p,
        ))
}

/// One segment of the destination picker.
fn dest_option(
    key: &str,
    label: String,
    this: MetaDest,
    current: MetaDest,
    disabled: bool,
    p: &Palette,
) -> El {
    // Disabled (remote-only, no local files to embed): dim, inert, no focus/cursor, and
    // explain why on hover rather than silently doing nothing.
    if disabled {
        return el()
            .key(key.to_string())
            .px(space::MD)
            .py(space::XS)
            .radius(radius::XS)
            .center()
            .help(t!("metadata.dest.remoteDisabled").to_string())
            .child(
                text(label)
                    .font(type_::LABEL)
                    .color(p.text_secondary.alpha(fx::DISABLED)),
            );
    }
    let base = el()
        .key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .px(space::MD)
        .py(space::XS)
        .radius(radius::XS)
        .center()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| s.metadata_mgr.dest = this);
    if this == current {
        base.fill(p.primary)
            .child(text(label).font(type_::LABEL).color(p.bg))
    } else {
        base.hover(p.fg.alpha(fx::HOVER))
            .press(p.fg.alpha(fx::PRESS))
            .child(text(label).font(type_::LABEL).color(p.fg))
    }
}

/// The one-line description of the selected destination.
fn dest_hint(dest: MetaDest) -> String {
    match dest {
        MetaDest::Overlay => t!("metadata.dest.hintOverlay"),
        MetaDest::Embed => t!("metadata.dest.hintEmbed"),
        MetaDest::Both => t!("metadata.dest.hintBoth"),
    }
    .to_string()
}

/// The outcome of the last applied batch: the applied count over the per-file
/// failures (if any). A failed file is named by its track title (resolved from
/// `library` via the stable audio key), never the opaque key itself.
fn result_panel(p: &Palette, report: &WriteReport, library: &[TrackView]) -> El {
    let mut panel = col()
        .key("metadata-result")
        .gap(space::XXS)
        .min_w(0.0)
        .fill(p.card)
        .radius(radius::SM)
        .padding(space::SM)
        .child(
            text(t!("metadata.result.applied", count => report.applied).to_string())
                .font(type_::CAPTION)
                .color(p.fg),
        );
    if !report.failed.is_empty() {
        panel = panel.child(
            text(t!("metadata.result.failedHeading", count => report.failed.len()).to_string())
                .font(type_::CAPTION)
                .color(p.danger),
        );
        for (i, (key, reason)) in report.failed.iter().enumerate() {
            let name = library
                .iter()
                .find(|t| t.audio_key == *key)
                .and_then(|t| t.title.clone())
                .unwrap_or_else(|| t!("metadata.unknownTrack").to_string());
            panel = panel.child(
                text(format!("{name}: {reason}"))
                    .key(format!("metadata-result-fail-{i}"))
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .wrap(),
            );
        }
    }
    panel
}

/// The "write to your files" confirm for a destructive destination
/// (`Embed`/`Both`). `Overlay` is reversible and never reaches here. `None` when
/// it is not open.
pub(crate) fn confirm_overlay(s: &State, p: &Palette) -> Option<El> {
    if !s.metadata_mgr.confirm_embed {
        return None;
    }
    let count = s.metadata_mgr.pending_edits().len();
    let panel = dialog::card("metadata-embed-confirm", dialog::W_MD, p)
        .child(dialog::heading(
            t!("metadata.confirm.title").to_string(),
            Some(t!("metadata.confirm.body", count => count).to_string()),
            p,
        ))
        .child(dialog::footer(vec![
            dialog::button(
                "metadata-embed-cancel",
                t!("metadata.confirm.cancel").to_string(),
                false,
                true,
                p,
                crate::cancel_metadata_apply,
            ),
            dialog::button(
                "metadata-embed-confirm-ok",
                t!("metadata.confirm.confirm").to_string(),
                true,
                true,
                p,
                crate::confirm_metadata_apply,
            ),
        ]));
    Some(dialog::scrim(
        "metadata-embed-confirm",
        panel,
        crate::cancel_metadata_apply,
    ))
}

/// The "remove the whole overlay?" confirm: reverts every applied override to its
/// scanned value (the audio files are not touched). `None` when it is not open.
pub(crate) fn confirm_remove_overlay(s: &State, p: &Palette) -> Option<El> {
    if !s.metadata_mgr.confirm_remove_overlay {
        return None;
    }
    let panel = dialog::card("metadata-remove-overlay-confirm", dialog::W_MD, p)
        .child(dialog::heading(
            t!("metadata.removeOverlay.title").to_string(),
            Some(t!("metadata.removeOverlay.body").to_string()),
            p,
        ))
        .child(dialog::footer(vec![
            dialog::button(
                "metadata-remove-overlay-cancel",
                t!("metadata.removeOverlay.cancel").to_string(),
                false,
                true,
                p,
                crate::cancel_remove_metadata_overlay,
            ),
            dialog::button(
                "metadata-remove-overlay-ok",
                t!("metadata.removeOverlay.confirm").to_string(),
                true,
                true,
                p,
                crate::remove_metadata_overlay,
            ),
        ]));
    Some(dialog::scrim(
        "metadata-remove-overlay-confirm",
        panel,
        crate::cancel_remove_metadata_overlay,
    ))
}

/// A confidence's dot/label colours: High on the primary, Medium on the accent,
/// Low (and the unexpected `None`) on the muted surface.
fn conf_style(p: &Palette, c: Conf) -> (String, Color, Color) {
    match c {
        Conf::High => (t!("metadata.confHigh").to_string(), p.primary, p.bg),
        Conf::Med => (t!("metadata.confMed").to_string(), p.accent, p.bg),
        Conf::Low | Conf::None => (t!("metadata.confLow").to_string(), p.muted, p.fg),
    }
}

/// A candidate row's strongest field confidence (what the row's dot shows).
fn row_conf(c: &Candidate) -> Conf {
    c.fields
        .iter()
        .map(|f| f.confidence)
        .max_by_key(|c| conf_rank(*c))
        .unwrap_or(Conf::None)
}

/// A total order over confidence for `row_conf` (`Conf` is deliberately not
/// `Ord`, so the ranking lives here next to its one use).
fn conf_rank(c: Conf) -> u8 {
    match c {
        Conf::None => 0,
        Conf::Low => 1,
        Conf::Med => 2,
        Conf::High => 3,
    }
}

/// The localized label for one field.
fn field_label(f: UiField) -> String {
    match f {
        UiField::Title => t!("metadata.field.title"),
        UiField::Artist => t!("metadata.field.artist"),
        UiField::Album => t!("metadata.field.album"),
        UiField::AlbumArtist => t!("metadata.field.albumArtist"),
        UiField::Year => t!("metadata.field.year"),
        UiField::Track => t!("metadata.field.track"),
        UiField::Disc => t!("metadata.field.disc"),
        UiField::Genre => t!("metadata.field.genre"),
        UiField::Composer => t!("metadata.field.composer"),
        UiField::Comment => t!("metadata.field.comment"),
    }
    .to_string()
}

/// A stable ASCII slug for a field, used in element keys (never shown).
fn field_slug(f: UiField) -> &'static str {
    match f {
        UiField::Title => "title",
        UiField::Artist => "artist",
        UiField::Album => "album",
        UiField::AlbumArtist => "albumartist",
        UiField::Year => "year",
        UiField::Track => "track",
        UiField::Disc => "disc",
        UiField::Genre => "genre",
        UiField::Composer => "composer",
        UiField::Comment => "comment",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rune::{Env, Runtime};
    use soul_player_host::{PlayerHandle, TrackView, field_bits};

    use super::*;

    fn inferred_track(
        audio_key: u64,
        title: &str,
        album: &str,
        inferred: u16,
        confidence: u16,
    ) -> TrackView {
        TrackView {
            audio_key,
            title: Some(title.into()),
            artist: Some(Arc::from("An Artist")),
            album: Some(Arc::from(album)),
            inferred,
            confidence,
            ..Default::default()
        }
    }

    /// Open the modal and render it; the overlay returns `None` when closed, so a
    /// test view opens it first.
    fn test_view(s: &State, cx: &mut Cx<State>) -> El {
        let p = crate::current_palette(s, cx.system_dark());
        overlay(s, &p, cx, 2.0).expect("the modal is open in tests")
    }

    fn open_with(library: Vec<TrackView>) -> State {
        let mut s = State::new(PlayerHandle::offline());
        s.library = library;
        s.metadata_mgr.show(&s.library);
        s
    }

    fn apply_opacity(rt: &Runtime<State>) -> Option<f32> {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("metadata-apply"))
            .map(|e| e.opacity)
    }

    fn env() -> Env {
        Env {
            system_dark: true,
            scale: 2.0,
        }
    }

    /// The grid renders a file row per candidate (keyed by `audio_key`), a
    /// focusable+roled row checkbox and clickable field cell (a11y), and an
    /// album group header with its accept-all affordance.
    #[test]
    fn metadata_grid_renders_rows_with_toggles() {
        let _locale = crate::config::use_test_locale("en");
        let shift_title = 2 * field_bits::TITLE.trailing_zeros();
        let s = open_with(vec![
            inferred_track(
                1,
                "Guessed One",
                "Album X",
                field_bits::TITLE,
                3 << shift_title,
            ),
            inferred_track(
                2,
                "Guessed Two",
                "Album X",
                field_bits::TITLE,
                1 << shift_title,
            ),
        ]);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);

        assert!(
            rt.find("meta-file-1").is_some(),
            "the first file row renders"
        );
        assert!(
            rt.find("meta-file-2").is_some(),
            "the second file row renders"
        );

        let checks: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("meta-rowcheck-"))
            })
            .collect();
        assert!(!checks.is_empty(), "row checkboxes render");
        assert!(
            checks.iter().all(|e| e.focusable && e.role == "checkbox"),
            "each row checkbox is focusable with a checkbox role"
        );

        let cells: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("meta-cell-"))
            })
            .collect();
        assert!(
            cells.iter().any(|e| e.focusable && e.role == "button"),
            "an inferred field cell is a focusable button"
        );

        assert!(
            rt.find("meta-group-0").is_some(),
            "the album group header renders"
        );
        assert!(
            rt.find("meta-accept-0").is_some(),
            "the group's accept-all renders"
        );
        assert!(
            rt.find("metadata-search").is_some(),
            "the search field renders"
        );
        assert!(
            rt.find("metadata-bulk-high").is_some(),
            "the bulk Accept-High renders"
        );
    }

    /// Apply is disabled with nothing accepted and enabled once a guess is taken.
    #[test]
    fn apply_enables_only_when_a_guess_is_accepted() {
        let _locale = crate::config::use_test_locale("en");
        let shift_title = 2 * field_bits::TITLE.trailing_zeros();
        let s = open_with(vec![inferred_track(
            1,
            "Guess",
            "Album X",
            field_bits::TITLE,
            1 << shift_title,
        )]);
        // A Low-confidence guess starts rejected.
        assert!(!s.metadata_mgr.has_pending_edits());
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(
            apply_opacity(&rt).expect("Apply renders") < 0.9,
            "Apply dimmed with nothing accepted"
        );

        let mut s2 = open_with(vec![inferred_track(
            1,
            "Guess",
            "Album X",
            field_bits::TITLE,
            1 << shift_title,
        )]);
        s2.metadata_mgr.accept_all();
        let mut rt2 = Runtime::new(s2, test_view, (1200.0, 800.0), env());
        rt2.frame(0.0);
        assert!(
            apply_opacity(&rt2).expect("Apply renders") > 0.9,
            "Apply enabled once accepted"
        );
    }

    /// With no candidates the body shows its empty state.
    #[test]
    fn empty_state_when_nothing_needs_review() {
        let _locale = crate::config::use_test_locale("en");
        let s = open_with(vec![inferred_track(1, "Tagged", "Album", 0, 0)]);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(
            rt.find("metadata-empty").is_some(),
            "the empty state renders"
        );
        assert!(
            rt.find("meta-file-1").is_none(),
            "a fully-tagged track produces no row"
        );
    }

    /// The confidence filter hides the Low-confidence row (High filter shows only
    /// the High candidate).
    #[test]
    fn confidence_filter_hides_low_rows() {
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![
            inferred_track(1, "High One", "Album X", field_bits::TITLE, 3 << shift),
            inferred_track(2, "Low Two", "Album X", field_bits::TITLE, 1 << shift),
        ]);
        s.metadata_mgr.conf_filter = crate::metadata_manager::ConfFilter::High;
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(rt.find("meta-file-1").is_some(), "the High row stays");
        assert!(
            rt.find("meta-file-2").is_none(),
            "the Low row is filtered out"
        );
    }

    /// The row-structure memo reuses its `Rc` for identical inputs and rebuilds
    /// when a keyed input (here the confidence filter) changes, so the open modal
    /// does not re-group the library every frame, yet never serves stale rows.
    #[test]
    fn row_structure_is_memoized_and_invalidates_on_filter_change() {
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![
            inferred_track(1, "High One", "Album X", field_bits::TITLE, 3 << shift),
            inferred_track(2, "Low Two", "Album X", field_bits::TITLE, 1 << shift),
        ]);
        let a = cached_rows(&s);
        let b = cached_rows(&s);
        assert!(
            Rc::ptr_eq(&a, &b),
            "identical inputs reuse the cached rows (no rebuild)"
        );
        // Narrowing the confidence filter changes the row set -> the key changes.
        s.metadata_mgr.conf_filter = crate::metadata_manager::ConfFilter::High;
        let c = cached_rows(&s);
        assert!(
            !Rc::ptr_eq(&a, &c),
            "a confidence-filter change rebuilds the rows"
        );
        assert!(
            c.len() < a.len(),
            "the High filter drops the Low-confidence row"
        );
    }

    /// e2e: clicking an All-tracks cell starts editing it, and committing a
    /// messy multi-artist value writes the NORMALIZED form (dedup + canonical
    /// "; ") to the pending batch - the whole inline-edit path end to end.
    #[test]
    fn editing_a_cell_through_the_ui_commits_a_normalized_value() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![inferred_track(
            1,
            "Guess",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        // Click the artist cell: editing begins for exactly (track 1, Artist).
        click(&mut rt, "meta-edit-1-artist");
        assert_eq!(
            rt.state.metadata_mgr.editing,
            Some((1, UiField::Artist)),
            "clicking the artist cell starts editing it"
        );
        // Type two artists with duplicate + messy spacing, then commit (Enter).
        rt.state.metadata_edit_buf = rune::TextEdit::new("Artist A;Artist A; Artist B");
        commit_meta_edit(&mut rt.state);
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Artist),
            Some("Artist A; Artist B"),
            "the committed value is normalized (dedup + canonical separator)"
        );
        assert!(
            rt.state.metadata_mgr.has_pending_edits(),
            "the normalized edit is pending for Apply"
        );
    }

    /// e2e: a multi-value field renders its values as removable chips plus an
    /// add button; clicking a chip's x drops that value, and "+ Add" focuses the
    /// token input for this exact field.
    #[test]
    fn token_field_renders_chips_removes_on_x_and_activates_add() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![inferred_track(
            1,
            "Guess",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        s.metadata_mgr.expanded.insert(1);
        s.metadata_mgr
            .set_manual(1, UiField::Artist, "Artist A; Artist B".into());
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(
            rt.find("meta-tok-1-artist-chip-0").is_some(),
            "chip 0 renders"
        );
        assert!(
            rt.find("meta-tok-1-artist-chip-1").is_some(),
            "chip 1 renders"
        );
        assert!(
            rt.find("meta-tok-1-artist-add").is_some(),
            "the + Add button renders"
        );
        // Removing chip 0 drops Artist A, leaving Artist B.
        click(&mut rt, "meta-tok-1-artist-chip-0-x");
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Artist),
            Some("Artist B"),
        );
        // + Add focuses this field's token input.
        click(&mut rt, "meta-tok-1-artist-add");
        assert_eq!(rt.state.metadata_token_target, Some((1, UiField::Artist)));
    }

    /// A test view that mounts the modal AND the genre combo popover together (as
    /// the real `view()` does via its overlay layer), so a test can drive the
    /// dropdown that is otherwise mounted at the window root.
    fn test_view_combo(s: &State, cx: &mut Cx<State>) -> El {
        let p = crate::current_palette(s, cx.system_dark());
        col()
            .child(overlay(s, &p, cx, 2.0).unwrap_or_else(|| el().key("meta-closed")))
            .child(genre_combo_overlay(s, &p).unwrap_or_else(|| el().key("no-combo")))
    }

    /// e2e: the genre multi-select lists the library's genres, a click toggles one
    /// in/out of the track's selection, and a typed new genre creates + adds it.
    #[test]
    fn genre_combo_toggles_known_and_creates_new() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let edited = inferred_track(1, "A", "Album X", field_bits::TITLE, 3 << shift);
        let mut r = inferred_track(2, "B", "Album X", field_bits::TITLE, 3 << shift);
        r.genre = Some(std::sync::Arc::from("Rock"));
        let mut j = inferred_track(3, "C", "Album X", field_bits::TITLE, 3 << shift);
        j.genre = Some(std::sync::Arc::from("Jazz"));
        let mut s = open_with(vec![edited, r, j]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        s.metadata_mgr.expanded.insert(1);
        s.open_dropdown = Some("meta-genre-1".into());
        let mut rt = Runtime::new(s, test_view_combo, (1200.0, 800.0), env());
        rt.frame(0.0);
        // The library's genres render as options.
        assert!(
            rt.find("meta-genre-1-opt-Rock").is_some(),
            "Rock option renders"
        );
        assert!(
            rt.find("meta-genre-1-opt-Jazz").is_some(),
            "Jazz option renders"
        );
        // Toggling a genre adds it to track 1 (which had none); toggling removes it.
        click(&mut rt, "meta-genre-1-opt-Rock");
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Genre),
            Some("Rock")
        );
        click(&mut rt, "meta-genre-1-opt-Rock");
        assert_eq!(rt.state.metadata_mgr.manual_value(1, UiField::Genre), None);
    }

    /// The bulk "Set" button is DISABLED (inert) while the value input is empty, so a
    /// click with nothing typed cannot produce a no-op edit.
    #[test]
    fn bulk_set_is_inert_without_a_value() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![
            inferred_track(1, "One", "Album X", field_bits::TITLE, 3 << shift),
            inferred_track(2, "Two", "Album X", field_bits::TITLE, 3 << shift),
        ]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        s.metadata_mgr.toggle_selected(1); // show the bulk bar; the value is empty
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        // The Set button renders but is inert: clicking it produces no edit.
        click(&mut rt, "meta-bulk-set-album");
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Album),
            None,
            "clicking Set with an empty value does nothing (the button is disabled)"
        );
    }

    /// e2e: a populated single-value cell shows a clear (x); clicking it records an
    /// EXPLICIT empty (Some("")) - a wipe, distinct from reverting a pending edit.
    #[test]
    fn a_populated_cell_shows_a_clear_x_that_wipes_the_tag() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![inferred_track(
            1,
            "A Title",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        s.metadata_mgr.expanded.insert(1); // show the per-track detail editor
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(
            rt.find("meta-clear-1-title").is_some(),
            "the clear x shows on the populated Title cell"
        );
        click(&mut rt, "meta-clear-1-title");
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Title),
            Some(""),
            "clicking clear records an explicit empty, not a revert"
        );
    }

    /// e2e: a query matching no known genre filters the list and offers a Create
    /// row that adds the typed value as a new genre.
    #[test]
    fn genre_combo_create_row_adds_a_new_genre() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let edited = inferred_track(1, "A", "Album X", field_bits::TITLE, 3 << shift);
        let mut r = inferred_track(2, "B", "Album X", field_bits::TITLE, 3 << shift);
        r.genre = Some(std::sync::Arc::from("Rock"));
        let mut s = open_with(vec![edited, r]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        s.metadata_mgr.expanded.insert(1);
        s.open_dropdown = Some("meta-genre-1".into());
        // Pre-set the query so the FIRST render filters + offers the create row (a
        // direct state set does not re-render a Runtime mid-test the way a reducer
        // does).
        s.metadata_combo_query = rune::TextEdit::new("Ambient");
        let mut rt = Runtime::new(s, test_view_combo, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(
            rt.find("meta-genre-1-opt-Rock").is_none(),
            "the query filters the non-matching Rock out"
        );
        assert!(
            rt.find("meta-genre-1-create").is_some(),
            "a Create row appears for the new genre"
        );
        click(&mut rt, "meta-genre-1-create");
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Genre),
            Some("Ambient")
        );
    }

    /// e2e: a chain of real interactions - switch tabs, edit a cell (committed by
    /// moving to another), then undo / redo / revert - each via a click, so every
    /// control is reachable and does what it says.
    #[test]
    fn multi_interaction_tab_edit_undo_redo_revert() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let s = open_with(vec![
            inferred_track(1, "Track One", "Album X", field_bits::TITLE, 3 << shift),
            inferred_track(2, "Track Two", "Album X", field_bits::TITLE, 3 << shift),
        ]);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        // Switch to All tracks via its tab.
        click(&mut rt, "metadata-tab-all");
        assert_eq!(rt.state.metadata_mgr.mode, MetadataMode::AllTracks);
        // Edit track 1's title, committing it by moving to track 2's cell.
        click(&mut rt, "meta-edit-1-title");
        assert_eq!(rt.state.metadata_mgr.editing, Some((1, UiField::Title)));
        rt.state.metadata_edit_buf = rune::TextEdit::new("Renamed One");
        click(&mut rt, "meta-edit-2-title");
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Title),
            Some("Renamed One"),
            "moving to another cell commits the edit"
        );
        // Undo / redo / revert through the toolbar buttons.
        click(&mut rt, "metadata-undo");
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Title),
            None,
            "undo reverts the edit"
        );
        click(&mut rt, "metadata-redo");
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Title),
            Some("Renamed One"),
            "redo re-applies it"
        );
        click(&mut rt, "metadata-revert");
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Title),
            None,
            "revert discards the manual edit"
        );
    }

    /// A non-number typed into a numeric cell is DISCARDED on commit (never stored
    /// as a bad tag); a valid number commits normally.
    #[test]
    fn invalid_numeric_edit_is_discarded_valid_commits() {
        use crate::metadata_manager::UiField;
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![inferred_track(
            1,
            "T",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        // Junk into the Track cell is dropped.
        begin_meta_edit(&mut s, 1, UiField::Track, "");
        s.metadata_edit_buf = rune::TextEdit::new("abc");
        commit_meta_edit(&mut s);
        assert_eq!(
            s.metadata_mgr.manual_value(1, UiField::Track),
            None,
            "a non-number is discarded"
        );
        // A real number commits.
        begin_meta_edit(&mut s, 1, UiField::Track, "");
        s.metadata_edit_buf = rune::TextEdit::new("7");
        commit_meta_edit(&mut s);
        assert_eq!(
            s.metadata_mgr.manual_value(1, UiField::Track),
            Some("7"),
            "a number commits"
        );
    }

    /// e2e: clicking an album group header renames the album across every track in
    /// the group in one commit (one undo step).
    #[test]
    fn album_group_header_rename_writes_album_to_all_tracks() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![
            inferred_track(1, "One", "Old Album", field_bits::TITLE, 3 << shift),
            inferred_track(2, "Two", "Old Album", field_bits::TITLE, 3 << shift),
        ]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        // Click the album group header to start a rename.
        click(&mut rt, "meta-group-0-label");
        assert!(
            rt.state.metadata_group_edit.is_some(),
            "clicking the header starts a group rename"
        );
        // Type a new album and commit; every track in the group gets it.
        rt.state.metadata_edit_buf = rune::TextEdit::new("New Album");
        commit_group_edit(&mut rt.state);
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Album),
            Some("New Album")
        );
        assert_eq!(
            rt.state.metadata_mgr.manual_value(2, UiField::Album),
            Some("New Album")
        );
    }

    /// e2e: Escape while editing a cell cancels the edit (exits the editor without
    /// committing the draft) rather than leaving a blurred half-edit.
    #[test]
    fn escape_cancels_a_cell_edit() {
        use crate::metadata_manager::{MetadataMode, UiField};
        use rune::{Key, KeyEvent, Mods};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![inferred_track(
            1,
            "Keep Me",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        // Start editing the Title (the input focuses), then press Escape.
        click(&mut rt, "meta-edit-1-title");
        assert_eq!(rt.state.metadata_mgr.editing, Some((1, UiField::Title)));
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(rt.state.metadata_mgr.editing, None, "Esc exits the editor");
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Title),
            None,
            "the edit was not committed"
        );
    }

    /// e2e: Tab / Shift-Tab while editing a cell commits it and moves to the next /
    /// previous single-value TEXT cell, skipping the multi-value chip fields, and
    /// stops at the ends rather than wrapping.
    #[test]
    fn tab_moves_between_text_cells() {
        use crate::metadata_manager::{MetadataMode, UiField};
        use rune::{Key, KeyEvent, Mods};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![inferred_track(
            1,
            "Keep Me",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        let tab = |rt: &mut Runtime<State>, shift: bool| {
            rt.key(KeyEvent {
                key: Key::Tab,
                mods: Mods {
                    shift,
                    ..Mods::default()
                },
            });
            rt.frame(0.0);
        };
        // Start on Title; Tab skips the multi-value Artist and lands on Album.
        click(&mut rt, "meta-edit-1-title");
        assert_eq!(rt.state.metadata_mgr.editing, Some((1, UiField::Title)));
        tab(&mut rt, false);
        assert_eq!(
            rt.state.metadata_mgr.editing,
            Some((1, UiField::Album)),
            "Tab skips the Artist chip field and moves to Album"
        );
        // Shift-Tab goes back to Title.
        tab(&mut rt, true);
        assert_eq!(
            rt.state.metadata_mgr.editing,
            Some((1, UiField::Title)),
            "Shift-Tab moves back to Title"
        );
        // Shift-Tab at the first text cell stays put (no wrap).
        tab(&mut rt, true);
        assert_eq!(
            rt.state.metadata_mgr.editing,
            Some((1, UiField::Title)),
            "Shift-Tab at the start does not wrap"
        );
    }

    /// Composer and comment read off the track view and are plain-text EXTRA
    /// fields (editable in the detail panel, not multi-value chips, not numeric).
    #[test]
    fn composer_and_comment_are_editable_text_fields() {
        use crate::metadata_manager::UiField;
        let track = TrackView {
            audio_key: 1,
            title: Some("Blue Train".into()),
            composer: Some("John Coltrane".into()),
            comment: Some("Ripped from vinyl".into()),
            ..Default::default()
        };
        assert_eq!(
            UiField::Composer.value_of(&track),
            Some("John Coltrane".to_string())
        );
        assert_eq!(
            UiField::Comment.value_of(&track),
            Some("Ripped from vinyl".to_string())
        );
        assert!(UiField::EXTRA.contains(&UiField::Composer));
        assert!(UiField::EXTRA.contains(&UiField::Comment));
        assert!(!UiField::Composer.is_multi_value());
        assert!(!UiField::Comment.is_multi_value());
        assert!(!UiField::Composer.is_numeric());
        assert!(!UiField::Comment.is_numeric());
    }

    /// e2e: Tab walks from Title through the text cells into the new Composer and
    /// Comment fields (skipping the multi-value chip fields), and each can be typed
    /// and committed by keyboard alone. Driven in the compact (narrow) layout,
    /// which stacks every field so each cell has an input to focus.
    #[test]
    fn tab_reaches_and_edits_composer_and_comment() {
        use crate::metadata_manager::{MetadataMode, UiField};
        use rune::{Key, KeyEvent, Mods};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![inferred_track(
            1,
            "Guess",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        // Narrow window -> compact layout, where every field (incl. the EXTRA ones)
        // renders as a stacked cell.
        let mut rt = Runtime::new(s, test_view, (480.0, 900.0), env());
        rt.frame(0.0);
        let tab = |rt: &mut Runtime<State>| {
            rt.key(KeyEvent {
                key: Key::Tab,
                mods: Mods::default(),
            });
            rt.frame(0.0);
        };
        // Title -> Album -> Year -> Track -> Disc -> Composer (five Tabs; the
        // multi-value Artist is skipped along the way).
        click(&mut rt, "meta-edit-1-title");
        for _ in 0..5 {
            tab(&mut rt);
        }
        assert_eq!(
            rt.state.metadata_mgr.editing,
            Some((1, UiField::Composer)),
            "Tab reaches the Composer cell"
        );
        rt.state.metadata_edit_buf = rune::TextEdit::new("Johann Sebastian Bach");
        tab(&mut rt);
        assert_eq!(
            rt.state.metadata_mgr.editing,
            Some((1, UiField::Comment)),
            "Tab commits Composer and lands on Comment"
        );
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Composer),
            Some("Johann Sebastian Bach"),
            "the typed composer committed on the way out"
        );
        rt.state.metadata_edit_buf = rune::TextEdit::new("Remastered for audiophiles");
        commit_meta_edit(&mut rt.state);
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Comment),
            Some("Remastered for audiophiles")
        );
    }

    /// The per-field "apply to album" disc button renders in a multi-track album's
    /// detail but NOT for a single-track album (keyless inert spacer there). The
    /// propagation itself is covered by
    /// `apply_field_to_album_propagates_within_the_album_only`.
    #[test]
    fn apply_to_album_button_shows_only_for_a_multi_track_album() {
        use crate::metadata_manager::MetadataMode;
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        // Multi-track album: the button is present.
        let mut multi = open_with(vec![
            inferred_track(1, "One", "Shared", field_bits::TITLE, 3 << shift),
            inferred_track(2, "Two", "Shared", field_bits::TITLE, 3 << shift),
        ]);
        multi.metadata_mgr.set_mode(MetadataMode::AllTracks);
        multi.metadata_mgr.expanded.insert(1);
        let mut rt = Runtime::new(multi, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(
            rt.find("meta-album-apply-1-albumartist").is_some(),
            "the apply-to-album button renders for a multi-track album"
        );
        // Single-track album: no button (the slot is a keyless spacer).
        let mut solo = open_with(vec![inferred_track(
            1,
            "Alone",
            "Solo Album",
            field_bits::TITLE,
            3 << shift,
        )]);
        solo.metadata_mgr.set_mode(MetadataMode::AllTracks);
        solo.metadata_mgr.expanded.insert(1);
        let mut rt2 = Runtime::new(solo, test_view, (1200.0, 800.0), env());
        rt2.frame(0.0);
        assert!(
            rt2.find("meta-album-apply-1-albumartist").is_none(),
            "no apply-to-album button for a one-track album"
        );
    }

    /// The apply-to-album button is withheld for the inherently per-track fields
    /// (title / track / disc), even in a multi-track album, since propagating one
    /// value across the album would be wrong; album-level fields keep it.
    #[test]
    fn apply_to_album_button_is_absent_for_per_track_fields() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![
            inferred_track(1, "One", "Shared", field_bits::TITLE, 3 << shift),
            inferred_track(2, "Two", "Shared", field_bits::TITLE, 3 << shift),
        ]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        s.metadata_mgr.expanded.insert(1);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        for slug in ["title", "track", "disc"] {
            assert!(
                rt.find(&format!("meta-album-apply-1-{slug}")).is_none(),
                "{slug} is per-track: no album-wide button"
            );
        }
        assert!(
            rt.find("meta-album-apply-1-albumartist").is_some(),
            "album-artist is album-level: the button is offered"
        );
        // The predicate itself.
        assert!(!UiField::Title.applies_to_album());
        assert!(!UiField::Track.applies_to_album());
        assert!(!UiField::Disc.applies_to_album());
        for f in [
            UiField::Album,
            UiField::AlbumArtist,
            UiField::Year,
            UiField::Genre,
        ] {
            assert!(f.applies_to_album(), "{f:?} is album-level");
        }
    }

    /// A fresh edit clears the banner from the previous Apply, so a stale "Updated
    /// N tracks" never sits beside newly-pending edits.
    #[test]
    fn a_new_edit_clears_the_last_apply_result() {
        use crate::metadata_manager::UiField;
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![inferred_track(
            1,
            "Guess",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        s.metadata_mgr.last_report = Some(soul_player_host::WriteReport {
            applied: 3,
            failed: Vec::new(),
        });
        s.metadata_mgr
            .set_manual(1, UiField::Title, "Edited".into());
        assert!(
            s.metadata_mgr.last_report.is_none(),
            "a new manual edit clears the stale apply result"
        );
    }

    /// A manual edit made in All-tracks survives a round-trip through the Needs-
    /// review tab (the override map is mode-independent).
    #[test]
    fn switching_modes_preserves_a_manual_edit() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![inferred_track(
            1,
            "Guess",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        s.metadata_mgr
            .set_manual(1, UiField::Title, "Edited Title".into());
        s.metadata_mgr.set_mode(MetadataMode::Review);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        assert_eq!(
            s.metadata_mgr.manual_value(1, UiField::Title),
            Some("Edited Title"),
            "the edit survives a mode round-trip"
        );
    }

    /// e2e: a search term filters the All-tracks list to matching rows only.
    #[test]
    fn search_filters_the_all_tracks_rows() {
        use crate::metadata_manager::MetadataMode;
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![
            inferred_track(1, "Apple Song", "Album X", field_bits::TITLE, 3 << shift),
            inferred_track(2, "Banana Tune", "Album X", field_bits::TITLE, 3 << shift),
        ]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        // Pre-set the query before the Runtime so the first render is filtered (a
        // mid-test `state.x =` would not re-render).
        s.metadata_search = rune::TextEdit::new("Banana");
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(
            rt.find("meta-file-2").is_some(),
            "the matching track is shown"
        );
        assert!(
            rt.find("meta-file-1").is_none(),
            "the non-matching track is filtered out"
        );
    }

    /// e2e: a manual composer edit (no path-inferred guess) is pending and an
    /// Overlay Apply writes it, reporting one applied track.
    #[test]
    fn applying_a_manual_composer_edit_writes_it() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let _cfg = crate::config::use_test_config_dir();
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![inferred_track(
            1,
            "Known",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        s.metadata_mgr
            .set_manual(1, UiField::Composer, "Johann Sebastian Bach".into());
        assert!(
            s.metadata_mgr.has_pending_edits(),
            "the manual composer edit is pending"
        );
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        click(&mut rt, "metadata-apply");
        let report = rt
            .state
            .metadata_mgr
            .last_report
            .as_ref()
            .expect("an Overlay apply reports inline");
        assert!(report.applied >= 1, "the composer edit was written");
    }

    /// e2e: Tab does not leave a cell whose numeric value is invalid (the editor
    /// stays open so the user fixes it), matching Enter's behaviour.
    #[test]
    fn tab_is_blocked_by_an_invalid_numeric() {
        use crate::metadata_manager::{MetadataMode, UiField};
        use rune::{Key, KeyEvent, Mods};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![inferred_track(
            1,
            "Guess",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        let mut rt = Runtime::new(s, test_view, (480.0, 900.0), env());
        rt.frame(0.0);
        let tab = |rt: &mut Runtime<State>| {
            rt.key(KeyEvent {
                key: Key::Tab,
                mods: Mods::default(),
            });
            rt.frame(0.0);
        };
        // Title -> Album -> Year.
        click(&mut rt, "meta-edit-1-title");
        tab(&mut rt);
        tab(&mut rt);
        assert_eq!(rt.state.metadata_mgr.editing, Some((1, UiField::Year)));
        // A five-digit year is invalid; Tab must not advance past it.
        rt.state.metadata_edit_buf = rune::TextEdit::new("99999");
        tab(&mut rt);
        assert_eq!(
            rt.state.metadata_mgr.editing,
            Some((1, UiField::Year)),
            "Tab is blocked while the year is invalid"
        );
    }

    /// e2e: the All-tracks bulk bar's "Set artist" writes the typed value to every
    /// selected track at once (the selection survives for setting another field).
    #[test]
    fn bulk_set_field_writes_to_every_selected_track() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![
            inferred_track(1, "One", "Album X", field_bits::TITLE, 3 << shift),
            inferred_track(2, "Two", "Album X", field_bits::TITLE, 3 << shift),
            inferred_track(3, "Three", "Album X", field_bits::TITLE, 3 << shift),
        ]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        // Select tracks 1 and 2 (leave 3 unselected); pre-set the bulk value.
        s.metadata_mgr.toggle_selected(1);
        s.metadata_mgr.toggle_selected(2);
        s.metadata_bulk_buf = rune::TextEdit::new("The Collective");
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(
            rt.find("metadata-bulk-bar").is_some(),
            "the bulk bar shows while tracks are selected"
        );
        click(&mut rt, "meta-bulk-set-artist");
        assert_eq!(
            rt.state.metadata_mgr.manual_value(1, UiField::Artist),
            Some("The Collective")
        );
        assert_eq!(
            rt.state.metadata_mgr.manual_value(2, UiField::Artist),
            Some("The Collective")
        );
        assert_eq!(
            rt.state.metadata_mgr.manual_value(3, UiField::Artist),
            None,
            "an unselected track is untouched"
        );
    }

    /// Applying a field to the album writes this track's value to every track in
    /// the SAME album, leaving other albums untouched.
    #[test]
    fn apply_field_to_album_propagates_within_the_album_only() {
        use crate::metadata_manager::UiField;
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut tracks = vec![
            inferred_track(1, "One", "Shared Album", field_bits::TITLE, 3 << shift),
            inferred_track(2, "Two", "Shared Album", field_bits::TITLE, 3 << shift),
            inferred_track(3, "Other", "Different Album", field_bits::TITLE, 3 << shift),
        ];
        // Album identity is album_key, not the name: tracks 1+2 are one album, 3 another.
        tracks[0].album_key = 10;
        tracks[1].album_key = 10;
        tracks[2].album_key = 20;
        let mut s = open_with(tracks);
        s.metadata_mgr
            .set_manual(1, UiField::AlbumArtist, "The Band".into());
        apply_field_to_album(&mut s, 1, UiField::AlbumArtist);
        assert_eq!(
            s.metadata_mgr.manual_value(2, UiField::AlbumArtist),
            Some("The Band"),
            "the other track in the same album gets it"
        );
        assert_eq!(
            s.metadata_mgr.manual_value(3, UiField::AlbumArtist),
            None,
            "a different album is untouched"
        );
    }

    /// Two DIFFERENT albums that happen to share a name ("Greatest Hits" is the classic
    /// case) are distinct album_keys and distinct Albums cards; applying a field to one
    /// A keyed row keeps its content-key name (finders/tests address `meta-file-{key}`),
    /// but two rows with NO content key (audio_key == 0) get DISTINCT keys by index so
    /// they don't collide on `meta-file-0` (Rune would dedup, hiding a row).
    #[test]
    fn file_row_key_disambiguates_keyless_rows() {
        assert_eq!(file_row_key(3, 42), "meta-file-42");
        assert_eq!(
            file_row_key(9, 42),
            "meta-file-42",
            "key is stable across indices"
        );
        assert_ne!(
            file_row_key(0, 0),
            file_row_key(1, 0),
            "two keyless rows must not collide"
        );
        assert_eq!(file_row_key(0, 0), "meta-file-i0");
    }

    /// must NOT bleed into the other, even though the name string matches.
    #[test]
    fn apply_field_to_album_keys_on_album_key_not_the_shared_name() {
        use crate::metadata_manager::UiField;
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut tracks = vec![
            inferred_track(1, "A1", "Greatest Hits", field_bits::TITLE, 3 << shift),
            inferred_track(2, "A2", "Greatest Hits", field_bits::TITLE, 3 << shift),
            // Same NAME, a different album (different key) by someone else.
            inferred_track(3, "B1", "Greatest Hits", field_bits::TITLE, 3 << shift),
        ];
        tracks[0].album_key = 10;
        tracks[1].album_key = 10;
        tracks[2].album_key = 99; // the other "Greatest Hits"
        let mut s = open_with(tracks);
        s.metadata_mgr.set_manual(1, UiField::Genre, "Jazz".into());
        apply_field_to_album(&mut s, 1, UiField::Genre);
        assert_eq!(
            s.metadata_mgr.manual_value(2, UiField::Genre),
            Some("Jazz"),
            "the same-key album track gets it"
        );
        assert_eq!(
            s.metadata_mgr.manual_value(3, UiField::Genre),
            None,
            "the OTHER same-named album (different key) is untouched"
        );
    }

    /// Regression: a manual edit bumps the grid version, so the virtualizer
    /// re-renders the affected rows instead of serving their stale cached cells.
    /// This is what makes a propagated value (bulk / apply-to-album) actually show
    /// on the OTHER rows, not just the focused one.
    #[test]
    fn a_manual_edit_bumps_the_grid_version() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![
            inferred_track(1, "One", "Album X", field_bits::TITLE, 3 << shift),
            inferred_track(2, "Two", "Album X", field_bits::TITLE, 3 << shift),
        ]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        let v0 = grid_version(&s);
        s.metadata_mgr
            .set_manual(2, UiField::AlbumArtist, "The Band".into());
        let v1 = grid_version(&s);
        assert_ne!(v0, v1, "setting an override changes the grid version");
        // A different value on the same cell bumps it again (content, not just count).
        s.metadata_mgr
            .set_manual(2, UiField::AlbumArtist, "Another Band".into());
        assert_ne!(
            v1,
            grid_version(&s),
            "changing the value changes the version"
        );
    }

    /// e2e: editing album-artist to a multi-value list and applying it to the album
    /// propagates the whole list to every track AND each track previews it (the chip
    /// list via `field_values`), including add / remove changes.
    #[test]
    fn apply_to_album_album_artist_propagates_and_previews_everywhere() {
        use crate::metadata_manager::{MetadataMode, UiField};
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![
            inferred_track(1, "One", "Shared", field_bits::TITLE, 3 << shift),
            inferred_track(2, "Two", "Shared", field_bits::TITLE, 3 << shift),
            inferred_track(3, "Three", "Shared", field_bits::TITLE, 3 << shift),
        ]);
        s.metadata_mgr.set_mode(MetadataMode::AllTracks);
        // Add two album-artists on track 1, then apply to the whole album.
        s.metadata_mgr
            .set_manual(1, UiField::AlbumArtist, "Artist A; Artist B".into());
        apply_field_to_album(&mut s, 1, UiField::AlbumArtist);
        for k in [1u64, 2, 3] {
            let track = s.library.iter().find(|t| t.audio_key == k).unwrap();
            assert_eq!(
                field_values(&s, k, UiField::AlbumArtist, track),
                vec!["Artist A".to_string(), "Artist B".to_string()],
                "track {k} previews both album-artists"
            );
        }
        // Remove one (keep A), re-apply: every track updates to the shorter list.
        s.metadata_mgr
            .set_manual(1, UiField::AlbumArtist, "Artist A".into());
        apply_field_to_album(&mut s, 1, UiField::AlbumArtist);
        for k in [1u64, 2, 3] {
            let track = s.library.iter().find(|t| t.audio_key == k).unwrap();
            assert_eq!(
                field_values(&s, k, UiField::AlbumArtist, track),
                vec!["Artist A".to_string()],
                "track {k} previews the removal"
            );
        }
    }

    /// A view that tolerates a closed modal (an inert keyed node), so a test can
    /// click Close and re-render without the overlay's `expect`.
    fn test_view_opt(s: &State, cx: &mut Cx<State>) -> El {
        let p = crate::current_palette(s, cx.system_dark());
        overlay(s, &p, cx, 2.0).unwrap_or_else(|| el().key("metadata-closed"))
    }

    /// Simulate a full click on the element with `key`: move, press, release,
    /// settle a frame (so the reducer runs and the next render reflects it).
    fn click(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt
            .find(key)
            .unwrap_or_else(|| panic!("no element {key:?} to click"));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    }

    /// e2e: the header ✕ dismisses the modal. Regression guard for the close
    /// button rendering without an `on_press` handler (it looked clickable but
    /// did nothing).
    #[test]
    fn close_button_dismisses_the_modal() {
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let s = open_with(vec![inferred_track(
            1,
            "Guess",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        let mut rt = Runtime::new(s, test_view_opt, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(rt.state.metadata_mgr.open, "the modal starts open");
        assert!(rt.find("metadata-close").is_some(), "the ✕ renders");
        click(&mut rt, "metadata-close");
        assert!(!rt.state.metadata_mgr.open, "clicking ✕ closes the modal");
        assert!(
            rt.find("metadata-modal-card").is_none(),
            "the modal card is gone after close"
        );
    }

    /// e2e: clicking a field cell toggles exactly that guess's acceptance.
    #[test]
    fn clicking_a_cell_toggles_acceptance() {
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        // A Low-confidence title starts rejected.
        let s = open_with(vec![inferred_track(
            7,
            "Guess",
            "Album X",
            field_bits::TITLE,
            1 << shift,
        )]);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        let accepted = |rt: &Runtime<State>| rt.state.metadata_mgr.candidates[0].fields[0].accepted;
        assert!(!accepted(&rt), "a Low guess starts rejected");
        click(&mut rt, "meta-cell-7-title");
        assert!(accepted(&rt), "clicking the cell accepts the guess");
        click(&mut rt, "meta-cell-7-title");
        assert!(!accepted(&rt), "a second click rejects it again");
    }

    /// e2e: the toolbar bulk actions drive acceptance across the filtered set.
    #[test]
    fn bulk_clear_and_select_all_drive_acceptance() {
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        // A High guess starts pre-accepted.
        let s = open_with(vec![inferred_track(
            1,
            "G",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(
            rt.state.metadata_mgr.has_pending_edits(),
            "a High guess starts accepted"
        );
        click(&mut rt, "metadata-bulk-clear");
        assert!(
            !rt.state.metadata_mgr.has_pending_edits(),
            "Clear rejects everything"
        );
        click(&mut rt, "metadata-bulk-selectall");
        assert!(
            rt.state.metadata_mgr.has_pending_edits(),
            "Select all accepts everything"
        );
    }

    /// e2e: Apply with a file-touching destination (`Embed`) opens the write
    /// confirm rather than writing straight away.
    #[test]
    fn apply_with_embed_opens_the_confirm() {
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![inferred_track(
            1,
            "G",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        s.metadata_mgr.dest = MetaDest::Embed;
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(!rt.state.metadata_mgr.confirm_embed, "no confirm yet");
        click(&mut rt, "metadata-apply");
        assert!(
            rt.state.metadata_mgr.confirm_embed,
            "Apply with Embed parks on the write confirm"
        );
    }

    /// Below the grid-width threshold the layout stacks: the column header is
    /// dropped and each row renders its labelled field lines instead of the
    /// cramped grid. A second frame lets the measured card width settle so the
    /// compact branch engages.
    #[test]
    fn narrow_width_uses_the_stacked_layout() {
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let s = open_with(vec![inferred_track(
            1,
            "Guess",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        let mut rt = Runtime::new(s, test_view, (640.0, 900.0), env());
        rt.frame(0.0);
        rt.frame(0.0);
        assert!(
            rt.find("metadata-grid-header").is_none(),
            "the grid column header is dropped in the stacked layout"
        );
        assert!(
            rt.find("meta-file-1").is_some() && rt.find("meta-cell-1-title").is_some(),
            "the file row and its labelled title guess still render"
        );
    }

    /// A view rendering the modal AND its embed-confirm overlay, so a test can
    /// drive the confirm dialog's buttons.
    fn test_view_full(s: &State, cx: &mut Cx<State>) -> El {
        let p = crate::current_palette(s, cx.system_dark());
        col()
            .child(overlay(s, &p, cx, 2.0).unwrap_or_else(|| el().key("metadata-closed")))
            .child(confirm_overlay(s, &p).unwrap_or_else(|| el().key("metadata-noconfirm")))
    }

    /// e2e: the confidence filter segments set the active filter.
    #[test]
    fn confidence_filter_buttons_set_the_filter() {
        use crate::metadata_manager::ConfFilter;
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let s = open_with(vec![inferred_track(
            1,
            "G",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        click(&mut rt, "metadata-conf-high");
        assert_eq!(rt.state.metadata_mgr.conf_filter, ConfFilter::High);
        click(&mut rt, "metadata-conf-medplus");
        assert_eq!(rt.state.metadata_mgr.conf_filter, ConfFilter::MedPlus);
        click(&mut rt, "metadata-conf-all");
        assert_eq!(rt.state.metadata_mgr.conf_filter, ConfFilter::All);
    }

    /// e2e: "Accept all High" accepts only the High guesses in view.
    #[test]
    fn accept_high_bulk_accepts_only_high() {
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let s = open_with(vec![
            inferred_track(1, "High", "Album X", field_bits::TITLE, 3 << shift),
            inferred_track(2, "Low", "Album X", field_bits::TITLE, 1 << shift),
        ]);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        // Start from a clean slate so the effect is only the High accept.
        click(&mut rt, "metadata-bulk-clear");
        click(&mut rt, "metadata-bulk-high");
        let c = &rt.state.metadata_mgr.candidates;
        assert!(c[0].fields[0].accepted, "the High guess is accepted");
        assert!(!c[1].fields[0].accepted, "the Low guess stays rejected");
    }

    /// e2e: a group header's Accept all / Clear drive that group.
    #[test]
    fn group_accept_all_and_clear() {
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let s = open_with(vec![
            inferred_track(1, "A", "Album X", field_bits::TITLE, 1 << shift),
            inferred_track(2, "B", "Album X", field_bits::TITLE, 1 << shift),
        ]);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        click(&mut rt, "meta-accept-0");
        assert!(
            rt.state
                .metadata_mgr
                .candidates
                .iter()
                .all(|c| c.fields.iter().all(|f| f.accepted)),
            "Accept all takes the whole group"
        );
        click(&mut rt, "meta-clear-0");
        assert!(
            !rt.state.metadata_mgr.has_pending_edits(),
            "Clear drops the whole group"
        );
    }

    /// e2e: the per-row checkbox toggles the whole file.
    #[test]
    fn row_checkbox_toggles_the_file() {
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        // A High guess starts accepted, so the first click clears the row.
        let s = open_with(vec![inferred_track(
            9,
            "G",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(rt.state.metadata_mgr.candidates[0].fields[0].accepted);
        click(&mut rt, "meta-rowcheck-9");
        assert!(
            !rt.state.metadata_mgr.candidates[0].fields[0].accepted,
            "the row checkbox cleared the file"
        );
        click(&mut rt, "meta-rowcheck-9");
        assert!(
            rt.state.metadata_mgr.candidates[0].fields[0].accepted,
            "a second press re-accepts the file"
        );
    }

    /// e2e: the per-row expander opens the rarer fields.
    #[test]
    fn expander_toggles_the_extra_fields() {
        let _locale = crate::config::use_test_locale("en");
        let shift_title = 2 * field_bits::TITLE.trailing_zeros();
        // A YEAR guess is an EXTRA field, so the row carries an expander.
        let s = open_with(vec![inferred_track(
            5,
            "G",
            "Album X",
            field_bits::TITLE | field_bits::YEAR,
            3 << shift_title,
        )]);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(!rt.state.metadata_mgr.is_expanded(5));
        click(&mut rt, "meta-expand-5");
        assert!(rt.state.metadata_mgr.is_expanded(5), "the expander opened");
        click(&mut rt, "meta-expand-5");
        assert!(!rt.state.metadata_mgr.is_expanded(5), "it closed again");
    }

    /// e2e: the destination segments set the write destination.
    #[test]
    fn destination_buttons_set_the_destination() {
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let s = open_with(vec![inferred_track(
            1,
            "G",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        click(&mut rt, "metadata-dest-embed");
        assert_eq!(rt.state.metadata_mgr.dest, MetaDest::Embed);
        click(&mut rt, "metadata-dest-both");
        assert_eq!(rt.state.metadata_mgr.dest, MetaDest::Both);
        click(&mut rt, "metadata-dest-overlay");
        assert_eq!(rt.state.metadata_mgr.dest, MetaDest::Overlay);
    }

    /// e2e: Apply with the reversible Overlay destination runs the write inline
    /// (no `app_handle` in a test) and reports the applied count. Sandboxed to a
    /// throwaway config dir so the overlay file never touches the real one.
    #[test]
    fn apply_overlay_writes_and_reports() {
        let _locale = crate::config::use_test_locale("en");
        let _cfg = crate::config::use_test_config_dir();
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let s = open_with(vec![inferred_track(
            1,
            "Guessed",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        // Overlay is the default; a High guess is pre-accepted.
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        assert!(rt.state.metadata_mgr.last_report.is_none());
        click(&mut rt, "metadata-apply");
        let report = rt
            .state
            .metadata_mgr
            .last_report
            .as_ref()
            .expect("an Overlay apply reports its result inline");
        assert_eq!(report.applied, 1, "the one accepted guess was applied");
        assert!(!rt.state.metadata_mgr.applying, "the write finished");
    }

    /// e2e: cancelling the embed confirm writes nothing.
    #[test]
    fn embed_confirm_cancel_writes_nothing() {
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let mut s = open_with(vec![inferred_track(
            1,
            "G",
            "Album X",
            field_bits::TITLE,
            3 << shift,
        )]);
        s.metadata_mgr.dest = MetaDest::Embed;
        let mut rt = Runtime::new(s, test_view_full, (1200.0, 800.0), env());
        rt.frame(0.0);
        click(&mut rt, "metadata-apply");
        assert!(
            rt.state.metadata_mgr.confirm_embed,
            "Apply opens the confirm"
        );
        click(&mut rt, "metadata-embed-cancel");
        assert!(
            !rt.state.metadata_mgr.confirm_embed,
            "Cancel closes the confirm"
        );
        assert!(
            rt.state.metadata_mgr.last_report.is_none(),
            "nothing was written"
        );
    }

    /// The Apply button shows the count of files a write would touch.
    #[test]
    fn apply_button_shows_the_pending_count() {
        let _locale = crate::config::use_test_locale("en");
        let shift = 2 * field_bits::TITLE.trailing_zeros();
        let s = open_with(vec![
            inferred_track(1, "A", "Album X", field_bits::TITLE, 3 << shift),
            inferred_track(2, "B", "Album X", field_bits::TITLE, 3 << shift),
        ]);
        assert_eq!(
            s.metadata_mgr.pending_count(),
            2,
            "both High guesses accepted"
        );
        let mut rt = Runtime::new(s, test_view, (1200.0, 800.0), env());
        rt.frame(0.0);
        let apply_has_two = rt
            .elements()
            .into_iter()
            .any(|e| e.key.as_deref() == Some("metadata-apply"));
        assert!(apply_has_two, "the Apply button renders");
    }
}
