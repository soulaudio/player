//! The "Listening History" settings card (Music Data tab, Stage A): a local,
//! opt-in play log. Covers the enable toggle, a remote-share sub-toggle (not
//! yet consumed, see Stage B's sync path), a retention picker, a lifetime
//! summary, and Clear / Export actions. The handlers themselves live in
//! `main.rs` (`set_history_enabled`, `set_history_retention`, ...), this file
//! only renders.
#![forbid(unsafe_code)]

use rune::{Cursor, El, FileDialogOptions, Tx, col, el, row, text};

use super::{card, heading, switch_row};
use crate::State;
use crate::theme::Palette;
use crate::ui::{radius, space, type_};
use crate::views::dialog;
use crate::views::dropdown;

/// The key identifying the retention dropdown's open state + panel anchor.
pub(super) const HISTORY_RETENTION: &str = "history-retention";

/// `(token, label)` retention choices for the dropdown panel: keep forever, or
/// prune anything older than 6 months / 1 year / 2 years (see
/// `State::history_retention_cutoff`, which these tokens feed).
pub(super) fn retention_options() -> Vec<(String, String)> {
    vec![
        (
            "off".to_string(),
            t!("settings.history.retentionOff").to_string(),
        ),
        (
            "6m".to_string(),
            t!("settings.history.retention6m").to_string(),
        ),
        (
            "1y".to_string(),
            t!("settings.history.retention1y").to_string(),
        ),
        (
            "2y".to_string(),
            t!("settings.history.retention2y").to_string(),
        ),
    ]
}

/// The human label for a stored retention token, "off" (or anything
/// unrecognised) reading as "Forever".
fn retention_label(token: &str) -> String {
    match token {
        "6m" => t!("settings.history.retention6m").to_string(),
        "1y" => t!("settings.history.retention1y").to_string(),
        "2y" => t!("settings.history.retention2y").to_string(),
        _ => t!("settings.history.retentionOff").to_string(),
    }
}

/// Lifetime summary: three plain secondary-colour text rows (plays, listening
/// time, distinct tracks), reusing the albums page's "1 h 23 min" formatter so
/// the wording matches elsewhere in the app.
fn summary_rows(totals: &soul_audio_history::Totals, p: &Palette) -> El {
    let time = crate::views::albums::fmt_total_dur(totals.listened_ms as f64 / 1000.0);
    col()
        .key("history-summary")
        .gap(space::XXS)
        .child(
            text(t!("settings.history.summaryPlays", n => totals.plays).to_string())
                .key("history-summary-plays")
                .font(type_::BODY)
                .color(p.text_secondary),
        )
        .child(
            text(t!("settings.history.summaryTime", time => time).to_string())
                .key("history-summary-time")
                .font(type_::BODY)
                .color(p.text_secondary),
        )
        .child(
            text(t!("settings.history.summaryTracks", n => totals.distinct_tracks).to_string())
                .key("history-summary-tracks")
                .font(type_::BODY)
                .color(p.text_secondary),
        )
}

/// The retention picker: a caption label over the dropdown trigger, mirroring
/// the managed-library template picker's caption-over-trigger layout.
fn retention_section(p: &Palette) -> El {
    let token = crate::config::load_history_retention();
    col()
        .w_full()
        .gap(space::XS)
        .child(
            text(t!("settings.history.retention").to_string())
                .key("history-retention-caption")
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
        .child(dropdown::trigger(
            HISTORY_RETENTION,
            retention_label(&token),
            t!("settings.history.retention").to_string(),
            p,
        ))
}

/// The "Export" action: opens the native save-file dialog (the app's one way
/// to write an arbitrary file, see `export_eq`/`export_profile`'s identical
/// `tx.save_file` use), then hands the chosen path to `crate::export_history`.
fn export_button(p: &Palette) -> El {
    el().key("history-export")
        .role("button")
        .label(t!("settings.history.export").to_string())
        .focusable(true)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .fill(p.muted)
        .center()
        .cursor(Cursor::Pointer)
        .child(text(t!("settings.history.export").to_string()).color(p.fg))
        .on_press_tx(|_s: &mut State, tx: &mut Tx| {
            tx.save_file(
                FileDialogOptions {
                    title: t!("settings.history.export").to_string(),
                    file_name: Some("soul-audio-player-history.json".to_string()),
                    ..Default::default()
                }
                .filter("JSON", &["json"]),
                move |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        crate::export_history(s, &path);
                    }
                },
            );
        })
}

/// The "Clear history" action: a destructive-looking (danger-outline) button
/// that opens the confirm, mirroring the About tab's "Uninstall" button.
fn clear_button(p: &Palette) -> El {
    el().key("history-clear-open")
        .role("button")
        .label(t!("settings.history.clear").to_string())
        .focusable(true)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .fill(p.bg)
        .border(1.0, p.danger)
        .center()
        .cursor(Cursor::Pointer)
        .child(text(t!("settings.history.clear").to_string()).color(p.danger))
        .on_press(crate::request_clear_history)
}

/// The "Listening History" settings card (Music Data tab): the enable toggle,
/// a remote-share sub-toggle, retention, a lifetime summary, and Clear /
/// Export actions.
pub(super) fn listening_history_card(s: &State, p: &Palette) -> El {
    let enabled = s.history.enabled();
    let totals = s.listening_totals();
    // The share switch reads "on" only when BOTH the stored preference is on
    // AND recording itself is on: with the master off, it renders in
    // `switch_row`'s own off/muted fill, no separate disabled styling needed.
    let share_on = crate::config::load_history_share_servers() && enabled;

    card("history-card", p)
        .child(heading(
            t!("settings.history.title").to_string(),
            t!("settings.history.desc").to_string(),
            p,
        ))
        .child(switch_row(
            "history-enabled",
            t!("settings.history.enable").to_string(),
            t!("settings.history.enableDesc").to_string(),
            enabled,
            true, // the master toggle is always interactive
            |s: &mut State| crate::set_history_enabled(s, !s.history.enabled()),
            p,
        ))
        .child(switch_row(
            "history-share",
            t!("settings.history.share").to_string(),
            t!("settings.history.shareDesc").to_string(),
            // Gated by the master "Record history" toggle: inert (not pressable) while recording
            // is off, so a press can't silently flip the stored share preference with no visible
            // change (the switch renders off regardless while the master is off).
            share_on,
            enabled,
            |s: &mut State| {
                crate::set_history_share_servers(s, !crate::config::load_history_share_servers());
            },
            p,
        ))
        .child(retention_section(p))
        .child(summary_rows(&totals, p))
        .child(
            row()
                .key("history-actions")
                .gap(space::SM)
                .items_center()
                .flex_wrap()
                .child(export_button(p))
                .child(clear_button(p)),
        )
}

/// The clear-confirm overlay: what Clear is about to delete, Cancel or a red
/// Clear. Mirrors `uninstall_overlay` in `main.rs`. `None` when the confirm
/// isn't open (`!s.history_clear_confirm`).
pub(super) fn clear_confirm_overlay(s: &State, p: &Palette) -> Option<El> {
    if !s.history_clear_confirm {
        return None;
    }
    let panel = dialog::card("history-clear-dialog", dialog::W_MD, p)
        .child(dialog::heading(
            t!("settings.history.clearTitle").to_string(),
            Some(t!("settings.history.clearBody").to_string()),
            p,
        ))
        .child(dialog::footer(vec![
            dialog::button(
                "history-clear-cancel",
                t!("settings.history.clearCancel").to_string(),
                false,
                true,
                p,
                crate::cancel_clear_history,
            ),
            dialog::button_danger_tx(
                "history-clear-confirm",
                t!("settings.history.clearConfirm").to_string(),
                p,
                |s: &mut State, _tx: &mut Tx| crate::confirm_clear_history(s),
            ),
        ]));
    Some(dialog::scrim(
        "history-clear",
        panel,
        crate::cancel_clear_history,
    ))
}
