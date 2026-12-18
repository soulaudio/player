//! The one shared modal-dialog scaffold, so every dialog and form in the app
//! reads with the same chrome: a dimmed backdrop, a `card`-filled panel with a
//! prominent `HEADING` title, generous `XL` padding on the 4 pt grid, and a
//! right-aligned footer of consistent buttons. Before this, each dialog hand-built
//! its own panel (titles at `TITLE`, `LG` padding, bespoke button styling), so they
//! drifted; new dialogs compose these helpers instead.
//!
//! Usage:
//! ```ignore
//! dialog::scrim("my", dialog::card("my", dialog::W_MD, p)
//!     .child(dialog::heading(title, Some(subtitle), p))
//!     .child(body)
//!     .child(dialog::footer(vec![
//!         dialog::button("my-cancel", cancel, false, true, p, close),
//!         dialog::button("my-ok", ok, true, true, p, confirm),
//!     ])), close)
//! ```
#![forbid(unsafe_code)]

use rune::{Color, Cursor, El, Tx, col, el, row, text};

use crate::State;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};

/// Standard dialog max-widths: a one-field prompt (`SM`) or a form / confirm
/// (`MD`). Wider dialogs (the two-pane theme editor, the organize modal) size
/// themselves.
pub const W_SM: f32 = 380.0;
pub const W_MD: f32 = 460.0;
/// The widest tier: the device manager's tabbed panes (diagnostics grid, firmware,
/// the library-import checklist), which benefit from using more of a roomy window.
/// Like the others it is a MAXIMUM: the panel grows toward it and shrinks to fit a
/// narrow window.
pub const W_XL: f32 = 920.0;

/// The dim behind every modal (CSS-ish 45 % black), one value so dialogs don't
/// each pick their own.
const SCRIM_ALPHA: f32 = 0.45;

/// The dimmed, click-to-dismiss backdrop with `panel` centered in it. `on_dismiss`
/// fires on a backdrop click or Escape (via `El::modal`).
pub fn scrim(key: &str, panel: El, on_dismiss: impl Fn(&mut State) + 'static) -> El {
    col()
        .key(format!("{key}-scrim"))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        // A margin so the panel never touches the window edges on a phone-width
        // window; `center()` centers the max-width-capped panel within it.
        .px(space::LG)
        .fill(Color::BLACK.alpha(SCRIM_ALPHA))
        .instant_changes()
        .child(panel.modal(true, on_dismiss))
}

/// A dialog panel: the shared chrome (card fill, `LG` radius, hairline border,
/// `XL` padding, `LG` gap between its stacked children). `width` is a MAXIMUM, the
/// panel caps there on a roomy window and shrinks to fit a narrow (phone-width)
/// one. Add a [`heading`], the body, and a [`footer`] as children.
pub fn card(key: &str, width: f32, p: &Palette) -> El {
    col()
        .key(key.to_string())
        .focus_group()
        .w_full()
        .max_w(width)
        .fill(p.card)
        .radius(radius::LG)
        .border(1.0, p.border)
        .padding(space::XL)
        .gap(space::LG)
}

/// A dialog's title (a prominent `HEADING`) over an optional secondary line, so
/// titles read at one weight across every dialog.
pub fn heading(title: String, subtitle: Option<String>, p: &Palette) -> El {
    let mut c = col()
        .gap(space::XXS)
        .child(text(title).font(type_::HEADING).color(p.fg).wrap());
    if let Some(sub) = subtitle {
        c = c.child(text(sub).font(type_::BODY).color(p.text_secondary).wrap());
    }
    c
}

/// A footer button: `primary` fills with the accent (its label in `bg`), else a
/// muted ghost. A disabled button is dimmed and inert (no press, no hover). Takes
/// a closure, so callers can close/confirm with any handler.
pub fn button(
    key: &str,
    label: String,
    primary: bool,
    enabled: bool,
    p: &Palette,
    on: impl Fn(&mut State) + 'static,
) -> El {
    let (fill, fg) = if primary {
        (p.primary, p.bg)
    } else {
        (p.muted, p.fg)
    };
    let base = el()
        .key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .px(space::LG)
        .py(space::SM)
        .radius(radius::SM)
        .fill(fill)
        .child(text(label).font(type_::LABEL).color(fg));
    if !enabled {
        return base.opacity(fx::DISABLED);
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

/// Like [`button`] but its handler also gets a `Tx` (for buttons that open a file
/// dialog, e.g. import/export/choose-cover).
pub fn button_tx(
    key: &str,
    label: String,
    primary: bool,
    p: &Palette,
    on: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let (fill, fg) = if primary {
        (p.primary, p.bg)
    } else {
        (p.muted, p.fg)
    };
    el().key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .px(space::LG)
        .py(space::SM)
        .radius(radius::SM)
        .fill(fill)
        .cursor(Cursor::Pointer)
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
        .child(text(label).font(type_::LABEL).color(fg))
        .on_press_tx(on)
}

/// A destructive footer button (red fill, white label) whose handler also gets a
/// `Tx` (the uninstall / delete confirmations, which quit or touch the filesystem).
pub fn button_danger_tx(
    key: &str,
    label: String,
    p: &Palette,
    on: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    el().key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .px(space::LG)
        .py(space::SM)
        .radius(radius::SM)
        .fill(p.danger)
        .cursor(Cursor::Pointer)
        .hover(Color::WHITE.alpha(fx::HOVER))
        .press(Color::WHITE.alpha(fx::PRESS))
        .child(text(label).font(type_::LABEL).color(Color::WHITE))
        .on_press_tx(on)
}

/// A right-aligned row of footer buttons (primary last), evenly `SM`-spaced.
pub fn footer(buttons: Vec<El>) -> El {
    let mut r = row()
        .w_full()
        .center_y()
        .justify_end()
        .gap(space::SM)
        .flex_wrap();
    for b in buttons {
        r = r.child(b);
    }
    r
}

/// Apply the shared single-line form-field box styling to a built `text_input`
/// (full width, `MD`/`SM` inset, `SM` radius, muted fill). The caller supplies the
/// `text_input` with its key/label/placeholder/handlers; this standardizes its box
/// so every field in a dialog matches.
pub fn field(input: El, p: &Palette) -> El {
    input
        .w_full()
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .fill(p.muted)
        .color(p.fg)
}

/// A labeled form field: a small caption label over the styled input, for forms
/// with more than one field (so each input is named without a placeholder alone).
pub fn labeled_field(label: String, input: El, p: &Palette) -> El {
    col()
        .gap(space::XS)
        .child(text(label).font(type_::CAPTION).color(p.text_secondary))
        .child(field(input, p))
}

/// Height of the progress-bar rail, matching the diagnostics fullness bar.
const BAR_H: f32 = 6.0;

/// A determinate progress bar: a caption line (label on the left, percent on the
/// right) over a filled track. `frac` is clamped to `0.0..=1.0`. The device dialog's
/// library import and firmware flash render their byte/step progress with this, so a
/// long operation reads the same way everywhere.
pub fn progress_bar(frac: f32, label: String, p: &Palette) -> El {
    let frac = frac.clamp(0.0, 1.0);
    let pct = (frac * 100.0).round() as u32;
    col()
        .w_full()
        .gap(space::XS)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(space::SM)
                .child(
                    text(label)
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .grow(1.0)
                        .wrap(),
                )
                .child(
                    text(format!("{pct}%"))
                        .font(type_::CAPTION.mono())
                        .color(p.text_secondary),
                ),
        )
        .child(bar_track(frac, p))
}

/// The filled rail used by [`progress_bar`]: a muted track with an accent fill of
/// `frac` of the width (flex weights, so it scales with the dialog).
fn bar_track(frac: f32, p: &Palette) -> El {
    let frac = frac.clamp(0.0, 1.0);
    row()
        .w_full()
        .h(BAR_H)
        .radius(radius::XS)
        .fill(p.muted)
        .child(el().grow(frac).radius(radius::XS).fill(p.primary))
        .child(el().grow(1.0 - frac))
}

/// An indeterminate progress bar for a phase whose duration is unknown (waiting for
/// the device to re-enumerate, applying a firmware swap). A short accent segment
/// sweeps back and forth across the rail, its position driven by `phase` (the app's
/// free-running `scan_anim` clock, in seconds). Honest about having no ETA while still
/// signalling that work is ongoing. Keep the frame clock ticking (see
/// `state_ops::spectrum_poll`) so it animates.
pub fn progress_bar_indeterminate(phase: f32, label: String, p: &Palette) -> El {
    // A segment ~30% of the rail, ping-ponging so it eases at each end (a triangle
    // wave over `t`), completing a there-and-back sweep roughly every 1.6 s.
    const SEG: f32 = 0.30;
    let t = (phase * 0.6).rem_euclid(1.0);
    let tri = 1.0 - (2.0 * t - 1.0).abs();
    let lead = (tri * (1.0 - SEG)).clamp(0.0, 1.0 - SEG);
    col()
        .w_full()
        .gap(space::XS)
        .child(
            text(label)
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .h(BAR_H)
                .radius(radius::XS)
                .fill(p.muted)
                .child(el().grow(lead))
                .child(el().grow(SEG).radius(radius::XS).fill(p.primary))
                .child(el().grow(1.0 - lead - SEG)),
        )
}
