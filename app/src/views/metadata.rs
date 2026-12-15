//! The Metadata Manager's full-window review view ("Fix Tags"): the library's
//! path-inferred / unresolved tracks as a virtualized, scrollable list of review
//! candidates grouped by folder/album, each candidate showing its inferred fields
//! (`current -> guessed`) with a confidence chip and a per-field accept checkbox.
//!
//! It renders the candidates derived by
//! [`crate::metadata_manager::MetadataManager::rebuild`] and lets the user toggle
//! each guess's acceptance ([`toggle_field`](crate::metadata_manager::MetadataManager::toggle_field),
//! and the group-scoped [`set_group_accepted`](crate::metadata_manager::MetadataManager::set_group_accepted)),
//! then choose a write destination and Apply the accepted guesses (task C3): the
//! header carries a themed destination picker (`Overlay` / `Embed into files` /
//! `Both`) and an Apply button that collects
//! [`pending_edits`](crate::metadata_manager::MetadataManager::pending_edits) and
//! hands them to the host write seam (via `crate::request_metadata_apply`), gating
//! the file-touching destinations behind a confirm ([`confirm_overlay`]). The
//! last batch's result shows back in the header. The editable filename->tag
//! pattern input is still out of scope for v1 (core auto-infers it).
#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rune::{Color, Cursor, Cx, El, GrowthSpec, ScrollSpec, col, el, icon, row, text};

use soul_player_host::{MetaDest, WriteReport};

use crate::State;
use crate::metadata_manager::{Candidate, Conf, FieldGuess, UiField};
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::dialog;
use crate::views::icons;
use crate::views::scrollbar;

/// A candidate card's estimated height (title + a couple of field rows + padding),
/// the stride `virtual_rows` windows by until rows are measured. Group headers are
/// shorter; the single estimate is fine, the list measures real heights after.
const CARD_EST_H: f32 = 132.0;

/// One flat entry in the virtualized review list. The list is a sequence of
/// folder/album group headers each followed by that group's candidate cards; the
/// header carries the candidate indices it spans, so its "accept all / none" acts
/// on that group alone (see [`MetadataManager::set_group_accepted`]).
enum MetaRow {
    /// A folder/album group header: its display label and the indices (into
    /// `State::metadata_mgr.candidates`) of the candidates it groups.
    Group { label: String, indices: Rc<[usize]> },
    /// One candidate card: its index into `candidates` (for the toggle handlers)
    /// and its stable `audio_key` (for the row key).
    Candidate { idx: usize, audio_key: u64 },
}

/// Flatten the review session into grouped rows: candidates clustered by album
/// (the "folder/album" the review is grouped under), in first-seen library order,
/// each cluster preceded by a group header. `TrackView` carries the album but a
/// [`Candidate`] does not, so the album is looked up once per build from the live
/// library by the candidate's stable `audio_key`.
fn build_rows(s: &State) -> Vec<MetaRow> {
    let cands = &s.metadata_mgr.candidates;
    if cands.is_empty() {
        return Vec::new();
    }
    let unknown = || t!("library.unknown").to_string();
    // The album name for each candidate's `audio_key` (one pass over the library;
    // only candidate keys are kept, so the map is candidate-sized, not library-sized).
    let keys: HashSet<u64> = cands.iter().map(|c| c.audio_key).collect();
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
    // Group candidate indices by album, preserving first-seen (candidate) order.
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (ci, c) in cands.iter().enumerate() {
        let album = album_by_key
            .get(&c.audio_key)
            .cloned()
            .unwrap_or_else(unknown);
        if !groups.contains_key(&album) {
            order.push(album.clone());
        }
        groups.entry(album).or_default().push(ci);
    }
    let mut rows = Vec::with_capacity(order.len() + cands.len());
    for album in order {
        let indices = groups.remove(&album).unwrap_or_default();
        let indices_rc: Rc<[usize]> = indices.clone().into();
        rows.push(MetaRow::Group {
            label: album,
            indices: indices_rc,
        });
        for ci in indices {
            rows.push(MetaRow::Candidate {
                idx: ci,
                audio_key: cands[ci].audio_key,
            });
        }
    }
    rows
}

/// The Metadata Manager review page: a fixed header (title + summary + a disabled
/// Apply placeholder) over a virtualized, scrollable list of candidate cards
/// grouped by folder/album. `cx`/`scale` are part of the shared full-window page
/// signature; this page needs neither (its list is a plain vertical column).
pub(crate) fn page(s: &State, p: &Palette, _cx: &Cx<State>, _scale: f32) -> El {
    let rows = build_rows(s);
    let n = s.metadata_mgr.candidates.len();

    let dest = s.metadata_mgr.dest;
    let applying = s.metadata_mgr.applying;
    // Apply is enabled only when at least one guess is accepted and no batch is in
    // flight (so a double-press can't fire twice). `has_pending_edits` is the cheap
    // predicate; it avoids allocating the whole edit batch every frame.
    let apply_enabled = s.metadata_mgr.has_pending_edits() && !applying;
    let apply_label = if applying {
        t!("metadata.applying").to_string()
    } else {
        t!("metadata.apply").to_string()
    };

    let mut header = col()
        .key("metadata-header")
        .px(space::PANE)
        .pt(space::PANE)
        .gap(space::SM)
        .child(
            col()
                .gap(space::XXS)
                .child(
                    text(t!("metadata.title").to_string())
                        .font(type_::HEADING)
                        .color(p.fg),
                )
                .child(
                    text(t!("metadata.summary", count => n).to_string())
                        .font(type_::BODY)
                        .color(p.text_secondary),
                ),
        )
        // The write-destination picker + a line describing the selected choice (so
        // Embed is clearly labelled as writing to the user's files).
        .child(
            col()
                .key("metadata-dest-block")
                .gap(space::XXS)
                .child(
                    text(t!("metadata.dest.label").to_string())
                        .font(type_::CAPTION)
                        .color(p.text_secondary),
                )
                .child(dest_control(p, dest))
                .child(
                    text(dest_hint(dest))
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .wrap(),
                ),
        )
        .child(
            row()
                .key("metadata-actions")
                .center_y()
                .gap(space::SM)
                .flex_wrap()
                .child(dialog::button(
                    "metadata-apply",
                    apply_label,
                    true,
                    apply_enabled,
                    p,
                    crate::request_metadata_apply,
                )),
        );

    // The outcome of the last applied batch (applied count + any failures).
    if let Some(report) = &s.metadata_mgr.last_report {
        header = header.child(result_panel(p, report));
    }

    let body: El = if rows.is_empty() {
        col()
            .key("metadata-empty")
            .grow(1.0)
            .min_h(0.0)
            .center()
            .child(
                text(t!("metadata.empty").to_string())
                    .font(type_::ITEM)
                    .color(p.text_secondary),
            )
    } else {
        let pal = *p;
        let count = rows.len();
        let rows_rc: Rc<[MetaRow]> = rows.into();
        let key_rows = rows_rc.clone();
        let build_rows_rc = rows_rc;
        let list = col()
            .key("metadata-rows")
            .role("list")
            .gap(space::SM)
            .growth(GrowthSpec::default())
            .virtual_rows(
                count,
                CARD_EST_H,
                move |_s: &State, i: usize| match &key_rows[i] {
                    // Candidate rows key by their stable audio_key (the task's
                    // contract); group headers key by their flat position.
                    MetaRow::Group { .. } => Cow::Owned(format!("meta-group-{i}")),
                    MetaRow::Candidate { audio_key, .. } => {
                        Cow::Owned(format!("meta-cand-{audio_key}"))
                    }
                },
                move |s: &State, i: usize| match &build_rows_rc[i] {
                    MetaRow::Group { label, indices } => {
                        group_header(&pal, label.clone(), indices.clone(), i)
                    }
                    MetaRow::Candidate { idx, audio_key } => {
                        match s.metadata_mgr.candidates.get(*idx) {
                            Some(c) => candidate_card(&pal, *idx, *audio_key, c),
                            // Defensive: the snapshot indexes the live candidate
                            // list; a mismatch yields an inert keyed placeholder.
                            None => el().key(format!("meta-cand-{audio_key}")),
                        }
                    }
                },
            )
            // The row set changes only when the candidate list is rebuilt (on
            // navigation into the Manager); versioning by its length lets a mere
            // re-commit (a toggle, a playback tick) skip re-keying every row.
            .virtual_rows_version(s.metadata_mgr.candidates.len());
        scrollbar::attach_managed(
            col()
                .key("metadata-scroll")
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(20.0)
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .px(space::PANE)
                .child(list)
                // A bottom gutter so the last card clears the window edge (a fixed
                // sibling below the virtualized list, as the genre/album lists do).
                .child(el().key("metadata-bottom-pad").h(space::XXL)),
            "metadata-scroll",
            "metadata-scrollbar",
            p,
        )
    };

    col()
        .key("metadata")
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(header)
        .child(body)
}

/// The write-destination picker: a themed segmented control over the three
/// [`MetaDest`] choices, bound to `s.metadata_mgr.dest`. `Overlay` is the safe,
/// reversible default; `Embed`/`Both` write the user's files (gated behind a
/// confirm at Apply time). Each segment is a focusable, labelled button.
fn dest_control(p: &Palette, dest: MetaDest) -> El {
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
            p,
        ))
        .child(dest_option(
            "metadata-dest-embed",
            t!("metadata.dest.embed").to_string(),
            MetaDest::Embed,
            dest,
            p,
        ))
        .child(dest_option(
            "metadata-dest-both",
            t!("metadata.dest.both").to_string(),
            MetaDest::Both,
            dest,
            p,
        ))
}

/// One segment of the destination picker: filled with the primary when it is the
/// current choice, a quiet hoverable button otherwise. Pressing it selects that
/// destination.
fn dest_option(key: &str, label: String, this: MetaDest, current: MetaDest, p: &Palette) -> El {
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

/// The one-line description of the selected destination, making clear which
/// choices touch the user's files (and that a `.bak` is kept when they do).
fn dest_hint(dest: MetaDest) -> String {
    match dest {
        MetaDest::Overlay => t!("metadata.dest.hintOverlay"),
        MetaDest::Embed => t!("metadata.dest.hintEmbed"),
        MetaDest::Both => t!("metadata.dest.hintBoth"),
    }
    .to_string()
}

/// The outcome of the last applied batch: the applied count over the per-file
/// failures (if any). Shown in the header once an Apply has run.
fn result_panel(p: &Palette, report: &WriteReport) -> El {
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
            panel = panel.child(
                text(format!("{key}: {reason}"))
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
/// (`Embed`/`Both`): an Apply with one of those destinations opens this instead
/// of writing, so a file-touching batch always takes an explicit confirm.
/// `Overlay` is reversible and never reaches here. `None` when it is not open.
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

/// A folder/album group header: the album label and a group-scoped "accept all /
/// clear" pair acting only on that group's candidates (via
/// [`MetadataManager::set_group_accepted`]). `i` is the row's flat position (its key).
fn group_header(p: &Palette, label: String, indices: Rc<[usize]>, i: usize) -> El {
    let accept_idx = indices.clone();
    let clear_idx = indices;
    row()
        .key(format!("meta-group-{i}"))
        .center_y()
        .gap(space::SM)
        .min_w(0.0)
        .pt(space::SM)
        .child(
            text(label)
                .font(type_::ITEM_STRONG)
                .color(p.fg)
                .grow(1.0)
                .truncate(),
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

/// One candidate card: the review label (its `display_path`) over a row per
/// inferred field. `ci` is the candidate's index (for the toggle handlers),
/// `audio_key` keys the card and its field controls.
fn candidate_card(p: &Palette, ci: usize, audio_key: u64, c: &Candidate) -> El {
    let mut card = col()
        .key(format!("meta-cand-{audio_key}"))
        .fill(p.card)
        .radius(radius::MD)
        .padding(space::MD)
        .gap(space::SM)
        .min_w(0.0)
        .child(
            text(c.display_path.clone())
                .font(type_::ITEM_STRONG)
                .color(p.fg)
                .truncate(),
        );
    for (fi, g) in c.fields.iter().enumerate() {
        card = card.child(field_row(p, audio_key, ci, fi, g));
    }
    card
}

/// One inferred field's review row: the accept checkbox, the field name over its
/// `current -> guessed` line, and a confidence chip. The checkbox toggles exactly
/// this field's acceptance ([`MetadataManager::toggle_field`]).
fn field_row(p: &Palette, audio_key: u64, ci: usize, fi: usize, g: &FieldGuess) -> El {
    let name = field_label(g.field);
    let current = g
        .current
        .clone()
        .unwrap_or_else(|| t!("metadata.none").to_string());
    let guessed = g
        .guessed
        .clone()
        .unwrap_or_else(|| t!("metadata.none").to_string());

    // The accept checkbox: filled with a check when accepted, a hollow box when not.
    let mut check = el()
        .key(format!("meta-check-{audio_key}-{fi}"))
        .role("checkbox")
        .label(name.clone())
        .focusable(true)
        .w(18.0)
        .h(18.0)
        .radius(radius::XS)
        .center()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| s.metadata_mgr.toggle_field(ci, fi));
    check = if g.accepted {
        check
            .fill(p.primary)
            .child(icon(&icons::CHECK, 14.0).color(p.bg))
    } else {
        check
            .border(1.0, p.border)
            .hover(p.fg.alpha(fx::HOVER))
            .press(p.fg.alpha(fx::PRESS))
    };

    let (chip_label, chip_fill, chip_fg) = conf_style(p, g.confidence);
    let chip = el()
        .key(format!("meta-conf-{audio_key}-{fi}"))
        .px(space::XS)
        .py(space::XXS)
        .radius(radius::XS)
        .fill(chip_fill)
        .child(text(chip_label).font(type_::CAPTION).color(chip_fg));

    row()
        .key(format!("meta-fieldrow-{audio_key}-{fi}"))
        .center_y()
        .gap(space::SM)
        .min_w(0.0)
        .child(check)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(space::XXS)
                .child(text(name).font(type_::CAPTION).color(p.text_secondary))
                .child(
                    text(format!("{current} -> {guessed}"))
                        .font(type_::ITEM)
                        .color(p.fg)
                        .truncate(),
                ),
        )
        .child(chip)
}

/// A confidence chip's label and colours: High on the primary, Medium on the
/// accent, Low (and the unexpected `None`) on the muted surface.
fn conf_style(p: &Palette, c: Conf) -> (String, Color, Color) {
    match c {
        Conf::High => (t!("metadata.confHigh").to_string(), p.primary, p.bg),
        Conf::Med => (t!("metadata.confMed").to_string(), p.accent, p.bg),
        Conf::Low | Conf::None => (t!("metadata.confLow").to_string(), p.muted, p.fg),
    }
}

/// The localized label for one editable field.
fn field_label(f: UiField) -> String {
    match f {
        UiField::Title => t!("metadata.field.title"),
        UiField::Artist => t!("metadata.field.artist"),
        UiField::Album => t!("metadata.field.album"),
        UiField::AlbumArtist => t!("metadata.field.albumArtist"),
        UiField::Year => t!("metadata.field.year"),
        UiField::Track => t!("metadata.field.track"),
        UiField::Disc => t!("metadata.field.disc"),
    }
    .to_string()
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

    fn test_view(s: &State, cx: &mut Cx<State>) -> El {
        let p = crate::current_palette(s, cx.system_dark());
        page(s, &p, cx, 2.0)
    }

    /// The Apply button's own opacity (1.0 enabled, dimmed when disabled), read off
    /// the rendered element tree.
    fn apply_opacity(rt: &Runtime<State>) -> Option<f32> {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("metadata-apply"))
            .map(|e| e.opacity)
    }

    /// The review page renders a candidate card per flagged track (keyed by
    /// `audio_key`), a per-field accept checkbox that is focusable with a
    /// `checkbox` role, and a folder/album group header. Guards both the render
    /// contract and the a11y requirement (every control labelled + roled).
    #[test]
    fn metadata_page_renders_candidates_with_accept_toggles() {
        let _locale = crate::config::use_test_locale("en");
        let shift_title = 2 * field_bits::TITLE.trailing_zeros();

        let mut s = State::new(PlayerHandle::offline());
        s.library = vec![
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
        ];
        s.metadata_mgr.rebuild(&s.library);
        s.route = crate::Route::Metadata;

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);

        // A card per candidate, keyed by its stable audio_key.
        assert!(
            rt.find("meta-cand-1").is_some(),
            "the first candidate card renders"
        );
        assert!(
            rt.find("meta-cand-2").is_some(),
            "the second candidate card renders"
        );

        // The accept checkboxes are focusable controls with a checkbox role.
        let checks: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("meta-check-"))
            })
            .collect();
        assert!(!checks.is_empty(), "per-field accept checkboxes render");
        assert!(
            checks.iter().all(|e| e.focusable && e.role == "checkbox"),
            "each checkbox is keyboard-focusable with a checkbox role"
        );

        // Both tracks share one album, so one group header (with its accept-all
        // affordance) renders.
        assert!(
            rt.find("meta-group-0").is_some(),
            "the album group header renders"
        );
        assert!(
            rt.find("meta-accept-0").is_some(),
            "the group's accept-all control renders"
        );
    }

    /// Apply is disabled (dimmed) while nothing is accepted and enabled once a
    /// guess is accepted, so the write can only run when there is something to write.
    #[test]
    fn apply_button_enables_only_when_a_guess_is_accepted() {
        let _locale = crate::config::use_test_locale("en");
        let shift_title = 2 * field_bits::TITLE.trailing_zeros();
        let env = || Env {
            system_dark: true,
            scale: 2.0,
        };

        // A single Low-confidence guess starts rejected, so Apply is disabled.
        let mut s = State::new(PlayerHandle::offline());
        s.library = vec![inferred_track(
            1,
            "Guess",
            "Album X",
            field_bits::TITLE,
            1 << shift_title,
        )];
        s.metadata_mgr.rebuild(&s.library);
        s.route = crate::Route::Metadata;
        assert!(
            !s.metadata_mgr.has_pending_edits(),
            "a Low-confidence guess starts rejected"
        );
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env());
        rt.frame(0.0);
        let disabled = apply_opacity(&rt).expect("the Apply button renders");
        assert!(
            disabled < 0.9,
            "Apply is dimmed/disabled with nothing accepted, got {disabled}"
        );

        // Accept the guess: Apply enables.
        let mut s2 = State::new(PlayerHandle::offline());
        s2.library = vec![inferred_track(
            1,
            "Guess",
            "Album X",
            field_bits::TITLE,
            1 << shift_title,
        )];
        s2.metadata_mgr.rebuild(&s2.library);
        s2.metadata_mgr.accept_all();
        s2.route = crate::Route::Metadata;
        assert!(s2.metadata_mgr.has_pending_edits());
        let mut rt2 = Runtime::new(s2, test_view, (1100.0, 720.0), env());
        rt2.frame(0.0);
        let enabled = apply_opacity(&rt2).expect("the Apply button renders");
        assert!(
            enabled > 0.9,
            "Apply is enabled once a guess is accepted, got {enabled}"
        );
    }

    /// With no flagged tracks the page shows its empty state, not a list.
    #[test]
    fn metadata_page_shows_the_empty_state_when_nothing_needs_review() {
        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(PlayerHandle::offline());
        // A fully-tagged track is never a candidate.
        s.library = vec![inferred_track(1, "Tagged", "Album", 0, 0)];
        s.metadata_mgr.rebuild(&s.library);
        s.route = crate::Route::Metadata;

        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);

        assert!(
            rt.find("metadata-empty").is_some(),
            "the empty state renders when there are no candidates"
        );
        assert!(
            rt.find("meta-cand-1").is_none(),
            "a fully-tagged track produces no candidate card"
        );
    }
}
