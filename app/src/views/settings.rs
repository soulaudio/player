//! Settings page: a left category rail (Appearance / Music Data / Audio /
//! About) switching a content pane of grouped **cards**, mirroring the original
//! soul-player's `SettingsLayout` (a narrow nav aside + a `max-w` content column
//! of rounded `bg-muted` cards, each a heading + description per group).
//!
//! The groups manage: the Day/Night theme and UI language (Appearance), the
//! host's watched-folder set (Music Data), the output device + ReplayGain
//! (Audio), and the running version / updater (About). Add-source uses the
//! native folder dialog, Rune's IME is pre-release, so there is no text entry
//! here. The rail lives INSIDE this page (not the main sidebar), so it only
//! shows while Settings is routed.
#![forbid(unsafe_code)]

use std::path::Path;

use rune::{
    Align, Color, Cursor, Cx, Drag, El, FileDialogOptions, Icon, Live, Phase, ScrollSpec, Shadow,
    Tx, WheelEvent, col, el, icon, row, text, text_input,
};
use soul_player_host::device_transport::Transport;
use soul_player_host::organize;
use soul_player_host::{
    BandKind, DspUnit, GAIN_LIMIT_DB, RemoteHealth, ReplayGainMode, SkipReason, SkippedGroup,
    SourceKind, SourceStatus,
};

use crate::config::AlbumYearSource;
use crate::organize_job::{
    self, has_disc_folder_variant, layout_presets, plan_import, split_template_id,
};
use crate::plural::tn;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::dropdown;
use crate::views::icons;
use crate::views::scrollbar;
use crate::views::sidebar::{NAV_DEFS, nav_label};
use crate::views::slider::slider;
use crate::{
    NumField, OrganizePhase, SettingsTab, State, add_dsp_unit, add_eq_band, apply_and_save,
    apply_watch, close_dropdown, close_remote_form, commit_dsp_rename, commit_eq_edit,
    commit_profile_rename, connect_remote_source, cycle_eq_band_kind, delete_profile,
    disconnect_remote_source, duplicate_profile, eq_edit_start, eq_num_drag_end, eq_num_drag_move,
    eq_num_drag_start, eq_num_scroll, export_eq, export_profile, import_eq, import_profile,
    log_scan_error, new_profile, open_remote_form, organize_begin, organize_confirm,
    organize_dismiss, organize_ready, reconnect_remote_now, remove_dsp_unit, remove_eq_band,
    reorder_dsp_units, scan_in_background, set_active_theme, set_album_year, set_dsp_unit_enabled,
    set_eq_band_enabled, set_eq_preamp, set_exclusive, set_exclusive_strict, set_indexing_mode,
    set_locale_pref, set_loudness_analysis_mode, set_managed_dest, set_managed_disc_folders,
    set_managed_layout, set_managed_strategy, set_nav_visible, set_output_device,
    set_replaygain_mode, set_replaygain_preamp, set_settings_tab, set_show_loudness_columns,
    start_dsp_rename, start_profile_rename, switch_profile, toggle_dsp_expanded,
    toggle_eq_bands_expanded, toggle_remote_enabled, unit_bands, unit_enabled, unit_preamp,
};
use soul_player_host::{IndexingMode, LoudnessAnalysisMode};

use crate::missing::{MissingGroup, MissingTrack};
use crate::{
    ask_forget_missing_group, ask_forget_missing_selected, cancel_forget_missing,
    close_missing_review, confirm_forget_missing, open_missing_review, relink_missing,
    toggle_missing, toggle_missing_group,
};

/// Preamp slider bounds, in dB (a conventional ReplayGain preamp range).
const RG_PREAMP_MIN: f32 = -15.0;
const RG_PREAMP_MAX: f32 = 15.0;

/// Points of trackpad `precise` wheel travel that make one discrete number-box step,
/// so a fine two-finger scroll accumulates into steps instead of flying or stalling.
const WHEEL_NOTCH_PX: f32 = 16.0;

/// Width of the category rail (the original's narrow settings `aside`, widened
/// to seat an icon + label per row).
const NAV_WIDTH: f32 = 184.0;
/// Width cap on the content column (the original's `max-w-4xl mx-auto`).
const CONTENT_MAX_W: f32 = 860.0;

fn basename(p: &std::path::Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string_lossy().into_owned())
}

// ── Card scaffolding ─────────────────────────────────────────────────────────

/// A settings group as a card: a rounded, padded panel on the card surface,
/// mirrors the original's `bg-muted/30 rounded-lg p-6`.
fn card(key: &str, p: &Palette) -> El {
    col()
        .key(key.to_string())
        // Fill the content column so every card shares one width and left edge,
        // regardless of how wide its own controls are (the About card's lone
        // version line would otherwise shrink the whole column and drift centred).
        .w_full()
        .fill(p.card)
        .radius(radius::LG)
        .padding(space::LG)
        .gap(space::MD)
}

/// A card's heading: a bold title over a secondary-colour description line.
/// Both `wrap` so a longer-locale description reflows onto more lines instead of
/// forcing the card (or, in the Music Data header, its action buttons) to
/// overflow, the heading's intrinsic width then falls to its widest word, so a
/// `shrink`-ing parent can give the row's trailing controls their space.
fn heading(title: String, desc: String, p: &Palette) -> El {
    col()
        .gap(space::XXS)
        .child(text(title).font(type_::TITLE).color(p.fg).wrap())
        .child(
            text(desc)
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        )
}

// ── Category rail ────────────────────────────────────────────────────────────

/// One category row: an icon + label that switches `State::settings_tab`. The
/// active row is filled with the primary colour (like the original's
/// `bg-primary` active item); the rest tint faintly on hover. Pointer cursor
/// throughout.
fn category_item(
    key: &str,
    glyph: &'static Icon,
    label: String,
    tab: SettingsTab,
    active: bool,
    p: &Palette,
    // A horizontal (mobile tab-strip) item sizes to its content so the tabs pack
    // side by side and wrap; the vertical rail item fills the rail width.
    horizontal: bool,
) -> El {
    let fg = if active { p.bg } else { p.text_secondary };
    let mut item = el()
        .key(key.to_string())
        .role("tab")
        .label(label.clone())
        .focusable(true)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::MD)
        .cursor(Cursor::Pointer);
    if !horizontal {
        item = item.w_full();
    }
    let item = item
        .child(
            row()
                .gap(space::SM)
                .center_y()
                .child(icon(glyph, 18.0).color(fg))
                .child(text(label).font(type_::ITEM_STRONG).color(fg)),
        )
        .on_press(move |s: &mut State| set_settings_tab(s, tab));
    if active {
        item.fill(p.primary)
    } else {
        item.hover(p.fg.alpha(0.07))
    }
}

/// The left category rail: Appearance / Music Data / Audio / Keyboard / About,
/// each icon + label. Music Data uses the music note and Audio the speaker;
/// Appearance / Keyboard / About use the palette / keyboard / info glyphs added
/// to `views::icons`.
fn category_nav(s: &State, p: &Palette, horizontal: bool) -> El {
    let tab = s.settings_tab;
    // Desktop: a vertical rail with a right border. Mobile: a horizontal tab strip
    // with a bottom border that WRAPS onto as many rows as the width needs, so the
    // categories ride above the content (and every one stays visible and on-window)
    // instead of stealing 184px beside it.
    let nav = if horizontal {
        row()
            .key("settings-nav")
            .w_full()
            .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
            .px(space::MD)
            .pt(space::SM)
            .pb(space::SM)
            .gap(space::XS)
            .flex_wrap()
    } else {
        col()
            .key("settings-nav")
            .w(NAV_WIDTH)
            .h_full()
            .border_sides([0.0, 1.0, 0.0, 0.0], p.border)
            // Top inset `LG` so the first category item's box lines up with the main
            // sidebar's first nav item and the content pane's first card; sides and
            // bottom stay `MD`.
            .px(space::MD)
            .pt(space::LG)
            .pb(space::MD)
            .gap(space::XXS)
    };
    nav.child(category_item(
        "cat-appearance",
        &icons::PALETTE,
        t!("settings.appearance").to_string(),
        SettingsTab::Appearance,
        tab == SettingsTab::Appearance,
        p,
        horizontal,
    ))
    .child(category_item(
        "cat-music-data",
        &icons::MUSIC,
        t!("settings.musicData").to_string(),
        SettingsTab::MusicData,
        tab == SettingsTab::MusicData,
        p,
        horizontal,
    ))
    .child(category_item(
        "cat-audio",
        &icons::VOLUME,
        t!("settings.audio").to_string(),
        SettingsTab::Audio,
        tab == SettingsTab::Audio,
        p,
        horizontal,
    ))
    .child(category_item(
        "cat-keyboard",
        &icons::KEYBOARD,
        t!("settings.keyboard").to_string(),
        SettingsTab::Keyboard,
        tab == SettingsTab::Keyboard,
        p,
        horizontal,
    ))
    .child(category_item(
        "cat-updates",
        &icons::DOWNLOAD,
        t!("settings.updates").to_string(),
        SettingsTab::Updates,
        tab == SettingsTab::Updates,
        p,
        horizontal,
    ))
    .child(category_item(
        "cat-about",
        &icons::INFO,
        t!("settings.about").to_string(),
        SettingsTab::About,
        tab == SettingsTab::About,
        p,
        horizontal,
    ))
}

// ── Leaf controls ────────────────────────────────────────────────────────────

/// The key identifying the add-source menu (its open state + panel anchor).
const ADD_SOURCE_MENU: &str = "add-source";

/// `+ Add Source`: a compact primary action button that opens the [`add_source_menu`]
/// **modal dialog** (Local folder, Remote server, and Add music
/// when a managed destination is set). A modal, not an anchored menu, so the choices
/// read as a proper dialog and stay centered + legible at any card width. The visible
/// text is a child, so the control carries an explicit a11y label. `ADD_SOURCE_MENU` is
/// still the open-state key (via `toggle_dropdown`); the overlay renders it as a modal.
fn add_source_trigger(p: &Palette) -> El {
    row()
        .key(ADD_SOURCE_MENU)
        .role("button")
        .label(t!("settings.addSource").to_string())
        .focusable(true)
        .center_y()
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .fill(p.primary)
        .cursor(Cursor::Pointer)
        .child(text(t!("settings.addSource").to_string()).color(p.bg))
        .on_press(open_add_source_menu)
}

/// Open the add-source menu, unless the source cap is already reached, in which case raise a
/// notice instead of the menu. Adding a 17th source would exceed the core's compound-id source
/// slots ([`soul_player_host::MAX_SOURCES`]) and panic the scan, so the add is refused at the
/// host too; this just explains why up front rather than letting the user pick a folder that
/// then silently fails.
fn open_add_source_menu(s: &mut State) {
    if s.host.source_count() >= soul_player_host::MAX_SOURCES {
        s.source_limit_notice = true;
    } else {
        s.source_limit_notice = false;
        crate::toggle_dropdown(s, ADD_SOURCE_MENU);
    }
}

/// An add-source option's label stacked over a one-line description, growing to fill
/// the row so any trailing chip sits at the right edge. The description makes each
/// choice self-explanatory (and, when disabled, says what to set up first).
fn source_option_text(label: String, desc: String, label_color: Color, p: &Palette) -> El {
    col()
        .grow(1.0)
        .gap(space::XXS)
        .child(text(label).color(label_color))
        .child(text(desc).font(type_::LABEL).color(p.text_secondary))
}

/// The add-source menu's floating panel, **mount at the window root** via
/// [`settings_overlays`], exactly like [`dropdown::panel`], so it escapes the
/// settings scroll clip. It mirrors `panel`'s styling (anchored under the trigger,
/// focus-trapped, card surface + border + radius, modal dismiss) but carries two
/// bespoke rows rather than a uniform choice list:
/// - **Local folder…**, focusable; closes the menu, then opens the native folder
///   dialog and folds the pick in (the flow the old button used).
/// - **Remote server…**: focusable; closes the menu, then opens the
///   [`remote_form_overlay`] connect form.
fn add_source_menu(s: &State, p: &Palette) -> El {
    let local = row()
        .key("add-source-opt-local")
        .role("option")
        .label(t!("settings.addLocalFolder").to_string())
        .focusable(true)
        .w_full()
        .center_y()
        .gap(space::SM)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        // Same hover wash as `dropdown::panel`'s rows, so the menu reads identically.
        .hover(p.fg.alpha(0.06))
        .child(icon(&icons::FOLDER, 16.0).color(p.text_secondary))
        .child(source_option_text(
            t!("settings.addLocalFolder").to_string(),
            t!("settings.addLocalFolderDesc").to_string(),
            p.fg,
            p,
        ))
        .on_press_tx(|s: &mut State, tx: &mut Tx| {
            // Close the menu before the dialog so it isn't left open behind it.
            close_dropdown(s);
            tx.open_folder(
                FileDialogOptions {
                    title: t!("settings.addFolderDialog").to_string(),
                    ..Default::default()
                },
                |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        scan_in_background(
                            s,
                            move |h| h.add_folder(&path),
                            apply_and_save,
                            log_scan_error,
                        );
                    }
                },
            );
        });
    let remote = row()
        .key("add-source-opt-remote")
        .role("option")
        .focusable(true)
        .label(t!("settings.addRemoteServer").to_string())
        .w_full()
        .center_y()
        .gap(space::SM)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        // Same hover wash as `dropdown::panel`'s rows, so the menu reads identically.
        .hover(p.fg.alpha(0.06))
        .child(icon(&icons::SERVER, 16.0).color(p.text_secondary))
        .child(source_option_text(
            t!("settings.addRemoteServer").to_string(),
            t!("settings.addRemoteServerDesc").to_string(),
            p.fg,
            p,
        ))
        .on_press(open_remote_form);
    // The dialog card: a title over the option rows. `modal` traps focus, makes the
    // background inert, and dismisses on Escape or an outside (scrim) press.
    let dialog = col()
        .key(format!("{ADD_SOURCE_MENU}-menu"))
        .focus_group()
        .focus_return(ADD_SOURCE_MENU.to_string())
        // Sized to fit the full (localized) rows, the labels no longer truncate, so a
        // generous max keeps even the longest translation + its trailing chip on one
        // line; the min keeps it dialog-like when the labels are short.
        .min_w(340.0)
        .max_w(540.0)
        .fill(p.card)
        .radius(radius::MD)
        .border_sides([1.0; 4], p.border)
        .padding(space::LG)
        .gap(space::XS)
        .min_h(space::NONE)
        .child(
            text(t!("settings.addSourceTitle").to_string())
                .font(type_::ITEM_STRONG)
                .color(p.fg),
        )
        .child(local)
        .child(remote)
        .child(add_music_row(s, p))
        .modal(true, close_dropdown);
    // A dimming scrim filling the window, centering the dialog.
    col()
        .key(format!("{ADD_SOURCE_MENU}-scrim"))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .fill(Color::BLACK.alpha(0.45))
        .child(dialog)
}

/// Min / max width of the remote-connect form card, echoing the add-source
/// dialog's own bounds (a small login-style card, not a wide one).
const REMOTE_FORM_MIN_W: f32 = 320.0;
const REMOTE_FORM_MAX_W: f32 = 440.0;

/// One labelled text field of the [`remote_form_overlay`]: a small caption
/// above a bordered single-line input bound to `buf` through `accessor`.
/// `key` becomes both the input's a11y key and (with a `-group` suffix) its
/// wrapping column's key; `label` is both the caption text and the input's
/// `.label(...)` (its accessible name, a `textbox` isn't named from its
/// content).
fn remote_field(
    key: &'static str,
    label: String,
    buf: &rune::TextEdit,
    accessor: fn(&mut State) -> &mut rune::TextEdit,
    p: &Palette,
) -> El {
    col()
        .key(format!("{key}-group"))
        .w_full()
        .gap(space::XXS)
        .child(
            text(label.clone())
                .font(type_::LABEL)
                .color(p.text_secondary),
        )
        .child(
            text_input(buf, type_::BODY)
                .key(key)
                .label(label)
                .single_line()
                .w_full()
                .px(space::SM)
                .py(space::XS)
                .radius(radius::SM)
                .fill(p.muted)
                .color(p.fg)
                .border_sides([1.0; 4], p.border)
                .on_edit(accessor)
                .on_submit(|s: &mut State, _tx| connect_remote_source(s)),
        )
}

/// The Connect button: like `organize_button` while idle, but while
/// `connecting` it switches to the "waiting for your browser" label and
/// drops `focusable`/`on_press`/`cursor` in favour of a dimmed, inert state,
/// the same enabled/disabled shape `player.rs`'s `transport_button` uses for
/// a control with nothing to invoke right now.
fn remote_connect_button(connecting: bool, p: &Palette) -> El {
    let label = if connecting {
        t!("settings.remoteConnecting").to_string()
    } else {
        t!("settings.remoteConnect").to_string()
    };
    let base = el()
        .key("remote-connect")
        .role("button")
        .label(label.clone())
        .focusable(!connecting)
        .padding(space::SM)
        .radius(radius::SM)
        .fill(if connecting { p.muted } else { p.primary })
        .child(text(label).color(if connecting { p.text_secondary } else { p.bg }));
    if connecting {
        base.opacity(fx::DISABLED)
    } else {
        base.cursor(Cursor::Pointer).on_press(connect_remote_source)
    }
}

/// The Remote server connect form: a small centered card over a dim scrim,
/// mounted on the root overlay layer (via [`settings_overlays`]) once
/// [`open_remote_form`] sets `State::remote_form_open`. A single labelled
/// field (server URL) over a Cancel / Connect button row, there is no
/// username/password field, since signing in happens in the system browser
/// (OAuth), not the app. Connect reads the URL and calls the host off-thread
/// (`connect_remote_source`); while that's in flight `remote_connecting`
/// swaps the Connect button for a disabled "waiting for your browser" state
/// and a status line replaces where an error would show. A failed attempt's
/// message shows inline above the buttons without closing the form. `modal`
/// traps focus, dims the background, and dismisses on Escape or an outside
/// (scrim) press, same as the add-source dialog.
pub fn remote_form_overlay(s: &State, p: &Palette) -> Option<El> {
    if !s.remote_form_open {
        return None;
    }
    let mut dialog = col()
        .key("remote-form")
        .focus_group()
        .focus_return(ADD_SOURCE_MENU.to_string())
        .min_w(REMOTE_FORM_MIN_W)
        .max_w(REMOTE_FORM_MAX_W)
        .fill(p.card)
        .radius(radius::MD)
        .border_sides([1.0; 4], p.border)
        .padding(space::LG)
        .gap(space::SM)
        .min_h(space::NONE)
        .child(
            text(t!("settings.remoteConnectTitle").to_string())
                .font(type_::ITEM_STRONG)
                .color(p.fg)
                .wrap(),
        )
        .child(
            text(t!("settings.remoteConnectHint").to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        )
        .child(remote_field(
            "remote-url",
            t!("settings.remoteUrlLabel").to_string(),
            &s.remote_url_buf,
            |s: &mut State| &mut s.remote_url_buf,
            p,
        ));
    if s.remote_connecting {
        dialog = dialog.child(
            text(t!("settings.remoteConnecting").to_string())
                .key("remote-connecting-status")
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        );
    } else if let Some(msg) = &s.remote_error {
        dialog = dialog.child(
            text(t!("settings.remoteConnectError", error => msg).to_string())
                .key("remote-error")
                .font(type_::CAPTION)
                .color(p.accent)
                .wrap(),
        );
    }
    let dialog = dialog
        .child(
            row()
                .gap(space::SM)
                .flex_wrap()
                .child(organize_button(
                    "remote-cancel",
                    t!("settings.cancel").to_string(),
                    false,
                    p,
                    close_remote_form,
                ))
                .child(remote_connect_button(s.remote_connecting, p)),
        )
        .modal(true, close_remote_form);
    Some(
        col()
            .key("remote-form-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .center()
            .fill(Color::BLACK.alpha(0.45))
            // The scrim's own dim-in keeps its fade (a backdrop easing in reads fine),
            // but `instant_changes` lands everything it HOLDS, the card and every
            // field/button inside it, at once. Without this, each nested level (card,
            // field group, button row, button) plays its OWN independent entrance fade
            // on top of its ancestors', so the opacities multiply: by the first real
            // frame the Connect button was measured at ~0.2% opacity (0.05 at the card,
            // squared again by the button row and the button itself) while the card's
            // own border/fill was already visible, reading as the card rendering
            // "cut", with its content missing, on the very first open. Landing the held
            // subtree at once makes the whole card (not just its outline) appear fully
            // formed the instant it mounts.
            .instant_changes()
            .child(dialog),
    )
}

/// The **Add music…** menu row: it runs the managed-library organizer (the
/// write-path copy/move) over a chosen set of files. It only works once a
/// managed destination is configured, so without one it renders as a disabled
/// hint (not focusable, dimmed, with a "Set a destination first" chip); with a
/// destination it is a focusable option that closes the menu and opens the
/// organize modal (`organize_begin`).
fn add_music_row(s: &State, p: &Palette) -> El {
    let base = row()
        .key("add-source-opt-organize")
        .role("option")
        .label(t!("settings.addMusic").to_string())
        .w_full()
        .center_y()
        .gap(space::SM)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM);
    if s.managed_dest.is_some() {
        base.focusable(true)
            .cursor(Cursor::Pointer)
            .hover(p.fg.alpha(0.06))
            .child(icon(&icons::MUSIC, 16.0).color(p.text_secondary))
            .child(source_option_text(
                t!("settings.addMusic").to_string(),
                t!("settings.addMusicDesc").to_string(),
                p.fg,
                p,
            ))
            .on_press_tx(|s: &mut State, tx: &mut Tx| {
                // Close the menu before the dialog so it isn't left open behind it.
                close_dropdown(s);
                tx.open_folder(
                    FileDialogOptions {
                        title: t!("settings.addMusicDialog").to_string(),
                        ..Default::default()
                    },
                    |s: &mut State, result, _tx| {
                        // Only proceed once a source is picked AND a destination +
                        // app handle are available (the handle lets the worker post
                        // the computed plan back onto the main thread).
                        if let Ok(Some(src_dir)) = result
                            && let (Some(handle), Some(dest)) =
                                (s.app_handle.clone(), s.managed_dest.clone())
                        {
                            // Show the scanning/planning modal immediately, then do
                            // the scan + plan off-thread so the UI never blocks.
                            organize_begin(s);
                            let template_id = s.managed_template.clone();
                            let strategy = s.managed_strategy;
                            std::thread::spawn(move || {
                                let plan = plan_import(&src_dir, &dest, &template_id, strategy);
                                handle.update(move |s: &mut State, _tx| {
                                    organize_ready(s, plan, &template_id);
                                });
                            });
                        }
                    },
                );
            })
    } else {
        // No destination yet: dimmed + not focusable, its description explaining what to
        // set up first (clearer than a cryptic trailing chip).
        base.child(icon(&icons::MUSIC, 16.0).color(p.text_secondary))
            .child(source_option_text(
                t!("settings.addMusic").to_string(),
                t!("settings.setDestinationFirst").to_string(),
                p.text_secondary,
                p,
            ))
    }
}

/// Re-aggregate the current watched set, picks up files added/removed on disk
/// and roots that came back online. The set is unchanged, so no save (apply_watch,
/// not apply_and_save).
fn rescan_button(p: &Palette) -> El {
    el().key("rescan-sources")
        .role("button")
        .label(t!("settings.rescan").to_string())
        .focusable(true)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .fill(p.muted)
        .center()
        .cursor(Cursor::Pointer)
        .child(text(t!("settings.rescan").to_string()).color(p.fg))
        .on_press(|s: &mut State| {
            // Reconcile the current configured set (set_folders preserves each
            // source's enabled flag), re-aggregating files/roots that changed on
            // disk. The set itself is unchanged, so no save (apply_watch).
            // ONLY local roots: `set_folders` manages the watched-FOLDER set, so a
            // remote source's synthetic path must be excluded, passing it here
            // would re-add the remote's URL as a bogus local folder (and leave the
            // real remote in place), duplicating the source.
            let roots: Vec<std::path::PathBuf> = s
                .sources
                .iter()
                .filter(|x| matches!(x.kind, SourceKind::Local { .. }))
                .map(|x| x.path.clone())
                .collect();
            // Off the UI thread: a reconcile of a big library must not freeze the
            // window, and running it in the background lets the title-bar activity
            // widget animate while it scans.
            scan_in_background(
                s,
                move |h| h.set_folders(&roots),
                apply_watch,
                log_scan_error,
            );
            // A Rescan should also pull fresh from every connected remote, not
            // just re-aggregate local roots (set_folders rebuilds remote tracks
            // from already-fetched blobs and would miss server-side additions).
            // Force-resync each enabled remote via the shared, guarded reconnect
            // path (off the UI thread, like the local reconcile above).
            for url in crate::enabled_remote_urls(s) {
                crate::reconnect_remote_now(s, url);
            }
        })
}

/// Side of the per-source enable/disable toggle box, a small square checkbox
/// sized to seat the check glyph, consistent with the app's other inline icons.
const TOGGLE_PX: f32 = 20.0;
/// The check glyph inside the enable toggle.
const TOGGLE_ICON_PX: f32 = 14.0;

/// Side of the remote online/offline status dot, small, since a remote row
/// shows it ALONGSIDE the same enable/disable toggle a local row has (the
/// dot is reachability; the toggle is user intent, see `live_source_row`'s
/// leading slot). Diameter, not a radius token: a circular control uses
/// `size * 0.5` for its corner radius.
const HEALTH_DOT_PX: f32 = 10.0;

/// `url`'s host (and port, if non-default), for a remote row's title line, a
/// bare `https://` isn't informative, but the whole URL (shown in full below,
/// as the "path" line) is more than a title needs. Falls back to the whole
/// `url` if it carries no recognizable scheme.
pub(crate) fn display_host(url: &str) -> String {
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .to_string()
}

/// A small Local/Remote pill identifying a source row's [`SourceKind`], the
/// "clear local/remote distinction" the Inc-2 program spec asks for. Styled
/// like the row's other chips (`enable`/`remove`): a filled, rounded box
/// around a short label. Remote reads in the accent color so it stands out
/// as the kind with telemetry attached.
fn source_kind_badge(index: usize, kind: &SourceKind, p: &Palette) -> El {
    let (label, color) = match kind {
        SourceKind::Local { .. } => (t!("settings.sourceLocal").to_string(), p.text_secondary),
        SourceKind::Remote { .. } => (t!("settings.sourceRemote").to_string(), p.accent),
    };
    el().key(format!("source-badge-{index}"))
        .px(space::XS)
        .py(space::XXS)
        .radius(radius::FULL)
        .fill(p.muted)
        .child(text(label).font(type_::LABEL).color(color))
}

/// A remote row's online/offline status dot, green while the last probe
/// succeeded, dim otherwise. Not rendered for a local source (locality has no
/// "online" concept); carries an accessible label since color alone isn't.
fn health_dot(index: usize, online: bool, p: &Palette) -> El {
    el().key(format!("source-online-{index}"))
        .role("status")
        .label(if online {
            t!("settings.remoteOnline").to_string()
        } else {
            t!("settings.offline").to_string()
        })
        .size(HEALTH_DOT_PX, HEALTH_DOT_PX)
        .radius(HEALTH_DOT_PX * 0.5)
        .fill(if online { p.online } else { p.text_secondary })
}

/// Round-trip latency as `"{ms}ms"`, or an em-dash placeholder when the
/// remote has never answered a probe (offline, or not yet checked), mirrors
/// the band-table's own ", " convention for an unset numeric value. Plain text,
/// not localized: a unit abbreviation and a glyph, not prose.
pub(crate) fn latency_text(latency_ms: Option<u64>) -> String {
    match latency_ms {
        Some(ms) => format!("{ms}ms"),
        None => "—".to_string(),
    }
}

/// Seconds since the Unix epoch, for [`relative_time`]. Falls back to 0 on a
/// clock set before the epoch rather than panicking, this is display-only.
pub(crate) fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `then` (a [`RemoteHealth::last_checked_unix`]) as a short, localized
/// relative time against `now`, "just now" / "%{count}m ago" / "%{count}h
/// ago" / "%{count}d ago". `None` (never probed) reads as the same em-dash
/// placeholder [`latency_text`] uses for "no value yet".
pub(crate) fn relative_time(now: u64, then: Option<u64>) -> String {
    let Some(then) = then else {
        return "—".to_string();
    };
    let secs = now.saturating_sub(then);
    if secs < 60 {
        t!("settings.justNow").to_string()
    } else if secs < 3600 {
        t!("settings.minutesAgo", count => secs / 60).to_string()
    } else if secs < 86_400 {
        t!("settings.hoursAgo", count => secs / 3600).to_string()
    } else {
        t!("settings.daysAgo", count => secs / 86_400).to_string()
    }
}

/// The compact data line under a remote source's identity, the telemetry the
/// Inc-2 program spec asks for: round-trip latency, the server's own crate
/// version, and a relative "last checked" time, read straight off
/// [`RemoteHealth`]. One row, wrapping (`flex_wrap`) so a narrow pane drops
/// items to a second line instead of overflowing, not a wall of text.
fn remote_health_line(index: usize, health: &RemoteHealth, p: &Palette) -> El {
    let version = health
        .server_version
        .clone()
        .unwrap_or_else(|| "—".to_string());
    row()
        .key(format!("source-health-{index}"))
        .gap(space::SM)
        .flex_wrap()
        .child(
            text(latency_text(health.latency_ms))
                .key(format!("source-latency-{index}"))
                .font(type_::LABEL.mono())
                .color(p.text_secondary),
        )
        .child(
            text(version)
                .key(format!("source-version-{index}"))
                .font(type_::LABEL.mono())
                .color(p.text_secondary),
        )
        .child(
            text(relative_time(now_unix(), health.last_checked_unix))
                .key(format!("source-last-checked-{index}"))
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
}

/// Whether `status` (a remote's [`SourceStatus`]) has nothing useful to show
/// on its health line yet, either it has never been probed at all (fresh
/// off a connect, before the first `/v0/ping` lands) or a manual
/// reconnect/resync is currently in flight for this already-live row
/// (`url` present in `reconnecting`, i.e. `State::remote_reconnecting`).
/// `false` for a local source (no health line to begin with). The two cases
/// [`live_source_row`] swaps [`remote_health_line`]'s latency/version/
/// last-checked trio for a "Connecting…"/"Syncing…" state instead, without
/// this, a freshly-connected remote (or one mid-resync) renders as three
/// ", " placeholders at once, read by users as "broken", not "loading" (the
/// "when I log in the scanning should have better loading than just
/// '- - -'" report this fixes).
fn remote_row_is_loading(status: &SourceStatus, reconnecting: &[String]) -> bool {
    let SourceKind::Remote { url } = &status.kind else {
        return false;
    };
    let never_probed = status
        .remote
        .as_ref()
        .is_some_and(|h| h.last_checked_unix.is_none());
    never_probed || reconnecting.iter().any(|u| u == url)
}

/// Whether ANY configured remote currently warrants the Sources row's
/// "Connecting…"/"Syncing…" loading state ([`remote_row_is_loading`]), used
/// by the app's per-frame poll ([`crate::spectrum_poll`]) to keep the
/// shared activity pulse (`State::scan_anim`) animating while at least one
/// remote row shows it, mirroring the title-bar scan widget's own
/// `scan_progress.is_some()` gate.
pub fn any_remote_row_is_loading(s: &State) -> bool {
    s.sources
        .iter()
        .any(|st| remote_row_is_loading(st, &s.remote_reconnecting))
}

/// The Sources row health line's "still establishing" state ([`live_source_row`],
/// swapped in for [`remote_health_line`] while [`remote_row_is_loading`] is
/// true): a pulsing activity glyph (the title bar's own `ACTIVITY` icon,
/// breathing on `anim`, `State::scan_anim`, the same formula
/// `titlebar::scan_activity` uses) plus the loading word, instead of
/// latency/version/last-checked reading as three dashes at once.
fn remote_loading_line(index: usize, anim: f32, label: String, p: &Palette) -> El {
    let icon_op = 0.5 + 0.5 * (0.5 + 0.5 * (anim * 4.2).sin());
    row()
        .key(format!("source-loading-{index}"))
        .gap(space::XS)
        .center_y()
        .child(icon(&icons::ACTIVITY, 12.0).color(p.accent.alpha(icon_op)))
        .child(
            text(label)
                .key(format!("source-loading-label-{index}"))
                .font(type_::LABEL)
                .color(p.text_secondary),
        )
}

/// One row to render in the Sources card: a live source from `s.sources`
/// (local, or a currently-connected remote), [`SourceRow::Live`], or a
/// persisted remote URL with no live entry, [`SourceRow::Offline`] (Inc 6).
/// See [`merged_source_rows`].
enum SourceRow<'a> {
    Live(&'a SourceStatus),
    Offline(&'a str),
}

/// Normalizes a remote URL for equality comparisons only (never for
/// display or for the host, which does its own normalizing): trims a single
/// trailing `/`, the one variance a persisted URL and a live one can differ
/// by (the host normalizes the same way in
/// `add_remote_source_with_tokens`/`remove_remote_source`). Mirrors that
/// host-side `trim_end_matches('/')` so a persisted `http://h:8080` and a
/// live `http://h:8080/` are recognized as the same source here too.
pub(crate) fn normalize_remote_url(url: &str) -> &str {
    url.trim_end_matches('/')
}

/// `s.sources` (live: local roots + currently-connected remotes) followed by
/// every persisted remote URL (`s.remote_urls`, seeded from
/// `config::load_remotes()` by `reconnect_remotes_on_startup`) that has no
/// live entry, so a remote that failed to reconnect at launch, or is still
/// mid-reconnect, keeps showing up with an offline row and a Reconnect
/// action instead of silently vanishing from the Sources list (Inc 6). Live
/// rows keep the host's own order; offline rows are appended in the order
/// they were added, so the ordering never reshuffles as health changes.
///
/// Both comparisons are normalized ([`normalize_remote_url`]) and the
/// offline pass itself dedupes, so sources never duplicate even if
/// `s.remote_urls` and a live entry (or two `remote_urls` entries) differ
/// only by a trailing slash, or `remote_urls` somehow carries the same URL
/// twice: at most one row per distinct normalized URL, ever.
fn merged_source_rows(s: &State) -> Vec<SourceRow<'_>> {
    let mut rows: Vec<SourceRow> = s.sources.iter().map(SourceRow::Live).collect();
    let mut offline_seen: Vec<&str> = Vec::new();
    for url in &s.remote_urls {
        let normalized = normalize_remote_url(url);
        let connected = s.sources.iter().any(|st| {
            matches!(&st.kind, SourceKind::Remote { url: live } if normalize_remote_url(live) == normalized)
        });
        if connected {
            continue;
        }
        if offline_seen.contains(&normalized) {
            continue;
        }
        offline_seen.push(normalized);
        rows.push(SourceRow::Offline(url));
    }
    rows
}

/// One source row, dispatching to [`live_source_row`] or
/// [`offline_remote_row`] depending on which [`SourceRow`] variant
/// [`merged_source_rows`] produced for this position. `index` is this row's
/// position in the MERGED list, not necessarily `s.sources`', used only to
/// key its controls uniquely within the card.
fn source_row(s: &State, p: &Palette, row: &SourceRow<'_>, index: usize) -> El {
    match row {
        SourceRow::Live(status) => live_source_row(s, p, status, index),
        SourceRow::Offline(url) => offline_remote_row(s, p, url, index),
    }
}

/// The enable/disable checkbox shared by a local root's and a remote
/// server's leading slot: a small square, filled and checked when `enabled`,
/// outline-only (muted fill, no check) when not, labelled for a11y, keyed
/// `enable-{index}` regardless of kind so a test (or a screen reader) finds
/// the same control shape on either row type. `on_toggle` carries the
/// kind-specific side effect ([`live_source_row`]'s two match arms); this
/// only renders the box and wires the press.
fn source_enable_toggle(
    index: usize,
    enabled: bool,
    p: &Palette,
    on_toggle: impl Fn(&mut State) + 'static,
) -> El {
    let mut toggle = el()
        .key(format!("enable-{index}"))
        .role("button")
        .label(if enabled {
            t!("settings.disableSource").to_string()
        } else {
            t!("settings.enableSource").to_string()
        })
        .focusable(true)
        .size(TOGGLE_PX, TOGGLE_PX)
        .radius(radius::XS)
        .center()
        .cursor(Cursor::Pointer)
        .fill(if enabled { p.primary } else { p.muted })
        .on_press(on_toggle);
    if enabled {
        toggle = toggle.child(icon(&icons::CHECK, TOGGLE_ICON_PX).color(p.bg));
    }
    toggle
}

/// A live source row (local, or a currently-connected remote): a Local/Remote
/// badge, a leading control (the enable/disable toggle for a local root; the
/// online/offline dot for a remote server), the source's name over its full
/// path/URL, a per-source track count, a remote's health/telemetry line (plus
/// an "update available" cue, see [`remote_update_available`], when its
/// live index version has moved past the one last synced), an "offline"
/// badge if a LOCAL root is currently unreachable, and a trailing remove/
/// disconnect control that drops the source and re-aggregates.
fn live_source_row(s: &State, p: &Palette, status: &SourceStatus, index: usize) -> El {
    let enabled = status.enabled;
    let unavailable = !status.available;
    let is_remote = matches!(status.kind, SourceKind::Remote { .. });

    // A local source's title/subtitle is its basename over its full path (as
    // before); a remote has no filesystem path, so its title is the host and
    // the subtitle is the full base URL.
    let (name, full_path) = match &status.kind {
        SourceKind::Local { path } => (basename(path), path.to_string_lossy().into_owned()),
        SourceKind::Remote { url } => (display_host(url), url.clone()),
    };

    // Leading control: the enable/disable toggle, for EITHER kind now (a
    // remote keeps its health dot alongside, toggle is user intent on/off,
    // dot is live reachability, and both read as useful at once). A local
    // root's toggle flips `set_folder_enabled` + rescans; a remote's flips
    // `set_remote_enabled` (sync, no network, just excludes its already-
    // fetched blobs from the aggregate) and persists via config.
    let leading = match &status.kind {
        SourceKind::Local { path } => {
            let toggle_for = path.clone();
            source_enable_toggle(index, enabled, p, move |st: &mut State| {
                let toggle_for = toggle_for.clone();
                scan_in_background(
                    st,
                    move |h| h.set_folder_enabled(&toggle_for, !enabled),
                    apply_and_save,
                    log_scan_error,
                );
            })
        }
        // A remote's leading slot is JUST the toggle, same shape/position as a
        // local root, its online/offline dot lives on the health line below
        // (next to the latency/version it describes), not crammed beside the box.
        SourceKind::Remote { url } => {
            let url_for = url.clone();
            source_enable_toggle(index, enabled, p, move |st: &mut State| {
                toggle_remote_enabled(st, url_for.clone(), !enabled);
            })
        }
    };

    // Name + kind badge over full path/URL. A disabled source reads inactive,
    // so its name dims to the secondary colour. Both lines truncate and the
    // column grows + shrinks to zero so a long path/URL can't shove the
    // count / ✕ off the card.
    let name_color = if enabled { p.fg } else { p.text_secondary };
    let mut identity = col()
        .grow(1.0)
        .min_w(space::NONE)
        .child(
            row()
                .gap(space::XS)
                .center_y()
                .child(
                    text(name.clone())
                        .font(type_::ITEM)
                        .color(name_color)
                        .truncate(),
                )
                .child(source_kind_badge(index, &status.kind, p)),
        )
        .child(
            text(full_path)
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .truncate(),
        );
    if let Some(health) = &status.remote {
        // Loading: a remote with nothing useful to show yet, never
        // probed (fresh off a connect) or a manual reconnect/resync in
        // flight for this already-live row, gets a "Connecting…"/
        // "Syncing…" line instead of the latency/version/last-checked trio,
        // which would otherwise render as three ", " placeholders at once.
        let loading = remote_row_is_loading(status, &s.remote_reconnecting);
        let is_reconnecting = match &status.kind {
            SourceKind::Remote { url } => s.remote_reconnecting.iter().any(|u| u == url),
            SourceKind::Local { .. } => false,
        };
        let line = if loading {
            let label = if is_reconnecting {
                t!("settings.syncingRow").to_string()
            } else {
                t!("settings.connectingRow").to_string()
            };
            remote_loading_line(index, s.scan_anim, label, p)
        } else {
            remote_health_line(index, health, p)
        };
        // The online/offline dot leads the telemetry line it describes.
        identity = identity.child(
            row()
                .gap(space::XS)
                .center_y()
                .child(health_dot(index, health.online, p))
                .child(line),
        );
        // The server's index is another format version: its tracks are missing
        // until one side updates, so say which.
        if let Some(skew) = status.index_skew {
            identity = identity.child(
                text(index_skew_text(skew))
                    .key(format!("source-index-skew-{index}"))
                    .font(type_::CAPTION)
                    .color(p.warning)
                    .wrap(),
            );
        }
        if let SourceKind::Remote { url } = &status.kind
            && health.online
            && remote_update_available(s, url, health)
        {
            let reconnecting = s.remote_reconnecting.iter().any(|u| u == url);
            identity = identity.child(
                row()
                    .key(format!("remote-update-{index}"))
                    .gap(space::SM)
                    .center_y()
                    .child(
                        text(t!("settings.remoteUpdateAvailable").to_string())
                            .font(type_::CAPTION)
                            .color(p.accent),
                    )
                    .child(remote_reconnect_button(
                        index,
                        url,
                        t!("settings.syncNow").to_string(),
                        reconnecting,
                        p,
                    )),
            );
        }
    }

    let mut r = row()
        // Key by POSITION, not basename: two sources can share a final path
        // component (D:\Music and E:\Music), and duplicate sibling keys are a
        // Rune hazard. `index` is unique within the card.
        .key(format!("source-{index}"))
        .gap(space::MD)
        .center_y()
        .padding(space::SM)
        .child(leading)
        .child(identity)
        .child(
            // Keyed so tests can assert the count renders without depending on the
            // (localized) label text.
            el().key(format!("count-{index}")).child(
                text(t!("settings.trackCount", count => status.track_count).to_string())
                    .font(type_::CAPTION)
                    .color(p.text_secondary),
            ),
        );
    // The health line + dot already surface a remote's offline state; this
    // generic badge stays for an unreachable LOCAL root (an unplugged drive)
    // only, so a remote doesn't show the same signal twice.
    if unavailable && !is_remote {
        r = r.child(
            el().key(format!("offline-{index}"))
                .child(text(t!("settings.offline").to_string()).color(p.text_secondary)),
        );
    }
    match &status.kind {
        SourceKind::Local { path } => {
            let remove_for = path.clone();
            r.child(
                el().key(format!("remove-{index}"))
                    .role("button")
                    .label(t!("queue.remove").to_string())
                    .focusable(true)
                    .padding(space::SNUG)
                    .radius(radius::SM)
                    .fill(p.muted)
                    .cursor(Cursor::Pointer)
                    .child(text("✕").color(p.text_secondary))
                    .on_press(move |st: &mut State| {
                        let remove_for = remove_for.clone();
                        scan_in_background(
                            st,
                            move |h| h.remove_folder(&remove_for),
                            apply_and_save,
                            log_scan_error,
                        );
                    }),
            )
        }
        SourceKind::Remote { url } => r.child(remote_remove_button(index, url, p)),
    }
}

/// A persisted remote with no live entry, it failed to reconnect at
/// launch, or a manual reconnect attempt is still in flight (Inc 6): the
/// row that keeps a configured remote from silently disappearing. Shows the
/// same Remote badge and offline dot a reachable-but-currently-down remote
/// would (no latency, there has been no successful probe yet to read one
/// from), the full URL, an "offline"/"reconnecting…" status line, and
/// Reconnect + Disconnect actions. `index` is this row's position in
/// [`merged_source_rows`]' merged list (not `s.sources`'), used only to key
/// its controls uniquely.
fn offline_remote_row(s: &State, p: &Palette, url: &str, index: usize) -> El {
    let reconnecting = s.remote_reconnecting.iter().any(|u| u == url);
    let status_text = if reconnecting {
        t!("settings.reconnecting").to_string()
    } else {
        t!("settings.offline").to_string()
    };
    let kind = SourceKind::Remote {
        url: url.to_string(),
    };
    let identity = col()
        .grow(1.0)
        .min_w(space::NONE)
        .child(
            row()
                .gap(space::XS)
                .center_y()
                .child(
                    text(display_host(url))
                        .font(type_::ITEM)
                        .color(p.text_secondary)
                        .truncate(),
                )
                .child(source_kind_badge(index, &kind, p)),
        )
        .child(
            text(url.to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .truncate(),
        )
        .child(
            text(status_text)
                .key(format!("remote-status-{index}"))
                .font(type_::CAPTION)
                .color(p.text_secondary),
        );

    row()
        .key(format!("source-offline-{index}"))
        .gap(space::MD)
        .center_y()
        .padding(space::SM)
        .child(health_dot(index, false, p))
        .child(identity)
        .child(remote_reconnect_button(
            index,
            url,
            t!("settings.reconnect").to_string(),
            reconnecting,
            p,
        ))
        .child(remote_relogin_button(index, url, reconnecting, p))
        .child(remote_remove_button(index, url, p))
}

/// The localized notice for a remote whose index is another format version.
fn index_skew_text(skew: soul_player_host::IndexSkew) -> String {
    use soul_player_host::IndexSkew::{ServerNewer, ServerOlder, Unreadable};
    match skew {
        ServerOlder { server, ours } => {
            t!("settings.indexSkewServerOlder", server => server, ours => ours)
        }
        ServerNewer { server, ours } => {
            t!("settings.indexSkewServerNewer", server => server, ours => ours)
        }
        Unreadable => t!("settings.indexSkewUnreadable"),
    }
    .to_string()
}

/// Whether a connected remote's row should show the "update available" cue:
/// its live health just reported a higher `index_version` than the one
/// recorded the last time this remote's catalog was actually synced
/// (`s.remote_synced_index`, written by `record_synced_index` after a
/// connect/reconnect, never by the health poller, which only pings
/// `/v0/ping` and never re-syncs, so it must never feed this). No recorded
/// sync yet reads as "no update" rather than a false positive.
fn remote_update_available(s: &State, url: &str, health: &RemoteHealth) -> bool {
    let Some(live) = health.index_version else {
        return false;
    };
    s.remote_synced_index
        .get(url)
        .is_some_and(|&synced| live > synced)
}

/// A remote row's reconnect/sync action, fires `reconnect_remote_now`, the
/// shared silent-refresh + re-sync path an offline row's Reconnect button
/// and a connected row's "update available" Sync-now button both drive
/// (only `label` differs). While `reconnecting`, it switches to the
/// disabled/inert shape `remote_connect_button` uses, so a double press (or
/// the periodic poller bringing the remote back mid-attempt) can't start a
/// second reconnect for the same url.
fn remote_reconnect_button(
    index: usize,
    url: &str,
    label: String,
    reconnecting: bool,
    p: &Palette,
) -> El {
    let base = el()
        .key(format!("remote-reconnect-{index}"))
        .role("button")
        .label(label.clone())
        .focusable(!reconnecting)
        .padding(space::SNUG)
        .radius(radius::SM)
        .fill(p.muted)
        .child(text(label).font(type_::LABEL).color(if reconnecting {
            p.text_secondary
        } else {
            p.accent
        }));
    if reconnecting {
        base.opacity(fx::DISABLED)
    } else {
        let url = url.to_string();
        base.cursor(Cursor::Pointer)
            .on_press(move |st: &mut State| reconnect_remote_now(st, url.clone()))
    }
}

/// A remote row's Disconnect (remove) control, the remote counterpart of a
/// local row's ✕: same glyph, same keyed/focusable/labelled shape and
/// placement, but it fires `disconnect_remote_source` (which also drops the
/// config entry and the keychain refresh token, a local root has neither)
/// instead of `remove_folder`. Shared by a connected row and an offline row
/// alike: giving up on a remote should work regardless of its current
/// health.
fn remote_remove_button(index: usize, url: &str, p: &Palette) -> El {
    let url = url.to_string();
    el().key(format!("remote-remove-{index}"))
        .role("button")
        .label(t!("settings.disconnectSource").to_string())
        .focusable(true)
        .padding(space::SNUG)
        .radius(radius::SM)
        .fill(p.muted)
        .cursor(Cursor::Pointer)
        .child(text("✕").color(p.text_secondary))
        .on_press(move |st: &mut State| disconnect_remote_source(st, url.clone()))
}

/// An offline remote row's "Sign in again" action: when a silent Reconnect
/// can't recover the source because its stored refresh token is dead (revoked,
/// or orphaned by an unclean exit mid-rotation), this re-runs the full browser
/// login for the SAME url via [`crate::relogin_remote`], minting a fresh
/// credential in one click instead of forcing a remove + re-add. Disabled
/// (inert) while a reconnect/relogin is already in flight for this url,
/// mirroring [`remote_reconnect_button`].
fn remote_relogin_button(index: usize, url: &str, reconnecting: bool, p: &Palette) -> El {
    let label = t!("settings.remoteSignIn").to_string();
    let base = el()
        .key(format!("remote-relogin-{index}"))
        .role("button")
        .label(label.clone())
        .focusable(!reconnecting)
        .padding(space::SNUG)
        .radius(radius::SM)
        .fill(p.muted)
        .child(text(label).font(type_::LABEL).color(if reconnecting {
            p.text_secondary
        } else {
            p.accent
        }));
    if reconnecting {
        base.opacity(fx::DISABLED)
    } else {
        let url = url.to_string();
        base.cursor(Cursor::Pointer)
            .on_press(move |st: &mut State| crate::relogin_remote(st, url.clone()))
    }
}

/// A 16px palette swatch with a hairline border.
fn swatch(c: Color, border: Color) -> El {
    el().w(16.0)
        .h(16.0)
        .radius(radius::XS)
        .fill(c)
        .border(1.0, border)
}

/// Six representative swatches for a palette: bg, card, primary, accent, fg, danger.
fn theme_swatches(pal: &Palette) -> El {
    row()
        .gap(space::XXS)
        .child(swatch(pal.bg, pal.border))
        .child(swatch(pal.card, pal.border))
        .child(swatch(pal.primary, pal.border))
        .child(swatch(pal.accent, pal.border))
        .child(swatch(pal.fg, pal.border))
        .child(swatch(pal.danger, pal.border))
}

/// A subtle ghost icon button for a theme card's actions (no fill; a hover wash).
/// Lives inside the clickable card, so its own press handles the action while the
/// card keeps select-on-press elsewhere.
fn theme_card_icon(
    key: String,
    glyph: &'static Icon,
    a11y: String,
    p: &Palette,
    on: impl Fn(&mut State) + 'static,
) -> El {
    el().key(key)
        .role("button")
        .label(a11y)
        .focusable(true)
        .padding(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .child(icon(glyph, 15.0).color(p.text_secondary))
        .on_press(move |st: &mut State| on(st))
}

/// Ghost icon button that opens a file dialog (a card's Export).
fn theme_card_icon_tx(
    key: String,
    glyph: &'static Icon,
    a11y: String,
    p: &Palette,
    on: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    el().key(key)
        .role("button")
        .label(a11y)
        .focusable(true)
        .padding(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .child(icon(glyph, 15.0).color(p.text_secondary))
        .on_press_tx(move |st: &mut State, tx: &mut Tx| on(st, tx))
}

/// One selectable theme tile: a header row (name + optional action icons) over a
/// swatch preview, a primary ring when active. Clicking the tile applies the
/// theme; the action icons handle their own press.
fn theme_card(
    id: &str,
    name: String,
    preview: El,
    active: bool,
    actions: Option<El>,
    p: &Palette,
) -> El {
    let id = id.to_string();
    let mut header = row().center_y().gap(space::XS).child(
        text(name.clone())
            .font(type_::ITEM)
            .color(p.fg)
            .grow(1.0)
            .truncate(),
    );
    if let Some(a) = actions {
        header = header.child(a);
    }
    col()
        .key(format!("theme-card-{id}"))
        .role("option")
        .label(name)
        .focusable(true)
        .gap(space::SM)
        .padding(space::MD)
        .radius(radius::MD)
        .cursor(Cursor::Pointer)
        .fill(p.muted)
        .border(2.0, if active { p.primary } else { p.border })
        .child(header)
        .child(preview)
        .on_press(move |s: &mut State| set_active_theme(s, id.clone()))
}

/// A small text-chip button that mutates state (used for the delete confirm,
/// where words are clearer than an icon).
fn theme_chip(key: String, label: String, p: &Palette, on: impl Fn(&mut State) + 'static) -> El {
    text(label)
        .font(type_::LABEL)
        .px(space::SNUG)
        .py(space::XXS)
        .radius(radius::SM)
        .key(key)
        .role("button")
        .focusable(true)
        .cursor(Cursor::Pointer)
        .fill(p.muted)
        .color(p.text_secondary)
        .on_press(move |st: &mut State| on(st))
}

/// An icon + label button that opens a file dialog (New, Import).
fn theme_icon_btn_tx(
    key: String,
    glyph: &'static Icon,
    label: String,
    p: &Palette,
    on: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(label.clone())
        .focusable(true)
        .center_y()
        .gap(space::XS)
        .px(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(p.muted)
        .child(icon(glyph, 16.0).color(p.text_secondary))
        .child(text(label).font(type_::LABEL).color(p.text_secondary))
        .on_press_tx(move |s: &mut State, tx: &mut Tx| on(s, tx))
}

/// The localized label for colour token `i` (0..13, in `theme::TOKEN_NAMES` order).
fn token_label(i: usize) -> String {
    match i {
        0 => t!("settings.themeTokenBg"),
        1 => t!("settings.themeTokenFg"),
        2 => t!("settings.themeTokenCard"),
        3 => t!("settings.themeTokenPrimary"),
        4 => t!("settings.themeTokenAccent"),
        5 => t!("settings.themeTokenMuted"),
        6 => t!("settings.themeTokenBorder"),
        7 => t!("settings.themeTokenTextSecondary"),
        8 => t!("settings.themeTokenOnline"),
        9 => t!("settings.themeTokenWarning"),
        10 => t!("settings.themeTokenDanger"),
        11 => t!("settings.themeTokenFormatLossless"),
        _ => t!("settings.themeTokenFormatDsd"),
    }
    .to_string()
}

/// A plain-language name for contrast `pair` (index into `theme::CONTRAST_PAIRS`),
/// e.g. "Text on the background". Shared by the picker's live readout and the
/// editor's warnings, so neither ever shows a raw `fg/bg` token pair.
fn contrast_pair_desc(pair: usize) -> String {
    match pair {
        0 => t!("settings.themePairFgBg"),
        1 => t!("settings.themePairFgCard"),
        2 => t!("settings.themePairBgPrimary"),
        3 => t!("settings.themePairSecondaryBg"),
        4 => t!("settings.themePairSecondaryCard"),
        5 => t!("settings.themePairAccentBg"),
        6 => t!("settings.themePairOnlineBg"),
        7 => t!("settings.themePairWarningBg"),
        _ => t!("settings.themePairDangerBg"),
    }
    .to_string()
}

/// The plain-language verdict + colour for a WCAG ratio: easy to read (meets AA,
/// green), large text only (meets AA for large text, amber, soft pairs), or hard
/// to read (red). A critical pair never gets the amber middle grade.
fn contrast_verdict(ratio: f32, critical: bool, p: &Palette) -> (Color, String) {
    if ratio >= crate::theme::AA_CONTRAST {
        (p.online, t!("settings.themeContrastEasy").to_string())
    } else if !critical && ratio >= crate::theme::AA_LARGE_CONTRAST {
        (p.warning, t!("settings.themeContrastLarge").to_string())
    } else {
        (p.danger, t!("settings.themeContrastHard").to_string())
    }
}

/// A human, localized sentence for a theme validation issue (import or editor),
/// never a raw token or ratio jargon.
fn theme_issue_text(issue: &crate::theme::ThemeIssue) -> String {
    use crate::theme::ThemeIssue as I;
    match issue {
        I::Contrast {
            pair,
            ratio,
            critical,
        } => {
            let what = contrast_pair_desc(*pair);
            let ratio = format!("{ratio:.1}");
            if *critical {
                t!("settings.themeIssueContrastBad", what => what, ratio => ratio)
            } else {
                t!("settings.themeIssueContrastLow", what => what, ratio => ratio)
            }
            .to_string()
        }
        I::BadColor { token } => {
            t!("settings.themeIssueBadColor", name => token_label(*token)).to_string()
        }
        I::ReservedName => t!("settings.themeIssueReserved").to_string(),
        I::BadId => t!("settings.themeIssueBadId").to_string(),
        I::EmptyName => t!("settings.themeIssueNoName").to_string(),
        I::VersionTooNew => t!("settings.themeIssueVersion").to_string(),
        I::NotJson => t!("settings.themeIssueNotJson").to_string(),
        I::Unreadable => t!("settings.themeIssueUnreadable").to_string(),
    }
}

/// A selectable theme card with its actions in the header. A custom theme can be
/// edited in place, exported, and deleted; a built-in can only be Duplicated (into
/// an editable custom) and exported. The actions handle their own press so they
/// don't fight the card's select-on-press. `system_dark` seeds a built-in's
/// resolved colours when it is duplicated.
fn theme_card_with_actions(
    spec: &crate::theme::ThemeSpec,
    display_name: String,
    is_custom: bool,
    s: &State,
    p: &Palette,
    system_dark: bool,
) -> El {
    let pal = Palette::from(spec);
    let confirming = is_custom && s.theme_delete_confirm.as_deref() == Some(spec.id.as_str());
    let actions = if confirming {
        let id = spec.id.clone();
        row()
            .gap(space::XS)
            .child(theme_chip(
                format!("theme-delete-confirm-{}", spec.id),
                t!("settings.themeDeleteConfirm").to_string(),
                p,
                move |st| crate::delete_custom_theme(st, &id),
            ))
            .child(theme_chip(
                format!("theme-delete-cancel-{}", spec.id),
                t!("settings.cancel").to_string(),
                p,
                crate::cancel_delete_theme,
            ))
    } else {
        let edit_id = spec.id.clone();
        // A custom theme is edited in place (its own JSON, hot-reloaded on save).
        // A built-in can't be changed, so it is Duplicated into a new custom
        // instead: Edit never silently spawns a copy, Duplicate clearly does.
        let edit = if is_custom {
            theme_card_icon(
                format!("theme-edit-{}", spec.id),
                &icons::PENCIL,
                t!("settings.themeEdit").to_string(),
                p,
                move |st| crate::open_theme_editor_edit(st, &edit_id),
            )
        } else {
            theme_card_icon(
                format!("theme-duplicate-{}", spec.id),
                &icons::COPY,
                t!("settings.themeDuplicate").to_string(),
                p,
                move |st| crate::open_theme_editor_fork(st, &edit_id, system_dark),
            )
        };
        let spec_for_export = spec.clone();
        let export = theme_card_icon_tx(
            format!("theme-export-{}", spec.id),
            &icons::DOWNLOAD,
            t!("settings.themeExport").to_string(),
            p,
            move |_s, tx| {
                let spec = spec_for_export.clone();
                let file_name = format!("{}.json", spec.id);
                tx.save_file(
                    FileDialogOptions {
                        title: t!("settings.themeExport").to_string(),
                        file_name: Some(file_name),
                        ..Default::default()
                    }
                    .filter("Theme (*.json)", &["json"]),
                    move |_s: &mut State, result, _tx| {
                        if let Ok(Some(path)) = result {
                            crate::export_theme_file(&spec, &path);
                        }
                    },
                );
            },
        );
        let mut r = row().gap(space::NONE).child(edit).child(export);
        if is_custom {
            let del_id = spec.id.clone();
            r = r.child(theme_card_icon(
                format!("theme-delete-{}", spec.id),
                &icons::TRASH,
                t!("settings.themeDelete").to_string(),
                p,
                move |st| crate::ask_delete_theme(st, del_id.clone()),
            ));
        }
        r
    };
    theme_card(
        &spec.id,
        display_name,
        theme_swatches(&pal),
        s.active_theme == spec.id,
        Some(actions),
        p,
    )
}

/// The theme-import button (icon + label): opens a file picker, then validates
/// and applies the chosen JSON theme.
fn theme_import_button(p: &Palette) -> El {
    theme_icon_btn_tx(
        "theme-import".into(),
        &icons::UPLOAD,
        t!("settings.themeImport").to_string(),
        p,
        move |_s, tx| {
            tx.open_file(
                FileDialogOptions {
                    title: t!("settings.themeImport").to_string(),
                    ..Default::default()
                }
                .filter("Theme (*.json)", &["json"]),
                move |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        crate::import_theme_file(s, &path);
                    }
                },
            );
        },
    )
}

/// The import outcome banner: errors in danger, warnings in the warning hue.
fn theme_feedback_banner(s: &State, p: &Palette) -> Option<El> {
    let fb = s.theme_feedback.as_ref()?;
    if fb.errors.is_empty() && fb.warnings.is_empty() {
        return None;
    }
    let mut col = col().key("theme-feedback").gap(space::XXS);
    for e in &fb.errors {
        col = col.child(
            text(theme_issue_text(e))
                .font(type_::CAPTION)
                .color(p.danger)
                .wrap(),
        );
    }
    for w in &fb.warnings {
        col = col.child(
            text(theme_issue_text(w))
                .font(type_::CAPTION)
                .color(p.warning)
                .wrap(),
        );
    }
    Some(col)
}

/// The Appearance theme picker: System (follows the OS), the built-in Day and
/// Night, then any custom themes, plus an Import button. Selecting one applies
/// it live; a custom theme can be exported or deleted.
fn theme_grid(s: &State, p: &Palette, system_dark: bool) -> El {
    let day = crate::theme::day();
    let night = crate::theme::night();
    // System previews both the Day and Night it switches between.
    let system_preview = row()
        .gap(space::XXS)
        .child(swatch(day.bg, day.border))
        .child(swatch(day.primary, day.border))
        .child(swatch(night.bg, night.border))
        .child(swatch(night.primary, night.border));
    let mut grid = row().gap(space::SM).flex_wrap();
    grid = grid.child(theme_card(
        "system",
        t!("settings.themeSystem").to_string(),
        system_preview,
        s.active_theme == "system",
        None,
        p,
    ));
    for spec in crate::theme::builtin_specs() {
        let name = match spec.id.as_str() {
            "day" => t!("settings.themeDay").to_string(),
            "night" => t!("settings.themeNight").to_string(),
            "spruce" => t!("settings.themeSpruce").to_string(),
            _ => spec.name.clone(),
        };
        grid = grid.child(theme_card_with_actions(
            &spec,
            name,
            false,
            s,
            p,
            system_dark,
        ));
    }
    for spec in &s.custom_themes {
        grid = grid.child(theme_card_with_actions(
            spec,
            spec.name.clone(),
            true,
            s,
            p,
            system_dark,
        ));
    }
    let new_button = theme_icon_btn_tx(
        "theme-new".into(),
        &icons::PLUS,
        t!("settings.themeNew").to_string(),
        p,
        move |s: &mut State, _tx| crate::open_theme_editor_new(s, system_dark),
    );
    let mut out = col().gap(space::MD).child(grid).child(
        row()
            .gap(space::SM)
            .flex_wrap()
            .child(new_button)
            .child(theme_import_button(p)),
    );
    if let Some(banner) = theme_feedback_banner(s, p) {
        out = out.child(banner);
    }
    out
}

/// The Appearance tab's theme section, as its own card: a heading over the
/// picker grid and the New / Import actions.
fn theme_section_card(s: &State, p: &Palette, system_dark: bool) -> El {
    card("theme", p)
        .child(heading(
            t!("settings.theme").to_string(),
            t!("settings.themeChooseDesc").to_string(),
            p,
        ))
        .child(theme_grid(s, p, system_dark))
}

/// A rune [`Color`] from a `#rrggbb` string, falling back to `muted` if it does
/// not parse (so a mid-edit value never crashes a swatch).
fn color_or(hex: &str, fallback: Color) -> Color {
    rune::color::hex(hex).unwrap_or(fallback)
}

/// A rune [`Color`] from an HSV triple (via the theme crate's `hsv_to_hex`), for
/// the picker's gradient tracks and pure-hue backdrop.
fn hsv_color(hsv: [f32; 3]) -> Color {
    rune::color::hex(&crate::theme::hsv_to_hex(hsv)).unwrap_or(Color::BLACK)
}

/// A draggable picker handle: a white ring (with a faint dark outline for
/// visibility on light colours) centred on the point `(x, y)`.
fn picker_handle(x: f32, y: f32, size: f32) -> El {
    el().absolute(x, y)
        .w(size)
        .h(size)
        .radius(radius::FULL)
        .border(2.0, Color::WHITE)
        .shadow(0.0, 3.0, Color::BLACK.alpha(0.55))
}

/// One editable token row in the theme editor: a prominent swatch and the hex
/// value, both opening the colour picker for that token. The selected row is
/// washed in the primary tint. Keys keep the raw token name (stable across
/// locales): `theme-editor-swatch-bg`, `theme-editor-color-bg`.
fn theme_token_row(i: usize, draft: &crate::theme::ThemeSpec, s: &State, p: &Palette) -> El {
    let raw = crate::theme::TOKEN_NAMES[i];
    let label = token_label(i);
    let hex = draft.colors.get(i);
    let valid = crate::theme::parse_hex6(hex).is_some();
    let sw_color = color_or(hex, p.muted);
    let selected = s.theme_edit_token == Some(i);

    let swatch_btn = el()
        .key(format!("theme-editor-swatch-{raw}"))
        .role("button")
        .label(label.clone())
        .focusable(true)
        .w(26.0)
        .h(26.0)
        .radius(radius::SM)
        .fill(sw_color)
        .border(
            if selected { 2.0 } else { 1.0 },
            if selected { p.primary } else { p.border },
        )
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut State| crate::theme_edit_token_start(st, i));

    // The whole row is the click target; the picker opens in the preview pane.
    row()
        .key(format!("theme-editor-row-{raw}"))
        .role("button")
        .label(label.clone())
        .focusable(true)
        .w_full()
        .center_y()
        .gap(space::SM)
        .px(space::XS)
        .py(space::XS)
        .radius(radius::SM)
        .fill(if selected {
            p.primary.alpha(fx::SELECTED)
        } else {
            Color::TRANSPARENT
        })
        .hover(p.fg.alpha(fx::HOVER))
        .cursor(Cursor::Pointer)
        .child(swatch_btn)
        .child(
            text(label)
                .font(type_::BODY)
                .color(p.fg)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            text(hex.to_string())
                .font(type_::CAPTION.mono())
                .color(if valid { p.text_secondary } else { p.danger })
                .key(format!("theme-editor-color-{raw}"))
                .label(token_label(i)),
        )
        .on_press(move |st: &mut State| crate::theme_edit_token_start(st, i))
}

/// The colour picker, shown in the editor's right pane while a token is selected:
/// a 2D saturation/value field, a rainbow hue bar, the hex entry, and the live
/// WCAG contrast of this colour against the surfaces it must stay readable on.
fn theme_color_picker(
    i: usize,
    draft: &crate::theme::ThemeSpec,
    s: &State,
    p: &Palette,
    cx: &Cx<State>,
) -> El {
    let raw = crate::theme::TOKEN_NAMES[i];
    let label = token_label(i);
    let hex = draft.colors.get(i).to_string();
    let valid = crate::theme::parse_hex6(&hex).is_some();
    let hsv = s
        .theme_edit_hsv
        .or_else(|| crate::theme::hex_to_hsv(&hex))
        .unwrap_or([0.0, 0.0, 0.0]);
    let [h, sat, val] = hsv;
    let cur = color_or(&hex, p.muted);

    // --- Saturation / value field (2D drag). Base is the pure hue; a white
    // left-to-right wash sets saturation, a black top-to-bottom wash sets value.
    let sv_key = format!("theme-picker-sv-{raw}");
    let sv_wh = cx.layout_size(&sv_key).unwrap_or([248.0, 150.0]);
    let (sv_w, sv_h) = (sv_wh[0], sv_wh[1]);
    let hsize = 14.0;
    let sv_hx = (sat * sv_w - hsize / 2.0).clamp(-hsize / 2.0, sv_w - hsize / 2.0);
    let sv_hy = ((1.0 - val) * sv_h - hsize / 2.0).clamp(-hsize / 2.0, sv_h - hsize / 2.0);
    let sv = el()
        .key(sv_key)
        .role("slider")
        .label(t!("settings.themePickerSatVal").to_string())
        .focusable(true)
        .w_full()
        .h(150.0)
        .radius(radius::SM)
        .fill(hsv_color([h, 1.0, 1.0]))
        .border(1.0, p.border)
        .cursor(Cursor::Crosshair)
        .child(
            el().absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .radius(radius::SM)
                .linear_gradient(90.0, [(0.0, Color::WHITE), (1.0, Color::WHITE.alpha(0.0))]),
        )
        .child(
            el().absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .radius(radius::SM)
                .linear_gradient(180.0, [(0.0, Color::BLACK.alpha(0.0)), (1.0, Color::BLACK)]),
        )
        .child(picker_handle(sv_hx, sv_hy, hsize))
        .on_drag(move |st: &mut State, d: &mut Drag, tx: &mut Tx| {
            if d.phase == Phase::Up && d.cancelled() {
                return;
            }
            let sat = (d.x / d.w.max(1.0)).clamp(0.0, 1.0);
            let val = (1.0 - d.y / d.h.max(1.0)).clamp(0.0, 1.0);
            crate::theme_picker_set_sv(st, sat, val);
            tx.instant();
        });

    // --- Hue bar (1D drag), a full-spectrum rainbow track.
    let hue_key = format!("theme-picker-hue-{raw}");
    let hue_w = cx.layout_size(&hue_key).map(|wh| wh[0]).unwrap_or(248.0);
    let hue_hx = (h / 360.0 * hue_w - hsize / 2.0).clamp(-hsize / 2.0, hue_w - hsize / 2.0);
    let rainbow = [
        (0.0, hsv_color([0.0, 1.0, 1.0])),
        (1.0 / 6.0, hsv_color([60.0, 1.0, 1.0])),
        (2.0 / 6.0, hsv_color([120.0, 1.0, 1.0])),
        (3.0 / 6.0, hsv_color([180.0, 1.0, 1.0])),
        (4.0 / 6.0, hsv_color([240.0, 1.0, 1.0])),
        (5.0 / 6.0, hsv_color([300.0, 1.0, 1.0])),
        (1.0, hsv_color([0.0, 1.0, 1.0])),
    ];
    let hue = el()
        .key(hue_key)
        .role("slider")
        .label(t!("settings.themePickerHue").to_string())
        .focusable(true)
        .w_full()
        .h(16.0)
        .radius(radius::FULL)
        .linear_gradient(90.0, rainbow)
        .border(1.0, p.border)
        .cursor(Cursor::ResizeColumn)
        .child(picker_handle(hue_hx, 1.0, hsize))
        .on_drag(move |st: &mut State, d: &mut Drag, tx: &mut Tx| {
            if d.phase == Phase::Up && d.cancelled() {
                return;
            }
            let hue = (d.x / d.w.max(1.0)).clamp(0.0, 1.0) * 360.0;
            crate::theme_picker_set_hue(st, hue);
            tx.instant();
        });

    // --- Hex entry: a live swatch + the editable #rrggbb field.
    let hex_input = text_input(&s.theme_edit_buf, type_::BODY.mono())
        .key(format!("theme-editor-color-input-{raw}"))
        .label(label.clone())
        .single_line()
        .grow(1.0)
        .min_w(0.0)
        .px(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .fill(p.muted)
        .color(if valid { p.fg } else { p.danger })
        .on_edit(|st: &mut State| &mut st.theme_edit_buf)
        .on_submit(|st: &mut State, _tx| crate::theme_commit_hex(st));
    let hex_row = row()
        .center_y()
        .gap(space::SM)
        .child(
            el().w(30.0)
                .h(30.0)
                .radius(radius::SM)
                .fill(cur)
                .border(1.0, p.border),
        )
        .child(hex_input);

    // --- Live contrast of this colour against every surface it must read on.
    let pairs = crate::theme::contrast_pairs_for(i);
    let mut col_body = col()
        .key(format!("theme-picker-{raw}"))
        .gap(space::MD)
        .child(
            row()
                .center_y()
                .gap(space::SM)
                .child(
                    text(label)
                        .font(type_::LABEL)
                        .color(p.fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(theme_chip(
                    "theme-picker-done".into(),
                    t!("settings.themeDone").to_string(),
                    p,
                    crate::close_theme_picker,
                )),
        )
        .child(sv)
        .child(hue)
        .child(hex_row);
    if !pairs.is_empty() {
        let mut contrast = col().gap(space::XS).child(
            text(t!("settings.themeContrast").to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary),
        );
        for (pair, ink, surface, crit) in pairs {
            contrast = contrast.child(picker_contrast_row(pair, ink, surface, crit, draft, p));
        }
        col_body = col_body.child(contrast);
    }
    col_body
}

/// One row of the picker's contrast readout: a chip showing the ink colour as a
/// dot on its surface, a plain-language description of the pair ("Text on the
/// background"), and a plain verdict with the exact ratio ("Easy to read ·
/// 15.7:1"). A critical pair that fails AA blocks the save; a soft one warns.
fn picker_contrast_row(
    pair: usize,
    ink: usize,
    surface: usize,
    critical: bool,
    draft: &crate::theme::ThemeSpec,
    p: &Palette,
) -> El {
    let fg = color_or(draft.colors.get(ink), p.fg);
    let bg = color_or(draft.colors.get(surface), p.bg);
    let ratio = crate::theme::contrast(draft.colors.get(ink), draft.colors.get(surface));
    let (vcolor, verdict) = contrast_verdict(ratio, critical, p);
    row()
        .center_y()
        .gap(space::SM)
        .child(
            // The ink colour as a dot on its surface, so the pair being measured
            // reads at a glance.
            el().w(28.0)
                .h(28.0)
                .radius(radius::SM)
                .fill(bg)
                .border(1.0, p.border)
                .center()
                .child(el().w(12.0).h(12.0).radius(radius::FULL).fill(fg)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(contrast_pair_desc(pair))
                        .font(type_::CAPTION)
                        .color(p.fg)
                        .truncate(),
                )
                .child(
                    text(format!("{verdict} · {ratio:.1}:1"))
                        .font(type_::CAPTION)
                        .color(vcolor)
                        .truncate(),
                ),
        )
}

/// A small live preview of the draft palette: a card with the theme name, a
/// secondary line, a primary button, and the status dots.
/// A subtle format-badge pill, matching the Tracks table's style: the format
/// colour as text on a faint wash of itself.
fn theme_pill(label: &str, color: rune::Color, _pal: &Palette) -> El {
    text(label.to_string())
        .font(type_::CAPTION)
        .px(space::XS)
        .py(space::XXS)
        .radius(radius::XS)
        .fill(color.alpha(0.18))
        .color(color)
}

/// A status legend item: a coloured dot and its label, so each status colour is
/// read in context (and `warning` is clearly visible, not just a bare dot).
fn theme_status_item(dot: rune::Color, label: String, pal: &Palette) -> El {
    row()
        .center_y()
        .gap(space::XS)
        .child(el().w(9.0).h(9.0).radius(radius::FULL).fill(dot))
        .child(text(label).font(type_::CAPTION).color(pal.fg))
}

/// A mock track row for the preview: a small cover, title over artist, and a
/// format badge, so the card surface, text hierarchy and badge all read in list
/// context.
fn theme_preview_entry(
    title: &str,
    artist: &str,
    badge: &str,
    badge_color: rune::Color,
    pal: &Palette,
) -> El {
    row()
        .center_y()
        .gap(space::SM)
        .px(space::XS)
        .py(space::XS)
        .radius(radius::SM)
        .fill(pal.card)
        .child(el().w(28.0).h(28.0).radius(radius::XS).fill(pal.muted))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(title.to_string())
                        .font(type_::CAPTION)
                        .color(pal.fg)
                        .truncate(),
                )
                .child(
                    text(artist.to_string())
                        .font(type_::CAPTION)
                        .color(pal.text_secondary)
                        .truncate(),
                ),
        )
        .child(theme_pill(badge, badge_color, pal))
}

/// A realistic, validated live preview: the theme applied to a now-playing card
/// and a short track list (surfaces, text hierarchy, the primary action, format
/// badges) with a status legend. Every token appears in a real context, so a bad
/// choice shows immediately. Demo titles are placeholders, not translated.
fn theme_preview_block(name: &str, pal: &Palette) -> El {
    let flac = "FLAC";
    let dsd = "DSD";
    let (t1, a1) = ("Nightfall", "Aurora Fields");
    let (t2, a2) = ("Open Skies", "Beacon");

    // The now-playing card: cover, title over artist, and a Play action.
    let now = row()
        .center_y()
        .gap(space::SM)
        .fill(pal.card)
        .padding(space::SM)
        .radius(radius::SM)
        .border(1.0, pal.border)
        .child(
            el().w(40.0)
                .h(40.0)
                .radius(radius::XS)
                .fill(pal.primary.alpha(0.28))
                .border(1.0, pal.border),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(name.to_string())
                        .font(type_::ITEM_STRONG)
                        .color(pal.fg)
                        .truncate(),
                )
                .child(
                    text(a1.to_string())
                        .font(type_::CAPTION)
                        .color(pal.text_secondary)
                        .truncate(),
                ),
        )
        .child(
            text(t!("settings.themePreviewPlay").to_string())
                .font(type_::LABEL)
                .px(space::SM)
                .py(space::XXS)
                .radius(radius::SM)
                .fill(pal.primary)
                .color(pal.bg),
        );

    col()
        .key("theme-preview")
        .gap(space::SM)
        .padding(space::MD)
        .radius(radius::MD)
        .fill(pal.bg)
        .border(1.0, pal.border)
        .child(
            text(t!("settings.themePreviewNowPlaying").to_string())
                .font(type_::LABEL)
                .color(pal.text_secondary),
        )
        .child(now)
        .child(
            col()
                .gap(space::XXS)
                .child(theme_preview_entry(t1, a1, flac, pal.format_lossless, pal))
                .child(theme_preview_entry(t2, a2, dsd, pal.format_dsd, pal)),
        )
        .child(
            row()
                .gap(space::MD)
                .flex_wrap()
                .child(theme_status_item(pal.online, token_label(8), pal))
                .child(theme_status_item(pal.warning, token_label(9), pal))
                .child(theme_status_item(pal.danger, token_label(10), pal)),
        )
}

/// A small section label inside the editor (web-form convention).
fn editor_section_label(text_s: String, p: &Palette) -> El {
    text(text_s).font(type_::LABEL).color(p.text_secondary)
}

/// The colour tokens grouped by role, so the editor reads as a few short lists
/// instead of one flat wall of thirteen. Indices are into `theme::TOKEN_NAMES`.
const TOKEN_GROUPS: [&[usize]; 5] = [
    &[0, 2, 5, 6], // Surfaces: bg, card, muted, border
    &[1, 7],       // Text: fg, text_secondary
    &[3, 4],       // Brand: primary, accent
    &[8, 9, 10],   // Status: online, warning, danger
    &[11, 12],     // Format badges: lossless, dsd
];

/// The localized heading for colour group `gi` (0..5).
fn group_label(gi: usize) -> String {
    match gi {
        0 => t!("settings.themeGroupSurfaces"),
        1 => t!("settings.themeGroupText"),
        2 => t!("settings.themeGroupBrand"),
        3 => t!("settings.themeGroupStatus"),
        _ => t!("settings.themeGroupBadges"),
    }
    .to_string()
}

/// The editor's name field: a label over a full-width, comfortably padded text
/// input (a dedicated field rather than the thinner remote-connect one).
fn theme_name_field(s: &State, p: &Palette) -> El {
    col()
        .gap(space::XS)
        .child(
            text(t!("settings.themeName").to_string())
                .font(type_::LABEL)
                .color(p.text_secondary),
        )
        .child(
            text_input(&s.theme_name_buf, type_::BODY)
                .key("theme-editor-name")
                .label(t!("settings.themeName").to_string())
                .single_line()
                .w_full()
                .px(space::SM)
                .py(space::SM)
                .radius(radius::SM)
                .fill(p.muted)
                .color(p.fg)
                .border(1.0, p.border)
                .on_edit(|st: &mut State| &mut st.theme_name_buf),
        )
}

/// The editor's Dark-theme control: a labelled row with a compact On/Off toggle
/// (matching the Loudness-columns toggle), not a full-width filled bar.
fn theme_dark_toggle_row(on: bool, p: &Palette) -> El {
    row()
        .center_y()
        .gap(space::SM)
        .child(
            text(t!("settings.themeDarkToggle").to_string())
                .font(type_::ITEM)
                .color(p.fg)
                .grow(1.0),
        )
        .child(
            el().key("theme-editor-dark")
                .role("button")
                .label(t!("settings.themeDarkToggle").to_string())
                .focusable(true)
                .padding(space::SM)
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .fill(if on { p.primary } else { p.muted })
                .child(
                    text(if on {
                        t!("settings.on").to_string()
                    } else {
                        t!("settings.off").to_string()
                    })
                    .color(if on { p.bg } else { p.fg }),
                )
                .on_press(crate::theme_editor_toggle_dark),
        )
}

/// The theme editor modal: an Identity section (name + dark), a responsive grid
/// of the 13 colour tokens, a live preview, a validation summary (including a
/// duplicate-name error), and Cancel / Save. `None` when closed. Width follows
/// the window so it stays usable on a narrow one.
pub fn theme_editor_overlay(s: &State, p: &Palette, cx: &Cx<State>) -> Option<El> {
    let ed = s.theme_editor.as_ref()?;
    let draft = crate::theme_editor_draft(s).unwrap_or_else(|| ed.draft.clone());
    // `p` is the active theme's palette (the app's one consistent theme); the
    // editor chrome uses it so the dialog always matches the app around it. The
    // theme being edited is shown in the preview pane + picker, below.
    let title = if ed.editing_existing.is_some() {
        t!("settings.themeEditTitle").to_string()
    } else {
        t!("settings.themeNew").to_string()
    };

    // Responsive: cap the dialog to the window width, so a narrow window still
    // fits (the colour grid reflows from three columns down to one).
    let vw = cx.layout_size("app-root").map(|wh| wh[0]).unwrap_or(1100.0);
    let dialog_w = (vw - 96.0).clamp(300.0, 900.0);

    // Identity: name + dark toggle.
    let identity = col()
        .gap(space::MD)
        .child(theme_name_field(s, p))
        .child(theme_dark_toggle_row(draft.dark, p));

    // The form: identity, then the colour tokens in short role-grouped lists.
    let mut form = col()
        .gap(space::LG)
        .child(identity)
        .child(editor_section_label(
            t!("settings.themeColors").to_string(),
            p,
        ));
    for (gi, indices) in TOKEN_GROUPS.iter().enumerate() {
        let mut rows = row().gap(space::MD).flex_wrap();
        for &i in indices.iter() {
            rows = rows.child(
                col()
                    .min_w(240.0)
                    .grow(1.0)
                    .child(theme_token_row(i, &draft, s, p)),
            );
        }
        form = form.child(
            col()
                .gap(space::SM)
                .child(
                    text(group_label(gi))
                        .font(type_::LABEL)
                        .color(p.text_secondary),
                )
                .child(rows),
        );
    }

    // The validated live preview (only when every colour parses) + messages.
    let preview = match draft.try_palette() {
        Some(pal) => theme_preview_block(&draft.name, &pal),
        None => text(t!("settings.themePreview").to_string())
            .font(type_::CAPTION)
            .color(p.text_secondary),
    };
    let result = crate::theme::validate_spec(&draft);
    let collides = crate::theme_name_collides(s, &draft);
    let has_error = collides || !result.errors.is_empty();
    let mut messages = col().key("theme-editor-messages").gap(space::XXS);
    if collides {
        messages = messages.child(
            text(t!("settings.themeDuplicateName", name => draft.name.clone()).to_string())
                .key("theme-editor-dup-error")
                .font(type_::CAPTION)
                .color(p.danger)
                .wrap(),
        );
    }
    for e in &result.errors {
        messages = messages.child(
            text(theme_issue_text(e))
                .font(type_::CAPTION)
                .color(p.danger)
                .wrap(),
        );
    }
    for w in &result.warnings {
        messages = messages.child(
            text(theme_issue_text(w))
                .font(type_::CAPTION)
                .color(p.warning)
                .wrap(),
        );
    }
    // The right pane is the colour picker while a token is selected (its own live
    // contrast is the feedback you need while picking), otherwise the preview.
    let right_pane = match s.theme_edit_token {
        Some(i) => theme_color_picker(i, &draft, s, p, cx),
        None => preview,
    };
    let preview_col = col()
        .key("theme-editor-preview-col")
        .w(300.0)
        .gap(space::MD)
        .child(right_pane)
        .child(messages);

    // Two panes: the form scrolls on the left, the preview stays beside it on a
    // wide window and wraps underneath on a narrow one.
    let body = row()
        .gap(space::LG)
        .flex_wrap()
        .child(
            col()
                .key("theme-editor-scroll")
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .max_h(460.0)
                .grow(1.0)
                .min_w(300.0)
                .child(form),
        )
        .child(preview_col);

    let buttons = row()
        .gap(space::SM)
        .flex_wrap()
        .justify_end()
        .child(organize_button(
            "theme-editor-cancel",
            t!("settings.cancel").to_string(),
            false,
            p,
            crate::close_theme_editor,
        ))
        .child(organize_button(
            "theme-editor-save",
            t!("settings.themeSave").to_string(),
            !has_error,
            p,
            crate::save_theme_editor,
        ));

    let dialog = col()
        .key("theme-editor")
        .focus_group()
        .w(dialog_w)
        .max_h(700.0)
        .fill(p.card)
        .radius(radius::LG)
        .border_sides([1.0; 4], p.border)
        .padding(space::XL)
        .gap(space::LG)
        .child(text(title).font(type_::HEADING).color(p.fg).wrap())
        .child(body)
        .child(buttons)
        .modal(true, crate::close_theme_editor);

    Some(
        col()
            .key("theme-editor-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .center()
            .fill(Color::BLACK.alpha(0.45))
            .instant_changes()
            .child(dialog),
    )
}

/// One album-year source choice; the active source is filled with the primary
/// color (mirrors `theme_button`).
fn album_year_button(
    label: String,
    key: &str,
    src: AlbumYearSource,
    active: bool,
    p: &Palette,
) -> El {
    el().key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if active { p.primary } else { p.muted })
        .child(text(label).color(if active { p.bg } else { p.fg }))
        .on_press(move |s: &mut State| set_album_year(s, src))
}

/// The key identifying the language dropdown (its open state + panel anchor).
const LANG_PICKER: &str = "lang-picker";

/// The language choices as `(pref id, display title)`: "System" follows the OS
/// locale (its label localized), each shipped locale in its own native name. The
/// single source for both the dropdown's current-value label and its panel, keep
/// the ids in step with `crate::LOCALES`.
fn language_options() -> Vec<(String, String)> {
    vec![
        ("system".into(), t!("settings.langSystem").to_string()),
        ("en".into(), "English".into()),
        ("de".into(), "Deutsch".into()),
        ("es".into(), "Español".into()),
        ("zh".into(), "中文".into()),
        ("cs".into(), "Čeština".into()),
        ("ja".into(), "日本語".into()),
    ]
}

/// The current language's display label (falls back to System).
fn current_language_label(s: &State) -> String {
    language_options()
        .into_iter()
        .find(|(id, _)| id == &s.locale_pref)
        .map(|(_, title)| title)
        .unwrap_or_else(|| t!("settings.langSystem").to_string())
}

/// The language picker: the shared themed `dropdown` trigger (the original's
/// `Select`). Its floating panel is mounted at the root by [`settings_overlays`].
fn language_dropdown(s: &State, p: &Palette) -> El {
    dropdown::trigger(
        LANG_PICKER,
        current_language_label(s),
        t!("settings.language").to_string(),
        p,
    )
}

/// One output-device choice; the active device is filled with the primary color.
/// `choice` is the device this button selects (`None` = follow the system
/// default). Full-width so a long device name has room (the whole row is the hit
/// target), mirroring `theme_button`'s selected-fill treatment.
fn device_button(
    label: String,
    caption: Option<String>,
    key: &str,
    choice: Option<String>,
    active: bool,
    p: &Palette,
) -> El {
    let fg = if active { p.bg } else { p.fg };
    // `min_w(0)` + `truncate` so a long device name (e.g. "Speakers (Realtek(R)
    // Audio)") shortens with an ellipsis instead of spilling outside the card.
    let mut body = col()
        .gap(space::XS)
        .grow(1.0)
        .min_w(0.0)
        .child(text(label.clone()).color(fg).truncate());
    let mut a11y = label;
    if let Some(c) = caption {
        a11y = format!("{a11y}, {c}");
        body = body.child(
            text(c)
                .font(type_::CAPTION)
                .color(if active { p.bg } else { p.text_secondary })
                .truncate(),
        );
    }
    el().key(key.to_string())
        .role("button")
        .label(a11y)
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if active { p.primary } else { p.muted })
        .child(body)
        .on_press(move |s: &mut State| set_output_device(s, choice.clone()))
}

/// The picker caption for a device's connection: its transport, plus a "not
/// bit-perfect" warning for AirPlay / Bluetooth (they always transcode).
pub(crate) fn transport_caption(t: &Transport) -> String {
    let name = match t {
        Transport::BuiltIn => t!("settings.transportBuiltIn").to_string(),
        Transport::Usb => "USB".into(),
        Transport::Hdmi => "HDMI".into(),
        Transport::DisplayPort => "DisplayPort".into(),
        Transport::Thunderbolt => "Thunderbolt".into(),
        Transport::Bluetooth => "Bluetooth".into(),
        Transport::AirPlay => "AirPlay".into(),
        Transport::Virtual => t!("settings.transportVirtual").to_string(),
        Transport::Aggregate => t!("settings.transportAggregate").to_string(),
        Transport::Other(o) => o.clone(),
    };
    if t.can_be_bit_perfect() {
        name
    } else {
        format!("{name} · {}", t!("settings.notBitPerfect"))
    }
}

/// One ReplayGain mode choice; the active mode is filled with the primary color
/// (mirrors `theme_button` / `device_button`).
fn rg_mode_button(label: String, key: &str, mode: ReplayGainMode, active: bool, p: &Palette) -> El {
    el().key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if active { p.primary } else { p.muted })
        .child(text(label).color(if active { p.bg } else { p.fg }))
        .on_press(move |s: &mut State| set_replaygain_mode(s, mode))
}

/// One indexing-speed choice; the active mode is filled with the primary color
/// (mirrors [`rg_mode_button`]). Selecting it applies + persists via
/// [`set_indexing_mode`].
fn indexing_mode_button(
    label: String,
    key: &str,
    mode: IndexingMode,
    active: bool,
    p: &Palette,
) -> El {
    el().key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if active { p.primary } else { p.muted })
        .child(text(label).color(if active { p.bg } else { p.fg }))
        .on_press(move |s: &mut State| set_indexing_mode(s, mode))
}

/// The "Indexing speed" control for the Sources page: a heading whose description
/// is the *selected* mode's plain-language explanation, plus the three mode
/// buttons. Built idiot-proof: every option is visible and the help text tells
/// you exactly what the current choice does.
fn indexing_section(s: &State, p: &Palette) -> El {
    let mode = s.indexing_mode;
    let desc = match mode {
        IndexingMode::Automatic => t!("settings.indexingAutoDesc"),
        IndexingMode::Maximum => t!("settings.indexingMaxDesc"),
        IndexingMode::Gentle => t!("settings.indexingGentleDesc"),
    };
    col()
        .gap(space::SM)
        .child(heading(
            t!("settings.indexing").to_string(),
            desc.to_string(),
            p,
        ))
        .child(
            row()
                .gap(space::XS)
                .flex_wrap()
                .child(indexing_mode_button(
                    t!("settings.indexingModeAuto").to_string(),
                    "indexing-auto",
                    IndexingMode::Automatic,
                    mode == IndexingMode::Automatic,
                    p,
                ))
                .child(indexing_mode_button(
                    t!("settings.indexingModeMax").to_string(),
                    "indexing-max",
                    IndexingMode::Maximum,
                    mode == IndexingMode::Maximum,
                    p,
                ))
                .child(indexing_mode_button(
                    t!("settings.indexingModeGentle").to_string(),
                    "indexing-gentle",
                    IndexingMode::Gentle,
                    mode == IndexingMode::Gentle,
                    p,
                )),
        )
}

/// One background-loudness-analysis choice; mirrors [`indexing_mode_button`]. Selecting it
/// applies + persists via [`set_loudness_analysis_mode`].
fn loudness_mode_button(
    label: String,
    key: &str,
    mode: LoudnessAnalysisMode,
    active: bool,
    p: &Palette,
) -> El {
    el().key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if active { p.primary } else { p.muted })
        .child(text(label).color(if active { p.bg } else { p.fg }))
        .on_press(move |s: &mut State| set_loudness_analysis_mode(s, mode))
}

/// The "Background loudness analysis" control: a heading whose description is the selected
/// mode's plain-language explanation, plus the three mode buttons. Governs the scan-time
/// Tier-2 sweep that fills the library loudness/DR column. Throttled yields to active
/// playback so the sweep never causes dropouts; Off is zero background CPU.
fn loudness_analysis_section(s: &State, p: &Palette) -> El {
    let mode = s.loudness_mode;
    let desc = match mode {
        LoudnessAnalysisMode::Off => t!("settings.loudnessOffDesc"),
        LoudnessAnalysisMode::Throttled => t!("settings.loudnessThrottledDesc"),
        LoudnessAnalysisMode::Full => t!("settings.loudnessFullDesc"),
    };
    let mut c = col()
        .gap(space::SM)
        .child(heading(
            t!("settings.loudnessAnalysis").to_string(),
            desc.to_string(),
            p,
        ))
        .child(
            row()
                .gap(space::XS)
                .flex_wrap()
                .child(loudness_mode_button(
                    t!("settings.loudnessModeOff").to_string(),
                    "loudness-off",
                    LoudnessAnalysisMode::Off,
                    mode == LoudnessAnalysisMode::Off,
                    p,
                ))
                .child(loudness_mode_button(
                    t!("settings.loudnessModeThrottled").to_string(),
                    "loudness-throttled",
                    LoudnessAnalysisMode::Throttled,
                    mode == LoudnessAnalysisMode::Throttled,
                    p,
                ))
                .child(loudness_mode_button(
                    t!("settings.loudnessModeFull").to_string(),
                    "loudness-full",
                    LoudnessAnalysisMode::Full,
                    mode == LoudnessAnalysisMode::Full,
                    p,
                )),
        );
    // Live sweep progress: how many tracks are still queued for analysis. Shown only while
    // the sweep has work left; it fades out once the library is fully analyzed.
    if s.analysis_pending > 0 {
        c = c.child(
            text(t!("settings.loudnessAnalyzing", count => s.analysis_pending).to_string())
                .key("loudness-analyzing")
                .color(p.text_secondary),
        );
    }
    c
}

// ── Cards (one per settings group) ───────────────────────────────────────────

/// Appearance: a System / Light / Dark theme override.
/// A show/hide toggle for one primary nav item: filled primary when shown,
/// muted when hidden. Clicking flips it (persisted). The now-showing route can
/// be hidden too, the Settings gear stays in the footer, so the nav can never
/// strand the user.
fn nav_toggle(id: &'static str, visible: bool, p: &Palette) -> El {
    el().key(format!("nav-toggle-{id}"))
        .role("button")
        .label(nav_label(id))
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if visible { p.primary } else { p.muted })
        .child(
            text(if visible {
                t!("settings.navShown").to_string()
            } else {
                t!("settings.navHidden").to_string()
            })
            .color(if visible { p.bg } else { p.fg }),
        )
        .on_press(move |s: &mut State| set_nav_visible(s, id, !s.nav_visible(id)))
}

/// Navigation: one show/hide toggle per primary sidebar item, so the user
/// decides which pages appear (the original's configurable nav).
fn navigation_card(s: &State, p: &Palette) -> El {
    let mut c = card("navigation", p).child(heading(
        t!("settings.navigation").to_string(),
        t!("settings.navigationDesc").to_string(),
        p,
    ));
    for def in NAV_DEFS {
        c = c.child(
            row()
                .key(format!("nav-row-{}", def.id))
                .center_y()
                .child(
                    text(nav_label(def.id))
                        .font(type_::ITEM)
                        .color(p.fg)
                        .grow(1.0),
                )
                .child(nav_toggle(def.id, s.nav_visible(def.id), p)),
        );
    }
    c
}

fn appearance_card(s: &State, p: &Palette) -> El {
    card("appearance", p)
        .child(heading(
            t!("settings.appearance").to_string(),
            t!("settings.appearanceDesc").to_string(),
            p,
        ))
        .child(
            row()
                .key("album-year-row")
                .center_y()
                .gap(space::SM)
                .flex_wrap()
                .child(
                    text(t!("settings.albumYear").to_string())
                        .font(type_::ITEM)
                        .color(p.fg)
                        .grow(1.0),
                )
                .child(
                    row()
                        .gap(space::XS)
                        .child(album_year_button(
                            t!("settings.albumYearOriginal").to_string(),
                            "album-year-original",
                            AlbumYearSource::Original,
                            s.album_year == AlbumYearSource::Original,
                            p,
                        ))
                        .child(album_year_button(
                            t!("settings.albumYearRelease").to_string(),
                            "album-year-release",
                            AlbumYearSource::Release,
                            s.album_year == AlbumYearSource::Release,
                            p,
                        )),
                ),
        )
        .child(
            row()
                .key("loudness-columns-row")
                .center_y()
                .gap(space::SM)
                .flex_wrap()
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(space::XXS)
                        .child(
                            text(t!("settings.loudnessColumns").to_string())
                                .font(type_::ITEM)
                                .color(p.fg),
                        )
                        .child(
                            text(t!("settings.loudnessColumnsDesc").to_string())
                                .font(type_::CAPTION)
                                .color(p.text_secondary)
                                .wrap(),
                        ),
                )
                .child(loudness_columns_toggle(s.show_loudness_columns, p)),
        )
}

/// The loudness-columns on/off switch (a filled pill), persisted via
/// [`set_show_loudness_columns`]. Filled `primary` when the per-track DR/LUFS columns
/// are shown, muted when hidden.
fn loudness_columns_toggle(on: bool, p: &Palette) -> El {
    el().key("loudness-columns-toggle")
        .role("button")
        .label(t!("settings.loudnessColumns").to_string())
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if on { p.primary } else { p.muted })
        .child(
            text(if on {
                t!("settings.on").to_string()
            } else {
                t!("settings.off").to_string()
            })
            .color(if on { p.bg } else { p.fg }),
        )
        .on_press(move |s: &mut State| set_show_loudness_columns(s, !s.show_loudness_columns))
}

/// Language: a dropdown of System (follow the OS) plus each shipped locale in its
/// native name.
fn language_card(s: &State, p: &Palette) -> El {
    card("language", p)
        .child(heading(
            t!("settings.language").to_string(),
            t!("settings.languageDesc").to_string(),
            p,
        ))
        .child(language_dropdown(s, p))
}

/// Music Data: the watched-folder set (+ Add Source / Rescan, one row per
/// folder). Named like the original soul-player so the heading doesn't clash
/// with the sidebar's "Tracks" library view.
fn music_data_card(s: &State, p: &Palette) -> El {
    let mut c = card("sources", p).child(
        row()
            .w_full()
            .gap(space::MD)
            // Keep the heading readable (a min width) and grow it to fill; group the
            // action buttons so, when the card is too narrow for all three on one line,
            // `flex_wrap` drops the WHOLE button group to its own line below the heading
            // instead of crushing the heading to a sliver and ballooning the buttons.
            // `items_start` keeps the buttons at their natural height (no cross-stretch).
            .items_start()
            .flex_wrap()
            .child(
                heading(
                    t!("settings.musicData").to_string(),
                    t!("settings.musicDataDesc").to_string(),
                    p,
                )
                .grow(1.0)
                .min_w(180.0),
            )
            .child(
                row()
                    .gap(space::SM)
                    .items_center()
                    .child(rescan_button(p))
                    .child(add_source_trigger(p)),
            ),
    );
    // A missing-files notice from the most recent scan (host `Event::TracksMissing`),
    // cleared on the next Sources refresh. Accent colour so it reads as "action
    // needed" (the Task 9 "Review" affordance opens the per-file list). `wrap` so a
    // long locale string can't push it off the card.
    if let Some((_root, count)) = &s.missing_notice {
        c = c.child(
            text(tn("settings.missingFilesNotice", *count))
                .key("missing-notice")
                .color(p.accent)
                .wrap(),
        );
    }
    // A reassuring "found again" notice (host `Event::TracksRelinked`), secondary
    // colour: nothing is broken, files that had gone missing are back.
    if let Some((_root, count)) = &s.found_again_notice {
        c = c.child(
            text(tn("settings.missingFilesFoundAgain", *count))
                .key("found-again-notice")
                .color(p.text_secondary)
                .wrap(),
        );
    }
    // A one-time "library identity rebuilt" notice (host `Event::LibraryIdentityRebuilt`):
    // the root's durable identity was lost, so a cold scan minted a new `source_uid`
    // and the app re-attached playlists + custom covers by file path. Secondary
    // colour: nothing was lost, it is reassurance (the re-attach already ran).
    if let Some(root) = &s.identity_rebuilt_notice {
        let name = basename(root);
        c = c.child(
            text(t!("settings.identityRebuiltNotice", name => name).to_string())
                .key("identity-rebuilt-notice")
                .color(p.text_secondary)
                .wrap(),
        );
    }
    // What the last scan passed over (host `Event::TracksSkipped`), cleared on the
    // next Sources refresh like the deletion warning above. Secondary colour, not
    // accent: nothing is broken and no action is required, it exists so a user
    // whose files are missing can see WHY instead of assuming a broken scan.
    if let Some((root, groups)) = &s.skip_notice {
        c = c.child(
            text(skip_notice_text(root, groups))
                .key("skip-notice")
                .color(p.text_secondary)
                .wrap(),
        );
    }
    // The user tried to add a source past the cap (see `open_add_source_menu`): say why, in
    // accent so it reads as "action needed" (remove one first), not a passive note.
    if s.source_limit_notice {
        c = c.child(
            text(t!("settings.sourceLimit", max => soul_player_host::MAX_SOURCES).to_string())
                .key("source-limit-notice")
                .color(p.accent)
                .wrap(),
        );
    }
    let rows = merged_source_rows(s);
    if rows.is_empty() {
        c = c.child(text(t!("settings.noSources").to_string()).color(p.text_secondary));
    } else {
        for (i, row_data) in rows.iter().enumerate() {
            c = c.child(source_row(s, p, row_data, i));
        }
    }
    // How hard the scanner may work when indexing these sources.
    c.child(indexing_section(s, p))
        // How the scan-time loudness/DR sweep runs (Off / Throttled / Full).
        .child(loudness_analysis_section(s, p))
}

/// The human-readable reason a format was passed over.
///
/// The two cases are genuinely different advice, which is the whole reason the
/// reason travels with the count: a disabled decoder means *this build* won't
/// play the file (another one would), while an unsupported format means no build
/// here will. Collapsing them into "skipped" throws that away.
fn skip_reason_label(reason: SkipReason) -> String {
    match reason {
        SkipReason::DecoderDisabled => t!("settings.skipDecoderDisabled").to_string(),
        SkipReason::UnsupportedFormat => t!("settings.skipUnsupportedFormat").to_string(),
    }
}

/// "3 files skipped in Rips: 2 .aac (decoder not enabled in this build), 1 .wma
/// (format not supported)".
///
/// The headline count is the SUM over groups, not the group count, with two
/// formats and three files those differ, and the number a user compares against
/// "what's missing from my library" is the file count.
///
/// A pure function over `(root, groups)` so the wording is testable without
/// standing up a UI: the assertion worth making here is about what the sentence
/// SAYS, not about how it is laid out.
fn skip_notice_text(root: &Path, groups: &[SkippedGroup]) -> String {
    let total: usize = groups.iter().map(|g| g.count).sum();
    // The folder's own name: the Sources card is narrow, and a full path pushes
    // the per-format reasons, the actionable part, off the end.
    let folder = root
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or_default()
        .to_string();
    let detail = groups
        .iter()
        .map(|g| {
            t!(
                "settings.skipGroup",
                count => g.count,
                ext => g.extension,
                reason => skip_reason_label(g.reason),
            )
            .to_string()
        })
        .collect::<Vec<_>>()
        .join(", ");
    t!(
        "settings.filesSkipped",
        count => total,
        folder => folder,
        detail => detail,
    )
    .to_string()
}

// ── Managed Library (the write-path organizer: configure half) ───────────────

/// The key identifying the managed-library template picker (its open state +
/// panel anchor).
const MANAGED_TEMPLATE: &str = "managed-template";

/// The human label for a template preset id (ids come from `organize::presets()`).
/// Shown in the picker trigger + its panel.
fn preset_label(id: &str) -> String {
    match id {
        "artist-year-album" => t!("settings.preset.artist-year-album").to_string(),
        "genre-artist-album" => t!("settings.preset.genre-artist-album").to_string(),
        "flat" => t!("settings.preset.flat").to_string(),
        // "artist-album" is the default preset.
        _ => t!("settings.preset.artist-album").to_string(),
    }
}

/// A static illustrative destination path for a preset, so the user previews the
/// folder layout without any real file. Keyed to `organize::presets()`'s ids.
fn preset_example(id: &str) -> &'static str {
    match id {
        "artist-year-album" => "Daft Punk/2001 - Discovery/01 - One More Time.flac",
        "genre-artist-album" => "Electronic/Daft Punk/Discovery/01 - One More Time.flac",
        "flat" => "Daft Punk - One More Time.flac",
        _ => "Daft Punk/Discovery/01 - One More Time.flac",
    }
}

/// The same example as disc 1 of a multi-disc album, in the chosen multi-disc
/// layout (`1-01 - ` in the album folder, or a `Disc 1/` sub-folder). `None` for a
/// layout without album folders (`flat`), where disc numbers leave no trace.
fn preset_example_multi_disc(id: &str, disc_folders: bool) -> Option<&'static str> {
    Some(match (id, disc_folders) {
        ("flat", _) => return None,
        ("artist-year-album", false) => "Daft Punk/2001 - Discovery/1-01 - One More Time.flac",
        ("artist-year-album", true) => "Daft Punk/2001 - Discovery/Disc 1/01 - One More Time.flac",
        ("genre-artist-album", false) => "Electronic/Daft Punk/Discovery/1-01 - One More Time.flac",
        ("genre-artist-album", true) => {
            "Electronic/Daft Punk/Discovery/Disc 1/01 - One More Time.flac"
        }
        (_, false) => "Daft Punk/Discovery/1-01 - One More Time.flac",
        (_, true) => "Daft Punk/Discovery/Disc 1/01 - One More Time.flac",
    })
}

/// The template presets as `(id, human label)` for the dropdown panel, the ids
/// come from the organizer so the picker always matches the write path.
fn preset_options() -> Vec<(String, String)> {
    layout_presets()
        .into_iter()
        .map(|id| (id.to_string(), preset_label(id)))
        .collect()
}

/// The destination Browse button: opens the native folder dialog and persists the
/// pick. Folder dialog (not text entry) because Rune's IME is pre-release, same
/// as Add Source.
fn managed_browse_button(p: &Palette) -> El {
    el().key("managed-dest-browse")
        .role("button")
        .label(t!("settings.browse").to_string())
        .focusable(true)
        .padding(space::MD)
        .radius(radius::MD)
        .fill(p.muted)
        .center()
        .cursor(Cursor::Pointer)
        .child(text(t!("settings.browse").to_string()).color(p.fg))
        .on_press_tx(|_s: &mut State, tx: &mut Tx| {
            tx.open_folder(
                FileDialogOptions {
                    title: t!("settings.managedDestDialog").to_string(),
                    ..Default::default()
                },
                |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        set_managed_dest(s, Some(path));
                    }
                },
            );
        })
}

/// The destination row: a label over the current path (or "Not set"), with the
/// Browse button trailing. The path column grows + shrinks to zero so a long path
/// truncates instead of shoving the button off the card.
fn managed_dest_row(s: &State, p: &Palette) -> El {
    let path_line = match &s.managed_dest {
        Some(dest) => text(dest.to_string_lossy().into_owned())
            .font(type_::BODY)
            .color(p.fg)
            .truncate(),
        None => text(t!("settings.notSet").to_string())
            .font(type_::BODY)
            .color(p.text_secondary),
    };
    row()
        .w_full()
        .gap(space::MD)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .min_w(space::NONE)
                .child(
                    text(t!("settings.destination").to_string())
                        .font(type_::CAPTION)
                        .color(p.text_secondary),
                )
                .child(path_line),
        )
        .child(managed_browse_button(p))
}

/// The layout section: a label, the preset picker (the shared `dropdown`), and
/// example destination lines for the selected preset (keyed `managed-example`): a
/// single-disc track, then disc 1 of a multi-disc album in the chosen multi-disc
/// layout (omitted for `flat`).
fn managed_template_section(s: &State, p: &Palette) -> El {
    let (layout, disc_folders) = split_template_id(&s.managed_template);
    let mut example = col()
        .key("managed-example")
        .w_full()
        .gap(space::XXS)
        .child(
            text(t!("settings.example").to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        )
        .child(
            text(preset_example(layout).to_string())
                .key("managed-example-path")
                .font(type_::BODY)
                .color(p.fg)
                .wrap(),
        );
    if let Some(multi) = preset_example_multi_disc(layout, disc_folders) {
        example = example
            .child(
                text(t!("settings.exampleMultiDisc").to_string())
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .wrap(),
            )
            .child(
                text(multi.to_string())
                    .key("managed-example-multidisc")
                    .font(type_::BODY)
                    .color(p.fg)
                    .wrap(),
            );
    }
    col()
        .w_full()
        .gap(space::XS)
        .child(
            text(t!("settings.template").to_string())
                .key("managed-layout-caption")
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
        .child(dropdown::trigger(
            MANAGED_TEMPLATE,
            preset_label(layout),
            t!("settings.template").to_string(),
            p,
        ))
        // A static preview of where a file would land (no real file). `wrap`
        // keeps a long path inside the card instead of overflowing.
        .child(example)
}

/// The key identifying the managed-library Multi-disc albums picker.
const MANAGED_MULTI_DISC: &str = "managed-multidisc";

/// `(id, label)` choices of the Multi-disc albums picker.
fn multi_disc_options() -> Vec<(String, String)> {
    vec![
        (
            "one-folder".into(),
            t!("settings.multiDiscOneFolder").to_string(),
        ),
        (
            "disc-folders".into(),
            t!("settings.multiDiscFolders").to_string(),
        ),
    ]
}

/// The Multi-disc albums section: one folder (`1-01 - Title`) or disc sub-folders
/// (`Disc 1/01 - Title`). Absent for a layout with no album folder (`flat`).
fn managed_multi_disc_section(s: &State, p: &Palette) -> Option<El> {
    let (layout, disc_folders) = split_template_id(&s.managed_template);
    if !has_disc_folder_variant(layout) {
        return None;
    }
    let current = if disc_folders {
        t!("settings.multiDiscFolders")
    } else {
        t!("settings.multiDiscOneFolder")
    };
    Some(
        col()
            .w_full()
            .gap(space::XS)
            .child(
                text(t!("settings.multiDisc").to_string())
                    .font(type_::CAPTION)
                    .color(p.text_secondary),
            )
            .child(dropdown::trigger(
                MANAGED_MULTI_DISC,
                current.to_string(),
                t!("settings.multiDisc").to_string(),
                p,
            )),
    )
}

/// One strategy choice (Copy / Move); the active one is filled with the primary
/// colour (mirrors `theme_button`).
fn strategy_button(
    label: String,
    key: &str,
    strategy: organize::Strategy,
    active: bool,
    p: &Palette,
) -> El {
    el().key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if active { p.primary } else { p.muted })
        .child(text(label).color(if active { p.bg } else { p.fg }))
        .on_press(move |s: &mut State| set_managed_strategy(s, strategy))
}

/// The strategy section: a label over the Copy / Move toggle (wraps on a narrow
/// card).
fn managed_strategy_section(s: &State, p: &Palette) -> El {
    col()
        .w_full()
        .gap(space::XS)
        .child(
            text(t!("settings.strategy").to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
        .child(
            row()
                .gap(space::SM)
                .flex_wrap()
                .child(strategy_button(
                    t!("settings.copyFiles").to_string(),
                    "managed-copy",
                    organize::Strategy::Copy,
                    s.managed_strategy == organize::Strategy::Copy,
                    p,
                ))
                .child(strategy_button(
                    t!("settings.moveFiles").to_string(),
                    "managed-move",
                    organize::Strategy::Move,
                    s.managed_strategy == organize::Strategy::Move,
                    p,
                )),
        )
}

/// Managed Library: the write-path destination + template preset (layout plus the
/// Multi-disc albums choice, absent for `flat`) + Copy/Move strategy, persisted to
/// config. Configuring only: the copy/move itself runs from the Add source menu's
/// "Add music…" entry (the organize modal, see [`organize_overlay`]). Rendered
/// under the Sources card on the Music Data tab.
fn managed_library_card(s: &State, p: &Palette) -> El {
    let mut c = card("managed-library", p)
        .child(heading(
            t!("settings.managedLibrary").to_string(),
            t!("settings.managedLibraryDesc").to_string(),
            p,
        ))
        .child(managed_dest_row(s, p))
        .child(managed_template_section(s, p));
    if let Some(md) = managed_multi_disc_section(s, p) {
        c = c.child(md);
    }
    c.child(managed_strategy_section(s, p))
}

/// Output: a "System default" choice plus one button per enumerated output
/// device, stacked vertically (device names can be long, and a host may expose
/// many). The active choice (matching `State.output_device`, `None` = system
/// default) is filled. Selecting a device applies to the NEXT playback session.
fn output_card(s: &State, p: &Palette) -> El {
    let mut choices = col()
        .key("output-devices")
        .gap(space::SM)
        .child(device_button(
            t!("settings.systemDefault").to_string(),
            None,
            "output-default",
            None,
            s.output_device.is_none(),
            p,
        ));
    for (i, name) in s.output_devices.iter().enumerate() {
        let active = s.output_device.as_deref() == Some(name.as_str());
        choices = choices.child(device_button(
            name.clone(),
            s.output_transports.get(name).map(transport_caption),
            &format!("output-{i}"),
            Some(name.clone()),
            active,
            p,
        ));
    }
    // While the first off-thread enumeration is still in flight, show a "scanning" row
    // (cpal's device enumeration can take a few seconds) so the list never looks mistakenly
    // empty; once it lands, fall back to the "none detected" message if there really are none.
    if s.output_devices_loading {
        choices =
            choices.child(text(t!("settings.scanningDevices").to_string()).color(p.text_secondary));
    } else if s.output_devices.is_empty() {
        choices =
            choices.child(text(t!("settings.noOutputDevices").to_string()).color(p.text_secondary));
    }
    card("sp-stage-output", p)
        .child(stage_header(
            p.primary,
            &icons::VOLUME,
            t!("settings.output").to_string(),
            Some(t!("settings.outputDesc").to_string()),
            None,
            false,
            p,
        ))
        .child(choices)
}

/// Exclusive (bit-perfect) output: a toggle plus the live truth. When on and the
/// current stream is exclusive it's bit-perfect (primary dot + the device format);
/// when on but the device fell back to shared, that's shown honestly (accent dot);
/// off is plain shared output. Applies to the next playback session, like the
/// device choice.
/// What the Exclusive card should SAY about the current output, decided purely from
/// the toggle + live signal path + the host's resolved status, so the mapping (the
/// reason surfacing, the strict-stop case) is unit-tested without a live device. The
/// card turns this into a quality dot + i18n text.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ExclusiveDisplay {
    /// Not requested: shared by choice.
    Shared,
    /// Exclusive is active; the device format string (from the signal path).
    Active(String),
    /// Requested but fell back to shared; the device's reason.
    FellBack(String),
    /// Requested with strict mode and couldn't open, stopped; the reason.
    Stopped(String),
    /// Requested but nothing has opened a device yet (applies next session).
    Pending,
    /// This build has no exclusive backend at all, so the switch can't do
    /// anything, said up front rather than after the user flips it and gets
    /// shared output (or, under strict, silence).
    Unsupported,
}

/// `supported` is the build's exclusive capability
/// ([`soul_player_host::EXCLUSIVE_SUPPORTED`]). Passed in rather than read from
/// the constant here so BOTH branches stay testable on any platform, reading
/// it inside would make every case below unreachable (and the tests vacuous) on
/// a build without an exclusive backend, which is every Linux and macOS CI run.
fn exclusive_display(
    supported: bool,
    exclusive: bool,
    signal_path: Option<soul_player_host::SignalPath>,
    status: soul_player_host::ExclusiveStatus,
) -> ExclusiveDisplay {
    use crate::views::signal_path::exclusive_value;
    use soul_player_host::ExclusiveStatus;
    // Capability first: with no exclusive backend the request's outcome is
    // already known, whatever the toggle or the last spawn said.
    if !supported {
        return ExclusiveDisplay::Unsupported;
    }
    if !exclusive {
        return ExclusiveDisplay::Shared;
    }
    // The live signal path is authoritative for "exclusive right now" + its format.
    if let Some(sp) = signal_path.filter(|x| x.exclusive) {
        return ExclusiveDisplay::Active(exclusive_value(&sp));
    }
    // Requested but not (yet) active, the host status carries the real reason.
    match status {
        ExclusiveStatus::Unavailable(reason) => ExclusiveDisplay::Stopped(reason),
        ExclusiveStatus::FellBack(reason) => ExclusiveDisplay::FellBack(reason),
        _ => ExclusiveDisplay::Pending,
    }
}

/// How prominently the exclusive status reads. `Active` = bit-perfect right now (the
/// one "it's working" state); `Neutral` = plain shared output; `Attention` = requested
/// but not bit-perfect (pending / fell back / stopped). The card colours the status
/// box by this, so "applied" is unmistakable from "idle" and "not applied yet".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusKind {
    Active,
    Neutral,
    Attention,
}

/// The one-line status text + its severity for an [`ExclusiveDisplay`]. Pure, so the
/// applied-vs-idle-vs-pending mapping is unit-tested without a live device.
fn exclusive_status(display: &ExclusiveDisplay) -> (String, StatusKind) {
    use crate::views::signal_path::output_api;
    match display {
        // Name the backend even in shared mode, so the output API is always visible.
        ExclusiveDisplay::Shared => (
            format!(
                "{} · {}",
                output_api(),
                t!("settings.exclusiveStatusShared")
            ),
            StatusKind::Neutral,
        ),
        ExclusiveDisplay::Active(fmt) => (
            format!("{} · {fmt}", t!("settings.exclusiveBitPerfect")),
            StatusKind::Active,
        ),
        ExclusiveDisplay::FellBack(reason) => (
            format!("{}: {reason}", t!("settings.exclusiveFellBackShort")),
            StatusKind::Attention,
        ),
        ExclusiveDisplay::Stopped(reason) => (
            format!("{}: {reason}", t!("settings.exclusiveStopped")),
            StatusKind::Attention,
        ),
        ExclusiveDisplay::Pending => (
            t!("settings.exclusivePending").to_string(),
            StatusKind::Attention,
        ),
        // Neutral, not Attention: nothing is wrong and there is nothing to fix,
        // this platform simply has no bit-perfect path yet.
        ExclusiveDisplay::Unsupported => (
            format!("{} · {}", output_api(), t!("settings.exclusiveUnsupported")),
            StatusKind::Neutral,
        ),
    }
}

fn exclusive_card(s: &State, p: &Palette) -> El {
    // A dot + one-line status describing what is ACTUALLY happening. When exclusive
    // was requested but isn't active, the host status carries the real reason (device
    // in use, no exclusive format, …), far more useful than a generic message.
    let (status, kind) = exclusive_status(&exclusive_display(
        soul_player_host::EXCLUSIVE_SUPPORTED,
        s.exclusive,
        s.signal_path,
        s.host.exclusive_status(),
    ));
    // Colour the dot + the status box by severity so the current state reads at a
    // glance: Active is a filled-tint "working" box, Neutral is a plain shared box,
    // Attention (pending / fell back / stopped) is an accent box that draws the eye.
    let (dot, box_fill, box_fg) = match kind {
        StatusKind::Active => (p.primary, p.primary.alpha(0.16), p.primary),
        StatusKind::Neutral => (p.primary, p.muted, p.text_secondary),
        StatusKind::Attention => (p.accent, p.accent.alpha(0.16), p.accent),
    };
    // The status box and strict toggle sit at the card's full width below the header
    // (no indent under the icon), so a long status keeps its room on a narrow card.
    let indent = space::NONE;
    let mut el = card("sp-stage-exclusive", p)
        .child(stage_header(
            dot,
            &icons::SETTINGS,
            t!("player.signalPath.exclusive").to_string(),
            Some(t!("settings.exclusiveDesc").to_string()),
            Some(exclusive_toggle(s.exclusive, p)),
            false,
            p,
        ))
        .child(
            // Indent the status box under the dot+icon so it lines up with the title.
            row().w_full().pl(indent).child(
                row()
                    .key("sp-stage-exclusive-status")
                    .grow(1.0)
                    .padding(space::SM)
                    .radius(radius::SM)
                    .fill(box_fill)
                    .child(
                        text(status)
                            .font(type_::BODY)
                            .color(box_fg)
                            .grow(1.0)
                            .wrap(),
                    ),
            ),
        );
    // Strict (exclusive-or-stop) is a sub-option, only shown when exclusive is on.
    if s.exclusive {
        el = el.child(
            row()
                .w_full()
                .pl(indent)
                .center_y()
                .gap(space::SM)
                .child(
                    text(t!("settings.exclusiveStrict").to_string())
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .grow(1.0)
                        .wrap(),
                )
                .child(strict_toggle(s.exclusive_strict, p)),
        );
    }
    el
}

/// The Exclusive on/off switch (a filled pill), persisted via [`set_exclusive`].
/// Filled `primary` when on, muted when off, matching the nav show/hide toggles.
///
/// Inert and dimmed where the build has no exclusive backend: flipping it there
/// can only produce shared output, or, with strict on, no playback at all, so
/// offering a live switch would be a trap rather than a feature.
fn exclusive_toggle(on: bool, p: &Palette) -> El {
    let supported = soul_player_host::EXCLUSIVE_SUPPORTED;
    let el = el()
        .key("exclusive-toggle")
        .role("button")
        .label(t!("player.signalPath.exclusive").to_string())
        .focusable(supported)
        .padding(space::SM)
        .radius(radius::SM)
        .fill(if on { p.primary } else { p.muted })
        .child(
            text(if on {
                t!("settings.exclusiveOn").to_string()
            } else {
                t!("settings.exclusiveOff").to_string()
            })
            .color(if on { p.bg } else { p.fg }),
        );
    if !supported {
        return el.opacity(fx::DISABLED);
    }
    el.cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| set_exclusive(s, !s.exclusive))
}

/// The strict (exclusive-or-stop) on/off switch, a smaller pill, persisted via
/// [`set_exclusive_strict`]. Filled `accent` when on (it's a stop-rather-than-fallback
/// stance, not a clean-pass), muted when off.
fn strict_toggle(on: bool, p: &Palette) -> El {
    el().key("exclusive-strict-toggle")
        .role("button")
        .label(t!("settings.exclusiveStrict").to_string())
        .focusable(true)
        .padding(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if on { p.accent } else { p.muted })
        .child(
            text(if on {
                t!("settings.exclusiveOn").to_string()
            } else {
                t!("settings.exclusiveOff").to_string()
            })
            .font(type_::LABEL)
            .color(if on { p.bg } else { p.fg }),
        )
        .on_press(move |s: &mut State| set_exclusive_strict(s, !s.exclusive_strict))
}

// ── Signal-path pipeline (Settings → Audio is laid out AS the pipeline) ───────
//
// The whole Audio page is the signal path: one card per stage, Source →
// ReplayGain → Resample → DSP/EQ → Output → Exclusive, connected by flow arrows,
// each with a Roon-style quality dot (primary = clean/lossless pass, accent = a
// stage that processes the signal). foobar2000's chain order: Decoder →
// ReplayGain → DSP (resample/EQ) → Output.

/// Stage-card header: quality dot + stage icon + title (+ optional description and
/// trailing control). `dim` greys a not-yet-built stage. Shared by every stage
/// card so the pipeline reads consistently.
fn stage_header(
    dot: Color,
    glyph: &'static Icon,
    title: String,
    desc: Option<String>,
    trailing: Option<El>,
    dim: bool,
    p: &Palette,
) -> El {
    let dot_c = if dim { p.border } else { dot };
    let icon_c = if dim { p.text_secondary } else { dot };
    let title_c = if dim { p.text_secondary } else { p.fg };
    let mut titles = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(space::XXS)
        .child(text(title).font(type_::TITLE).color(title_c).wrap());
    if let Some(d) = desc {
        titles = titles.child(text(d).font(type_::CAPTION).color(p.text_secondary).wrap());
    }
    let mut h = row()
        .w_full()
        .center_y()
        .gap(space::SM)
        .child(el().w(8.0).h(8.0).radius(radius::FULL).fill(dot_c))
        .child(icon(glyph, 18.0).color(icon_c))
        .child(titles);
    if let Some(t) = trailing {
        h = h.child(t);
    }
    h
}

/// A flow arrow between two stage cards, a centered down-chevron showing the
/// signal moving from one card into the next.
fn pipeline_arrow(p: &Palette) -> El {
    // A vertical "wire" running card-to-card (the column around it has gap 0, so the
    // stubs meet both cards' edges) with a flow chevron riding on it, the signal
    // visibly travels from one stage into the next.
    col()
        .w_full()
        .items_center()
        .child(el().w(2.0).h(10.0).fill(p.primary.alpha(0.3)))
        .child(icon(&icons::CHEVRON_DOWN, 14.0).color(p.primary.alpha(0.75)))
        .child(el().w(2.0).h(10.0).fill(p.primary.alpha(0.3)))
}

/// A read-only stage card (Source, Resample): header + its current value.
fn readout_card(
    key: &str,
    glyph: &'static Icon,
    title: String,
    value: String,
    dot: Color,
    p: &Palette,
) -> El {
    card(key, p)
        .child(stage_header(dot, glyph, title, None, None, false, p))
        .child(
            // The value sits on its own line below the header at the card's full
            // width (no indent under the icon), so a long readout keeps its room on
            // a narrow card.
            row().w_full().child(
                text(value)
                    .font(type_::BODY)
                    .color(p.fg)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
            ),
        )
}

/// The Settings → Audio page, laid out as the signal-path pipeline: a stage card
/// per step, connected by flow arrows, from the source to the output device.
fn audio_pipeline(s: &State, p: &Palette, cx: &Cx<State>, mobile: bool) -> El {
    use crate::views::signal_path::{decode_value, resample_value, source_value};
    let nothing = || t!("player.nothingPlaying").to_string();
    let source_v = s
        .signal_path
        .map(|x| format!("{}  →  {}", source_value(&x), decode_value(&x)))
        .unwrap_or_else(nothing);
    let resample_v = s
        .signal_path
        .map(|x| resample_value(&x))
        .unwrap_or_else(nothing);
    let rs_accent = if s.signal_path.map(|x| x.resampling).unwrap_or(false) {
        p.accent
    } else {
        p.primary
    };
    // The signal-path stages, flush (gap 0) so each `pipeline_arrow` wire visibly
    // bridges one card into the next.
    let pipeline = col()
        .w_full()
        .gap(space::NONE)
        .child(readout_card(
            "sp-stage-source",
            &icons::MUSIC,
            t!("player.signalPath.source").to_string(),
            source_v,
            p.primary,
            p,
        ))
        .child(pipeline_arrow(p))
        .child(replaygain_card(s, p, cx))
        .child(pipeline_arrow(p))
        .child(readout_card(
            "sp-stage-resample",
            &icons::REPEAT,
            t!("player.signalPath.resample").to_string(),
            resample_v,
            rs_accent,
            p,
        ))
        .child(pipeline_arrow(p))
        .child(eq_card(s, p, cx, mobile))
        .child(pipeline_arrow(p))
        .child(output_card(s, p))
        .child(pipeline_arrow(p))
        .child(exclusive_card(s, p));
    // Audio profiles belong to the whole page, not the DSP card, so they ride a bar
    // pinned to the top of the audio pipeline, switch/manage profiles while scrolled
    // anywhere down the chain. `fill(p.bg)` hides cards scrolling under it; a hairline
    // `stuck_shadow` separates it from the content only once it's actually stuck.
    let profiles = profile_bar(s, p)
        .py(space::SM)
        .fill(p.bg)
        .sticky_top(0.0)
        .stuck_shadow(Shadow {
            y: 0.5,
            color: p.border,
            ..Default::default()
        });
    col()
        .key("settings-content")
        .w_full()
        .gap(space::MD)
        .child(profiles)
        .child(pipeline)
}

/// Map a 0..1 slider position onto the ±[`GAIN_LIMIT_DB`] dB range, rounded to
/// 0.1 dB.
fn slider_to_db(v: f32) -> f32 {
    let db = -GAIN_LIMIT_DB + v * 2.0 * GAIN_LIMIT_DB;
    (db * 10.0).round() / 10.0
}

/// A dB value's 0..1 position on the ±[`GAIN_LIMIT_DB`] slider.
fn db_to_slider(db: f32) -> f32 {
    ((db + GAIN_LIMIT_DB) / (2.0 * GAIN_LIMIT_DB)).clamp(0.0, 1.0)
}

/// The profile switcher's dropdown key (its open state + panel anchor).
const PROFILE_PICKER: &str = "profile-picker";
/// The inline profile-rename text field's key (distinct from the Rename button's
/// `profile-rename`, so the two never collide while renaming).
const PROFILE_RENAME: &str = "profile-rename-field";

/// The `(id, label)` choices for the profile switcher dropdown, one per saved
/// profile, keyed by index so picking one calls `switch_profile`.
fn profile_options(s: &State) -> Vec<(String, String)> {
    s.profile_set
        .profiles()
        .iter()
        .enumerate()
        .map(|(i, p)| (i.to_string(), p.name.clone()))
        .collect()
}

/// A small square icon button for the profile bar. Disabled = greyed, not focusable,
/// no handler (used for Delete when only one profile remains). `label` is the
/// accessible name / tooltip (already localized).
fn profile_icon_btn(
    key: &str,
    glyph: &'static Icon,
    label: String,
    enabled: bool,
    p: &Palette,
    on: impl Fn(&mut State) + 'static,
) -> El {
    let tint = if enabled {
        p.text_secondary
    } else {
        p.text_secondary.alpha(0.35)
    };
    let btn = el()
        .key(key.to_string())
        .role("button")
        .label(label)
        .focusable(enabled)
        .size(28.0, 28.0)
        .center()
        .radius(radius::SM)
        .child(icon(glyph, 16.0).color(tint));
    if enabled {
        btn.cursor(Cursor::Pointer)
            .hover(p.fg.alpha(0.06))
            .on_press(move |st: &mut State| on(st))
    } else {
        btn
    }
}

/// Like [`profile_icon_btn`] but the handler gets the transaction (to open a file
/// dialog for import / export).
fn profile_icon_btn_tx(
    key: &str,
    glyph: &'static Icon,
    label: String,
    p: &Palette,
    on: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    el().key(key.to_string())
        .role("button")
        .label(label)
        .focusable(true)
        .size(28.0, 28.0)
        .center()
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(0.06))
        .child(icon(glyph, 16.0).color(p.text_secondary))
        .on_press_tx(move |st: &mut State, tx: &mut Tx| on(st, tx))
}

/// The profile bar at the top of the DSP card: the switcher (a themed dropdown, or an
/// inline text field while renaming) on the left, and New / Duplicate / Rename /
/// Delete | Import / Export icon buttons on the right. Delete is disabled when only one
/// profile remains (there must always be at least one).
fn profile_bar(s: &State, p: &Palette) -> El {
    let switcher: El = if s.profile_rename.is_some() {
        text_input(&s.profile_rename_buf, type_::ITEM_STRONG)
            .key(PROFILE_RENAME)
            .single_line()
            .grow(1.0)
            .px(space::SM)
            .py(space::XXS)
            .radius(radius::SM)
            .fill(p.primary.alpha(0.16))
            .color(p.fg)
            .on_edit(|st: &mut State| &mut st.profile_rename_buf)
            .on_submit(|st: &mut State, _tx| commit_profile_rename(st))
    } else {
        let name = s
            .profile_set
            .active()
            .map(|pr| pr.name.clone())
            .unwrap_or_default();
        dropdown::trigger(
            PROFILE_PICKER,
            name,
            t!("settings.profileSwitcher").to_string(),
            p,
        )
        .grow(1.0)
    };
    let can_delete = s.profile_set.len() > 1;
    row()
        .key("profile-bar")
        .w_full()
        // Wrap the icon buttons below the switcher on a narrow pane instead of
        // overflowing; the grow-ing switcher holds the first line on a wide one.
        .flex_wrap()
        .center_y()
        .gap(space::XS)
        .child(switcher)
        .child(profile_icon_btn(
            "profile-new",
            &icons::PLUS,
            t!("settings.profileNew").to_string(),
            true,
            p,
            new_profile,
        ))
        .child(profile_icon_btn(
            "profile-duplicate",
            &icons::COPY,
            t!("settings.profileDuplicate").to_string(),
            true,
            p,
            duplicate_profile,
        ))
        .child(profile_icon_btn(
            "profile-rename",
            &icons::PENCIL,
            t!("settings.profileRename").to_string(),
            true,
            p,
            start_profile_rename,
        ))
        .child(profile_icon_btn(
            "profile-delete",
            &icons::TRASH,
            t!("settings.profileDelete").to_string(),
            can_delete,
            p,
            delete_profile,
        ))
        // A hairline divider between manage and import/export.
        .child(el().w(1.0).h(16.0).radius(radius::FULL).fill(p.border))
        .child(profile_icon_btn_tx(
            "profile-import",
            &icons::DOWNLOAD,
            t!("settings.profileImport").to_string(),
            p,
            |_st, tx| {
                tx.open_file(
                    FileDialogOptions {
                        title: t!("settings.profileImport").to_string(),
                        ..Default::default()
                    }
                    .filter("Audio profile (*.json)", &["json"]),
                    move |s: &mut State, result, _tx| {
                        if let Ok(Some(path)) = result {
                            import_profile(s, &path);
                        }
                    },
                );
            },
        ))
        .child(profile_icon_btn_tx(
            "profile-export",
            &icons::UPLOAD,
            t!("settings.profileExport").to_string(),
            p,
            |_st, tx| {
                tx.save_file(
                    FileDialogOptions {
                        title: t!("settings.profileExport").to_string(),
                        file_name: Some("profile.json".into()),
                        ..Default::default()
                    }
                    .filter("Audio profile (*.json)", &["json"]),
                    move |s: &mut State, result, _tx| {
                        if let Ok(Some(path)) = result {
                            export_profile(s, &path);
                        }
                    },
                );
            },
        ))
}

/// The **DSP chain** stage: an ordered list of expandable DSP unit cards (EQ is
/// the only kind today), each flowing into the next, plus an "+ Add DSP" control.
/// There is no master toggle, every unit card owns its own enable. The stage dot
/// goes accent when ANY enabled unit is actively shaping the signal.
fn eq_card(s: &State, p: &Palette, cx: &Cx<State>, mobile: bool) -> El {
    let shaping = (0..s.dsp_units.len()).any(|i| {
        unit_enabled(s, i)
            && (unit_preamp(s, i).abs() > 0.05 || unit_bands(s, i).iter().any(|b| b.affects()))
    });
    let mut card = card("sp-stage-dsp", p).child(stage_header(
        if shaping { p.accent } else { p.primary },
        &icons::SETTINGS,
        t!("player.signalPath.dsp").to_string(),
        None,
        // No master toggle: each unit card has its own.
        None,
        false,
        p,
    ));
    // One expandable unit card per position, in processing order; a drop line marks
    // the GAP the dragged card will land in. Moving a card DOWN (to > from) it lands
    // *after* `to`, so the line sits before `to + 1` (or at the very end); moving it
    // UP it lands before `to`. (Drawing the line before `to` in both directions put
    // it on the wrong side when dragging downward.)
    let line_slot = s.dsp_drag.and_then(|(from, to)| match to.cmp(&from) {
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Greater => Some(to + 1),
        std::cmp::Ordering::Less => Some(to),
    });
    let drop_line = |p: &Palette| {
        el().key("dsp-drop")
            .w_full()
            .h(2.0)
            .radius(radius::FULL)
            .fill(p.accent)
    };
    for i in 0..s.dsp_units.len() {
        if line_slot == Some(i) {
            card = card.child(drop_line(p));
        }
        card = card.child(dsp_card(i, s, p, cx, mobile));
    }
    if line_slot == Some(s.dsp_units.len()) {
        card = card.child(drop_line(p));
    }
    card.child(add_dsp_control(p))
}

/// A disclosure chevron sized for a card / section header (a 16 px `chevron-down`
/// icon, bigger than a text glyph): points down when `expanded`, right when
/// collapsed. Shared by the DSP card and the band-list headers. Its accessible
/// name swaps between "Expand"/"Collapse" with `expanded`, since the chevron
/// carries no text of its own (just the rotating icon).
fn expand_chevron(
    expanded: bool,
    key: String,
    p: &Palette,
    on: impl Fn(&mut State) + 'static,
) -> El {
    let caret = icon(&icons::CHEVRON_DOWN, 16.0).color(p.text_secondary);
    let caret = if expanded {
        caret
    } else {
        caret.rotate(-std::f32::consts::FRAC_PI_2)
    };
    let label = if expanded {
        t!("settings.collapse").to_string()
    } else {
        t!("settings.expand").to_string()
    };
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .px(space::XXS)
        .center()
        .child(caret)
        .on_press(move |st: &mut State| on(st))
}

/// One **DSP unit card** (keyed by POSITION, never a unit id): an always-visible
/// header, reorder grip · expand chevron · type label · enable · remove, and,
/// when expanded, the unit's body (preamp + response graph + band table). The body
/// dims when the unit is disabled.
fn dsp_card(i: usize, s: &State, p: &Palette, cx: &Cx<State>, mobile: bool) -> El {
    let enabled = unit_enabled(s, i);
    let expanded = s.dsp_expanded.get(i).copied().unwrap_or(false);
    let dragged = s.dsp_drag.map(|(from, _)| from) == Some(i);
    // Expand/collapse chevron (points down when open, right when collapsed).
    let chevron = expand_chevron(expanded, format!("dsp-expand-{i}"), p, move |st| {
        toggle_dsp_expanded(st, i)
    });
    // The unit title: "<name> (EQ)" when the user has named it, else just its type
    // ("EQ"). Double-click it to rename the unit; while renaming it becomes an inline
    // text field bound to the shared rename buffer (mirrors the number editor).
    let name_key = format!("dsp-name-{i}");
    let label: El = if s.dsp_rename == Some(i) {
        text_input(&s.dsp_rename_buf, type_::ITEM_STRONG)
            .key(name_key)
            .single_line()
            .min_w(96.0)
            .px(space::XXS)
            .radius(radius::SM)
            .fill(p.primary.alpha(0.16))
            .color(p.fg)
            .on_edit(|st: &mut State| &mut st.dsp_rename_buf)
            .on_submit(|st: &mut State, _tx| commit_dsp_rename(st))
    } else {
        let label_text = match s.dsp_units.get(i).and_then(DspUnit::name) {
            Some(n) => format!("{n} (EQ)"),
            None => "EQ".to_string(),
        };
        text(label_text)
            .font(type_::ITEM_STRONG)
            .color(if enabled { p.fg } else { p.text_secondary })
            .key(name_key)
            .role("button")
            .focusable(true)
            .cursor(Cursor::Pointer)
            // Truncate a long user-renamed unit so it never pushes the trailing
            // pencil/On/remove chips off a narrow card.
            .truncate()
            .on_double_press(move |st: &mut State| start_dsp_rename(st, i))
    };
    // Drag-reorder grip. Cards vary wildly in height (an expanded card is many times
    // a collapsed one), so a fixed row-height → slot mapping lands way off. Instead
    // snap the drop target to whichever card the pointer is actually over, via
    // `Tx::element_at_in`, exact regardless of card heights.
    let grip = el()
        .key(format!("dsp-grip-{i}"))
        .role("button")
        .label(t!("queue.reorder").to_string())
        .size(space::MD, DSP_ROW_H)
        .center()
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .child(icon(&icons::GRIP, 12.0).color(p.text_secondary.alpha(0.6)))
        .on_drag(
            move |st: &mut State, d: &mut rune::Drag, tx: &mut Tx| match d.phase {
                rune::Phase::Down => st.dsp_drag = Some((i, i)),
                rune::Phase::Move => {
                    let [px, py] = d.window_point();
                    tx.element_at_in("sp-stage-dsp", px, py, |st: &mut State, picked, _tx| {
                        let Some((from, cur)) = st.dsp_drag else {
                            return;
                        };
                        // Snap to the card under the pointer; keep the current
                        // target when the pointer is off the cards (gaps/edges).
                        let to = picked
                            .as_ref()
                            .and_then(dsp_card_index_from_pick)
                            .unwrap_or(cur);
                        st.dsp_drag = Some((from, to));
                    });
                }
                rune::Phase::Up => {
                    if let Some((from, to)) = st.dsp_drag.take() {
                        // Abort on Escape / a cancelled gesture; the reorder persists the
                        // profile + re-pushes the chain, so a cancel must not commit it.
                        if !d.cancelled() {
                            reorder_dsp_units(st, from, to);
                        }
                    }
                }
            },
        );
    // Per-unit enable chip (the old header On/Off styling).
    let (en_fill, en_fg) = if enabled {
        (p.primary.alpha(0.16), p.primary)
    } else {
        (p.muted, p.text_secondary)
    };
    let enable = chip_btn(
        format!("dsp-en-{i}"),
        if enabled { "On" } else { "Off" }.into(),
        en_fill,
        en_fg,
        move |st| set_dsp_unit_enabled(st, i, !enabled),
    );
    let remove = chip_btn(
        format!("dsp-rm-{i}"),
        "✕".into(),
        p.muted,
        p.text_secondary,
        move |st| remove_dsp_unit(st, i),
    );
    // Armed = this card is "selected" for wheel edits (click into it to arm). Shown as
    // an accent outline + a lit pencil; clicking the pencil toggles it.
    let armed = crate::dsp_card_armed(s, i);
    let pencil = {
        let (pc, tip) = if armed {
            (
                p.primary,
                "Editing this card: scroll a node or value to adjust. Click to stop editing.",
            )
        } else {
            (
                p.text_secondary.alpha(0.5),
                "Edit this card: scroll a node or value to adjust. Click a node, a value, or this icon to start.",
            )
        };
        el().key(format!("dsp-edit-{i}"))
            .role("button")
            .label(t!("settings.eqEditCard").to_string())
            .help(tip.to_string())
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(space::XXS)
            .center()
            .child(icon(&icons::PENCIL, 14.0).color(pc))
            .on_press(move |st: &mut State| {
                if crate::dsp_card_armed(st, i) {
                    crate::disarm_dsp_card(st);
                } else {
                    crate::arm_dsp_card(st, i);
                }
            })
    };
    let header = row()
        .w_full()
        .center_y()
        .gap(space::SM)
        .child(grip)
        .child(chevron)
        // The label grows and absorbs the slack (so it is also the spacer that
        // pushes the trailing chips to the right edge); `min_w(0)` lets it truncate
        // rather than overflow when the card is narrow.
        .child(label.grow(1.0).min_w(0.0))
        .child(pencil)
        .child(enable)
        .child(remove);
    let mut unit_card = col()
        .key(format!("dsp-card-{i}"))
        .w_full()
        .gap(space::SM)
        // A bordered inset panel on the page surface, so each unit reads as its own
        // card within the DSP stage card. An armed card gets an accent outline.
        .fill(p.bg)
        .radius(radius::MD)
        .border_sides(
            if armed { [1.6; 4] } else { [1.0; 4] },
            if armed { p.primary } else { p.border },
        )
        .padding(space::MD)
        .child(header);
    if expanded {
        // Preamp slider (same ± range as a band; commits live), keyed per unit.
        let preamp = unit_preamp(s, i);
        let apply_preamp = move |st: &mut State, v: f32| set_eq_preamp(st, i, slider_to_db(v));
        let slider_key = format!("eq-preamp-{i}");
        let dragging = s.dragging_slider.as_deref() == Some(slider_key.as_str());
        let preamp_row = col()
            .key(format!("eq-preamp-row-{i}"))
            .w_full()
            .gap(space::XS)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .child(
                        text(t!("settings.preamp").to_string())
                            .color(p.text_secondary)
                            .grow(1.0)
                            .shrink(),
                    )
                    .child(text(format!("{preamp:+.1} dB")).color(p.text_secondary)),
            )
            .child(row().w_full().child(slider(
                &slider_key,
                db_to_slider(preamp),
                dragging,
                cx,
                p,
                apply_preamp,
                apply_preamp,
            )));
        // Body: preamp + parametric response-curve graph + band table. Dimmed when
        // this unit is disabled.
        let body = col()
            .key(format!("eq-body-{i}"))
            .w_full()
            .gap(space::MD)
            .child(preamp_row)
            .child(crate::views::eq_graph::eq_graph(i, s, p, cx))
            .child(eq_band_editor(i, s, p, mobile));
        let body = if enabled {
            body
        } else {
            body.opacity(fx::DISABLED)
        };
        unit_card = unit_card.child(body);
    }
    if dragged {
        unit_card.opacity(0.4)
    } else {
        unit_card
    }
}

/// Height of the reorder grip (points), just the grip's own hit area, no longer a
/// slot-mapping unit (the drop target comes from the card under the pointer).
const DSP_ROW_H: f32 = 34.0;

/// The DSP-card index a [`Picked`](rune::Picked) element sits in, read off its key
/// path (cards are keyed `dsp-card-{i}`). `None` when the pick is outside any card,
/// e.g. the pointer is in a gap between cards or past the chain's edges.
fn dsp_card_index_from_pick(picked: &rune::Picked) -> Option<usize> {
    picked.path().split('/').find_map(|seg| {
        seg.strip_prefix("dsp-card-")
            .and_then(|n| n.parse::<usize>().ok())
    })
}

/// The key identifying the add-DSP menu (its open state + panel anchor).
const ADD_DSP_MENU: &str = "dsp-add";

/// The DSP-type choices the add menu offers. One entry (EQ) today, built as a
/// dropdown so more unit types slot in later without reworking the control.
fn dsp_type_options() -> Vec<(String, String)> {
    vec![("eq".to_string(), "EQ".to_string())]
}

/// The "+ Add DSP" control: opens the shared [`dropdown`] of DSP types
/// ([`add_dsp_menu`], mounted at the window root). (The dropdown is now light-dismiss,
/// an outside press / scroll / Escape closes it, so it behaves even anchored deep
/// in the settings scroll.)
fn add_dsp_control(p: &Palette) -> El {
    // A touch taller than a row chip (py SM vs XXS) so the add action reads as the
    // chain's primary control.
    text(t!("settings.addDsp").to_string())
        .font(type_::LABEL)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .key(ADD_DSP_MENU)
        .role("button")
        .focusable(true)
        .cursor(Cursor::Pointer)
        .fill(p.primary.alpha(0.16))
        .color(p.primary)
        .on_press(move |st: &mut State| crate::toggle_dropdown(st, ADD_DSP_MENU))
}

/// The add-DSP dropdown panel, **mount at the window root** via
/// [`settings_overlays`]. Picking a type appends that unit (EQ today) and opens its
/// card; a trailing greyed "more DSP solutions coming soon" row teases what's next.
fn add_dsp_menu(p: &Palette) -> El {
    dropdown::panel(
        ADD_DSP_MENU,
        &dsp_type_options(),
        "",
        None,
        |st: &mut State, _id: &str| add_dsp_unit(st),
        Some(t!("settings.moreDspSoon").as_ref()),
        p,
    )
}

/// A compact label for a band's shape (editor type chip).
fn kind_chip_label(kind: BandKind) -> &'static str {
    match kind {
        BandKind::LowShelf => "Lo shelf",
        BandKind::Peaking => "Bell",
        BandKind::HighShelf => "Hi shelf",
        BandKind::LowCut => "Lo cut",
        BandKind::HighCut => "Hi cut",
        BandKind::Notch => "Notch",
    }
}

/// A small chip-style button for the editor rows.
fn chip_btn(
    key: String,
    label: String,
    fill: Color,
    fg: Color,
    on: impl Fn(&mut State) + 'static,
) -> El {
    text(label)
        .font(type_::LABEL)
        .px(space::SNUG)
        .py(space::XXS)
        .radius(radius::SM)
        .key(key)
        .role("button")
        .focusable(true)
        .cursor(Cursor::Pointer)
        .fill(fill)
        .color(fg)
        .on_press(move |st: &mut State| on(st))
}

/// A chip-style button that needs the transaction (e.g. to open a file dialog).
fn chip_btn_tx(
    key: String,
    label: String,
    p: &Palette,
    on: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    text(label)
        .font(type_::LABEL)
        .px(space::SNUG)
        .py(space::XXS)
        .radius(radius::SM)
        .key(key)
        .role("button")
        .focusable(true)
        .cursor(Cursor::Pointer)
        .fill(p.muted)
        .color(p.text_secondary)
        .on_press_tx(move |st: &mut State, tx: &mut Tx| on(st, tx))
}

/// Unit `unit`'s per-band editor: a header with the band count + Import / Export /
/// Add buttons, then a row per band to retype / nudge gain & Q / bypass / remove
/// it. The table shows directly (the card's own expand is the one level of
/// collapse, there is no inner "Bands" toggle).
fn eq_band_editor(unit: usize, s: &State, p: &Palette, mobile: bool) -> El {
    let n = unit_bands(s, unit).len();
    let bands_open = s.eq_bands_expanded.get(unit).copied().unwrap_or(true);
    let count = row()
        .center_y()
        .gap(space::XXS)
        .child(expand_chevron(
            bands_open,
            format!("eq-bands-expand-{unit}"),
            p,
            move |st| toggle_eq_bands_expanded(st, unit),
        ))
        .child(text(format!("Bands ({n})")).font(type_::LABEL).color(p.fg));
    let can_add = n < soul_player_host::MAX_BANDS;
    let add = chip_btn(
        format!("eq-add-band-{unit}"),
        // Shorter label on a phone-width pane so the three-button toolbar fits one line
        // under the "Bands (n)" heading instead of the last chip spilling the card edge.
        if mobile { "+ Add" } else { "+ Add band" }.into(),
        if can_add {
            p.primary.alpha(0.16)
        } else {
            p.muted
        },
        if can_add { p.primary } else { p.text_secondary },
        move |st| {
            // Add a bell in the mid-band (1 kHz, flat), the user then drags it.
            add_eq_band(st, unit, 1000.0, 0.0);
        },
    );
    // Import / export AutoEQ (Equalizer-APO ParametricEQ) profiles via a native
    // file dialog, load headphone-correction profiles or share presets. Each acts
    // on THIS card's unit.
    let import = chip_btn_tx(
        format!("eq-import-{unit}"),
        "Import".into(),
        p,
        move |_s, tx| {
            tx.open_file(
                FileDialogOptions {
                    title: "Import EQ profile".into(),
                    ..Default::default()
                }
                .filter("ParametricEQ (*.txt)", &["txt"]),
                move |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        import_eq(s, unit, &path);
                    }
                },
            );
        },
    );
    let export = chip_btn_tx(
        format!("eq-export-{unit}"),
        "Export".into(),
        p,
        move |_s, tx| {
            tx.save_file(
                FileDialogOptions {
                    title: "Export EQ profile".into(),
                    file_name: Some("ParametricEQ.txt".into()),
                    ..Default::default()
                }
                .filter("ParametricEQ (*.txt)", &["txt"]),
                move |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        export_eq(s, unit, &path);
                    }
                },
            );
        },
    );
    // Keep the "Bands (n)" label a readable min width and grow it to fill; group the
    // three toolbar buttons so, when the card is too narrow for all of them on one line
    // (a phone-width pane), `flex_wrap` drops the WHOLE group to its own line below the
    // label instead of clipping "+ Add band" off the right edge. The inner group wraps
    // too, as a last resort if even the three buttons do not fit a very narrow pane.
    let header = row()
        .w_full()
        .gap(space::SM)
        .items_center()
        .flex_wrap()
        .child(count.grow(1.0).min_w(90.0))
        .child(
            row()
                .gap(space::SM)
                .items_center()
                .flex_wrap()
                .child(import)
                .child(export)
                .child(add),
        );
    let mut editor = col()
        .key(format!("eq-editor-{unit}"))
        .w_full()
        .gap(space::SM)
        .child(header);
    if bands_open {
        let mut list = col().w_full().gap(space::XS);
        for i in 0..n {
            list = list.child(eq_band_row(unit, i, s, p, mobile));
        }
        editor = editor.child(list);
    }
    editor
}

/// The key-slug for a band number's column (keeps the test keys stable).
fn field_slug(field: NumField) -> &'static str {
    match field {
        NumField::Freq => "freq",
        NumField::Gain => "gain",
        NumField::Q => "q",
    }
}

/// An Ableton-style number box for unit `unit`'s band `i` `field`: the value `num`
/// drawn mono + right-aligned in a fixed `num_w` column (so a column's decimals line
/// up), with an optional `suffix` label to its right. Drag it vertically or scroll on
/// it to change the value; double-click to type one. While that number is being
/// typed, the box becomes an inline text field bound to the shared edit buffer.
#[allow(clippy::too_many_arguments)]
fn num_field(
    unit: usize,
    i: usize,
    field: NumField,
    num: String,
    suffix: &str,
    num_w: f32,
    s: &State,
    p: &Palette,
) -> El {
    let key = format!("eq-num-{}-{unit}-{i}", field_slug(field));
    let editing = s.eq_edit == Some((unit, i, field));
    // Frequency reads as a secondary value; gain and Q are primary foreground.
    let color = match field {
        NumField::Freq => p.text_secondary,
        NumField::Gain | NumField::Q => p.fg,
    };
    let value: El = if editing {
        text_input(&s.eq_edit_buf, type_::CAPTION.mono())
            .key(key)
            .single_line()
            // Right-align the field so the digits sit exactly where the static value
            // did, no horizontal jump when the box opens for editing.
            .align(Align::End)
            .w(num_w)
            .px(space::XXS)
            .radius(radius::SM)
            .fill(p.primary.alpha(0.16))
            .color(p.fg)
            .on_edit(|st: &mut State| &mut st.eq_edit_buf)
            .on_submit(|st: &mut State, _tx| commit_eq_edit(st))
    } else {
        text(num)
            .font(type_::CAPTION.mono())
            .color(color)
            .align(Align::End)
            .w(num_w)
            .px(space::XXS)
            .radius(radius::SM)
            .key(key)
            .role("button")
            .focusable(true)
            .cursor(Cursor::ResizeRow)
            .on_double_press(move |st: &mut State| eq_edit_start(st, unit, i, field))
            .on_drag(move |st: &mut State, d: &mut Drag, _tx| match d.phase {
                Phase::Down => {
                    // Clicking a value arms this card, so its wheel gestures adjust.
                    crate::arm_dsp_card(st, unit);
                    eq_num_drag_start(st, unit, i, field);
                }
                Phase::Move => eq_num_drag_move(st, d.dy),
                Phase::Up => eq_num_drag_end(st),
            })
            .on_wheel(move |st: &mut State, ev: WheelEvent, _tx| {
                // Only an armed card's number boxes take the wheel; otherwise let it
                // scroll the page, so scrolling past the band table never nudges a value.
                if !crate::dsp_card_armed(st, unit) {
                    return false;
                }
                // Windows turns Shift+wheel into a HORIZONTAL wheel: the delta then
                // arrives in `dx` with `dy == 0`, so read whichever axis carries it
                // (otherwise Shift+scroll, the fine-tune gesture, does nothing).
                // Then mirror the volume wheel: ignore trackpad coasting, step once
                // per detent, and accumulate a trackpad's fine `precise` deltas so a
                // slow scroll still steps in BOTH directions. Negative delta = scroll
                // up = raise the value; Shift fine-tunes.
                let raw = if ev.dy != 0.0 { ev.dy } else { ev.dx };
                if ev.momentum || raw == 0.0 {
                    return true;
                }
                let fine = ev.mods.shift;
                if ev.precise {
                    st.eq_wheel_accum += raw;
                    let steps = (st.eq_wheel_accum / WHEEL_NOTCH_PX).trunc();
                    st.eq_wheel_accum -= steps * WHEEL_NOTCH_PX;
                    let up = steps < 0.0;
                    let count = (steps.abs() as i32).min(8); // guard a giant delta
                    for _ in 0..count {
                        eq_num_scroll(st, unit, i, field, up, fine);
                    }
                } else {
                    st.eq_wheel_accum = 0.0; // a real detent drops any partial travel
                    eq_num_scroll(st, unit, i, field, raw < 0.0, fine);
                }
                true
            })
    };
    let mut cell = row().center_y().gap(space::XXS).child(value);
    if !suffix.is_empty() {
        cell = cell.child(
            text(suffix.to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .w(24.0),
        );
    }
    cell
}

/// One editor row: type chip · frequency · gain · Q · bypass · remove. The three
/// numbers are Ableton-style boxes (drag / scroll / double-click to type), mono and
/// right-aligned so each column's decimals line up.
fn eq_band_row(unit: usize, i: usize, s: &State, p: &Palette, mobile: bool) -> El {
    let band = unit_bands(s, unit)[i];
    let gains = band.kind.uses_gain();
    // Frequency: whole Hz under 1 kHz, one-decimal kHz above.
    let (freq_num, freq_unit) = if band.freq >= 1000.0 {
        (format!("{:.1}", band.freq / 1000.0), "kHz")
    } else {
        (format!("{:.0}", band.freq), "Hz")
    };
    // Narrower number columns on a phone-width pane so freq + gain + Q fit the nested
    // card on one line (the desktop widths spill the Q box past the card edge at 320px).
    let freq = num_field(
        unit,
        i,
        NumField::Freq,
        freq_num,
        freq_unit,
        if mobile { 34.0 } else { 40.0 },
        s,
        p,
    );
    // Gain: an editable box for shapes that use gain; a static dash (same column
    // metrics) for the cuts / notch that don't.
    let gain = if gains {
        num_field(
            unit,
            i,
            NumField::Gain,
            format!("{:+.1}", band.gain_db),
            "dB",
            if mobile { 40.0 } else { 46.0 },
            s,
            p,
        )
    } else {
        row()
            .center_y()
            .gap(space::XXS)
            .child(
                text("—".to_string())
                    .font(type_::CAPTION.mono())
                    .color(p.muted)
                    .align(Align::End)
                    .px(space::XXS)
                    .w(46.0),
            )
            .child(
                text("dB".to_string())
                    .font(type_::CAPTION)
                    .color(p.muted)
                    .w(24.0),
            )
    };
    let q = row()
        .center_y()
        .gap(space::XXS)
        .child(
            text("Q".to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
        .child(num_field(
            unit,
            i,
            NumField::Q,
            format!("{:.2}", band.q),
            "",
            if mobile { 36.0 } else { 44.0 },
            s,
            p,
        ));
    let (en_fill, en_fg) = if band.enabled {
        (p.primary.alpha(0.16), p.primary)
    } else {
        (p.muted, p.text_secondary)
    };
    let enabled = band.enabled;
    let type_chip = chip_btn(
        format!("eq-band-type-{unit}-{i}"),
        kind_chip_label(band.kind).to_string(),
        p.muted,
        p.fg,
        move |st| cycle_eq_band_kind(st, unit, i),
    );
    let enable = chip_btn(
        format!("eq-band-en-{unit}-{i}"),
        if enabled { "On" } else { "Off" }.into(),
        en_fill,
        en_fg,
        move |st| set_eq_band_enabled(st, unit, i, !enabled),
    );
    let remove = chip_btn(
        format!("eq-band-rm-{unit}-{i}"),
        "✕".into(),
        p.muted,
        p.text_secondary,
        move |st| remove_eq_band(st, unit, i),
    );
    if mobile {
        // Narrow: the type chip + On/remove controls sit on the first line, the three
        // number fields on a second line, so the row never wraps mid-control (the
        // old flex_wrap orphaned On/✕ onto their own line).
        col()
            .key(format!("eq-band-row-{unit}-{i}"))
            .w_full()
            .gap(space::XS)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(space::SM)
                    .child(row().grow(1.0).min_w(0.0).child(type_chip))
                    .child(enable)
                    .child(remove),
            )
            .child(
                row()
                    .w_full()
                    .center_y()
                    // Tight gap so the three number columns clear the nested card at 320px.
                    .gap(space::XS)
                    .child(freq)
                    .child(gain)
                    .child(q),
            )
    } else {
        row()
            .key(format!("eq-band-row-{unit}-{i}"))
            .w_full()
            .center_y()
            .gap(space::SM)
            // Wrap the trailing controls onto a second line when the card is too narrow
            // for the whole row rather than overflowing it.
            .flex_wrap()
            // Fixed-width type column so the row doesn't reshuffle when the shape
            // label changes width (e.g. "Bell" → "Hi shelf").
            .child(row().w(84.0).center_y().child(type_chip))
            .child(freq)
            .child(gain)
            .child(q)
            .child(el().grow(1.0))
            .child(enable)
            .child(remove)
    }
}

/// ReplayGain: an Off / Track / Album mode row plus a preamp slider (−15..+15
/// dB). Selecting a mode or moving the preamp updates the live actor immediately
/// and persists the choice. The slider commits on release (its value maps the
/// 0..1 track position onto the dB range), and the current dB is shown to its
/// right.
fn replaygain_card(s: &State, p: &Palette, cx: &Cx<State>) -> El {
    let preamp = s.replaygain_preamp;
    let value01 = ((preamp - RG_PREAMP_MIN) / (RG_PREAMP_MAX - RG_PREAMP_MIN)).clamp(0.0, 1.0);
    let modes = row()
        .gap(space::SM)
        .flex_wrap()
        .child(rg_mode_button(
            t!("settings.rgOff").to_string(),
            "rg-off",
            ReplayGainMode::Off,
            s.replaygain_mode == ReplayGainMode::Off,
            p,
        ))
        .child(rg_mode_button(
            t!("settings.rgTrack").to_string(),
            "rg-track",
            ReplayGainMode::Track,
            s.replaygain_mode == ReplayGainMode::Track,
            p,
        ))
        .child(rg_mode_button(
            t!("settings.rgAlbum").to_string(),
            "rg-album",
            ReplayGainMode::Album,
            s.replaygain_mode == ReplayGainMode::Album,
            p,
        ));
    // Map the 0..1 slider position back onto the dB range, rounded to 0.1 dB so
    // the persisted value stays clean. Used for both scrub and release (preamp
    // commits live), hence a reusable closure.
    let apply_preamp = |st: &mut State, v: f32| {
        let db = RG_PREAMP_MIN + v * (RG_PREAMP_MAX - RG_PREAMP_MIN);
        set_replaygain_preamp(st, (db * 10.0).round() / 10.0);
    };
    // Label + current dB on their own row above a full-width slider, rather than
    // label | slider | value in one row with fixed-width text cells: a longer
    // locale's label (e.g. German "Vorverstärkung") then has the whole width and
    // can't overrun a fixed cell into the slider.
    let preamp_row = col()
        .key("rg-preamp-row")
        .w_full()
        .gap(space::XS)
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text(t!("settings.preamp").to_string())
                        .color(p.text_secondary)
                        .grow(1.0)
                        .shrink(),
                )
                .child(text(format!("{preamp:+.1} dB")).color(p.text_secondary)),
        )
        .child(row().w_full().child(slider(
            "rg-preamp",
            value01,
            s.dragging_slider.as_deref() == Some("rg-preamp"),
            cx,
            p,
            // Preamp commits live: scrub and release both apply the dB, so the
            // knob tracks the pointer and the gain updates as you drag.
            apply_preamp,
            apply_preamp,
        )));
    // Accent dot when ReplayGain is applying gain (a processing stage), else a
    // clean primary dot, the same Roon-style semantic as the signal-path flow.
    let rg_dot = if s.replaygain_mode == ReplayGainMode::Off {
        p.primary
    } else {
        p.accent
    };
    card("sp-stage-replaygain", p)
        .child(stage_header(
            rg_dot,
            &icons::VOLUME,
            t!("settings.replayGain").to_string(),
            Some(t!("settings.replayGainDesc").to_string()),
            None,
            false,
            p,
        ))
        .child(modes)
        .child(preamp_row)
}

/// A quiet, bordered action button for the About card (`p.bg` fill against the
/// card's `p.card` so it reads as a secondary action beside the primary update
/// button), with a leading glyph.
fn support_button(key: &'static str, label: String, glyph: &'static Icon, p: &Palette) -> El {
    el().key(key)
        .role("button")
        .label(label.clone())
        .focusable(true)
        .padding(space::MD)
        .radius(radius::MD)
        .fill(p.bg)
        .border(1.0, p.border)
        .center()
        .cursor(Cursor::Pointer)
        .child(
            row()
                .gap(space::SM)
                .center_y()
                .child(icon(glyph, 16.0).color(p.fg))
                .child(text(label).color(p.fg)),
        )
}

/// "Uninstall Soul Player": what it removes, and the (destructive-looking)
/// button that opens the confirmation (`uninstall_overlay` in main).
fn uninstall_card(p: &Palette) -> El {
    card("uninstall", p)
        .child(heading(
            t!("uninstall.title").to_string(),
            t!("uninstall.desc").to_string(),
            p,
        ))
        .child(
            row().child(
                el().key("uninstall-open")
                    .role("button")
                    .label(t!("uninstall.button").to_string())
                    .focusable(true)
                    .padding(space::MD)
                    .radius(radius::MD)
                    .fill(p.bg)
                    .border(1.0, p.danger)
                    .center()
                    .cursor(Cursor::Pointer)
                    .child(text(t!("uninstall.button").to_string()).color(p.danger))
                    .on_press(|s: &mut crate::State| s.uninstall_confirm = true),
            ),
        )
}

/// The About card's support actions: reveal the log folder, or open a pre-filled
/// GitHub issue carrying version + OS + a redacted recent-log tail. Both run off
/// the UI thread, launching the file manager or browser can block briefly, and
/// nothing is sent until the user submits GitHub's web form.
fn support_row(p: &Palette) -> El {
    row()
        .gap(space::SM)
        // Wrap to a second line in longer locales (e.g. Spanish) instead of
        // overflowing the card width.
        .flex_wrap()
        .child(
            support_button(
                "open-logs",
                t!("settings.openLogs").to_string(),
                &icons::FOLDER,
                p,
            )
            .on_press(|_s: &mut State| {
                std::thread::spawn(|| match crate::logging::log_dir() {
                    Some(dir) => {
                        if let Err(e) = open::that(&dir) {
                            tracing::error!("open logs folder failed: {e}");
                        }
                    }
                    None => tracing::warn!("no log directory to open"),
                });
            }),
        )
        .child(
            support_button(
                "report-problem",
                t!("settings.reportProblem").to_string(),
                &icons::GITHUB,
                p,
            )
            .on_press(|s: &mut State| {
                // Read state now; do the file read + browser launch off-thread.
                let device = s.output_device.clone();
                std::thread::spawn(move || crate::report::open_issue(device));
            }),
        )
        .child(
            support_button(
                "star-repo",
                t!("settings.starRepo").to_string(),
                &icons::STAR,
                p,
            )
            .on_press(|_s: &mut State| {
                std::thread::spawn(|| {
                    let url = format!("https://github.com/{}", crate::report::ISSUE_REPO);
                    if let Err(e) = open::that(&url) {
                        tracing::error!("open repository failed: {e}");
                    }
                });
            }),
        )
}

/// About: the running version and the support actions (report a problem / open
/// logs / star). Updates have their own category ([`updates_card`]).
fn about_card(p: &Palette) -> El {
    card("about", p)
        .child(heading(
            t!("settings.about").to_string(),
            t!("settings.aboutDesc").to_string(),
            p,
        ))
        .child(
            text(t!("settings.version", version => env!("CARGO_PKG_VERSION")).to_string())
                .color(p.text_secondary),
        )
        .child(support_row(p))
}

// ── Updates ──────────────────────────────────────────────────────────────────

/// The one-line status of the update flow (see `updater::UpdateStatus`).
pub(crate) fn update_status_text(s: &State) -> String {
    use crate::updater::UpdateStatus as U;
    if !s.update.supported {
        // A package-managed install is not "updates off", it updates through
        // apt / dnf / flatpak, and saying so is the difference between a user
        // who knows what to do and one who files a bug.
        return if s.update.needs_move {
            t!("settings.updatesNeedMove").to_string()
        } else if s.update.managed_elsewhere {
            t!("settings.updatesViaPackageManager").to_string()
        } else {
            t!("settings.updatesUnavailable").to_string()
        };
    }
    match &s.update.status {
        U::Idle => t!("settings.updateNotChecked").to_string(),
        U::Checking => t!("settings.updateChecking").to_string(),
        U::UpToDate => t!("settings.upToDate").to_string(),
        U::Available(f) if f.switch_to_native => t!("settings.nativeAvailable").to_string(),
        U::Downloading(f) if f.switch_to_native => t!("settings.nativeDownloading").to_string(),
        U::Ready(f) if f.switch_to_native => t!("settings.nativeReady").to_string(),
        U::Available(f) => t!("settings.updateAvailable", version => f.version).to_string(),
        U::Downloading(f) => t!("settings.updateDownloading", version => f.version).to_string(),
        U::Ready(f) => t!("settings.updateReady", version => f.version).to_string(),
        U::Restarting(v) => t!("settings.updateRestarting", version => v).to_string(),
        // The raw error is in the log; the page says what it means for the user.
        U::Failed(e) if e.to_lowercase().contains("signature") => {
            t!("settings.updateFailedSignature").to_string()
        }
        U::Failed(_) => t!("settings.updateFailed").to_string(),
    }
}

/// Release notes as display lines: `(is_heading, text)`. Markdown-ish bullets
/// (`-`, `*`, `•`) become "• item"; `#` headings and short non-bullet lines that
/// introduce bullets ("New", "Fixed") are headings; anything else is prose.
pub(crate) fn release_note_lines(notes: &str) -> Vec<(bool, String)> {
    let lines: Vec<&str> = notes
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let bullet = |l: &str| -> Option<String> {
        ["- ", "* ", "• "]
            .iter()
            .find_map(|p| l.strip_prefix(p))
            .map(|rest| format!("• {}", rest.trim()))
    };
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if let Some(b) = bullet(l) {
                (false, b)
            } else if l.starts_with('#') {
                (true, l.trim_start_matches('#').trim().to_string())
            } else {
                let intro = l.chars().count() <= 40
                    && lines.get(i + 1).is_some_and(|n| bullet(n).is_some());
                (intro, (*l).to_string())
            }
        })
        .collect()
}

/// "Last checked …", coarse and relative (no clock/timezone dependency).
pub(crate) fn last_checked_text(since: std::time::Duration) -> String {
    let mins = since.as_secs() / 60;
    if mins < 1 {
        t!("settings.lastCheckedNow").to_string()
    } else if mins < 60 {
        t!("settings.lastCheckedMinutes", n => mins).to_string()
    } else {
        t!("settings.lastCheckedHours", n => mins / 60).to_string()
    }
}

/// Updates: the installed version, where the update flow stands, its release
/// notes, and the actions, "Check Now" and, with a newer release on offer,
/// "Install & Restart".
fn updates_card(s: &State, p: &Palette) -> El {
    use crate::updater::UpdateStatus as U;
    let mut c = card("updates", p)
        .child(heading(
            t!("settings.updates").to_string(),
            t!("settings.updatesDesc").to_string(),
            p,
        ))
        .child(
            text(t!("settings.version", version => env!("CARGO_PKG_VERSION")).to_string())
                .font(type_::LABEL.mono())
                .color(p.text_secondary),
        );
    let mut status = col().key("update-status").gap(space::XXS).child(
        text(update_status_text(s))
            .font(type_::ITEM)
            .color(p.fg)
            .wrap(),
    );
    if s.update.supported
        && let Some(at) = s.update.last_checked
    {
        status = status.child(
            text(last_checked_text(at.elapsed()))
                .font(type_::CAPTION)
                .color(p.text_secondary),
        );
    }
    c = c.child(status);
    if let (U::Downloading(_), Some(pr)) = (&s.update.status, &s.update.progress) {
        c = c.child(download_progress(pr, p));
    }
    if let Some(notes) = s.update.status.found().and_then(|f| f.notes.clone()) {
        c = c.child(
            col()
                .key("update-notes")
                .gap(space::XS)
                .padding(space::MD)
                .radius(radius::MD)
                .fill(p.muted)
                .child(
                    text(t!("settings.releaseNotes").to_string())
                        .font(type_::SECTION)
                        .color(p.text_secondary),
                )
                .children(
                    release_note_lines(&notes)
                        .into_iter()
                        .map(|(heading, line)| {
                            if heading {
                                text(line).font(type_::LABEL).color(p.text_secondary).wrap()
                            } else {
                                text(line).font(type_::BODY).color(p.fg).wrap()
                            }
                        }),
                ),
        );
    }
    if !s.update.supported {
        return c;
    }
    let busy = matches!(
        s.update.status,
        U::Checking | U::Downloading(_) | U::Restarting(_)
    );
    let mut actions = row().gap(space::SM).flex_wrap().center_y();
    if let Some(f) = s.update.status.found().filter(|_| !busy) {
        let label = if f.switch_to_native {
            t!("settings.switchToNative").to_string()
        } else {
            t!("settings.installRestart").to_string()
        };
        actions = actions.child(
            el().key("install-update")
                .role("button")
                .label(label.clone())
                .focusable(true)
                .padding(space::MD)
                .radius(radius::MD)
                .fill(p.primary)
                .center()
                .cursor(Cursor::Pointer)
                .child(text(label).color(p.bg))
                .on_press(crate::updater::install_now),
        );
    }
    if !busy {
        actions = actions.child(
            support_button(
                "check-updates",
                t!("settings.checkNow").to_string(),
                &icons::REFRESH,
                p,
            )
            .on_press(crate::updater::check_now),
        );
    }
    c.child(actions)
}

/// The download bar under "Downloading version …": a determinate bar when the
/// size is known (an accessible progressbar), then "12.3 MB of 45.6 MB" and
/// "42 % · 2.1 MB/s · about 20 s left" once there's a speed to go on.
fn download_progress(pr: &crate::updater::DownloadProgress, p: &Palette) -> El {
    let frac = pr.fraction();
    let mut bar = el()
        .key("update-progress-bar")
        .role("progressbar")
        .label(t!("settings.downloadProgress").to_string())
        .w_full()
        .h(BAR_H)
        .radius(BAR_H * 0.5)
        .fill(p.muted)
        .clip_soft(0.0);
    if let Some(f) = frac {
        let pct = (f * 100.0).floor();
        bar = bar
            .range_value(f64::from(f), 0.0, 1.0)
            .a11y_value(format!("{pct}%"))
            .child(
                el().key("update-progress-fill")
                    .h_full()
                    .w_frac(f)
                    .radius(BAR_H * 0.5)
                    .fill(p.primary),
            );
    }
    let size = match pr.total {
        Some(total) => t!(
            "settings.downloadSize",
            done => format_size(pr.done),
            total => format_size(total)
        )
        .to_string(),
        None => format_size(pr.done),
    };
    let mut detail: Vec<String> = Vec::new();
    if let Some(f) = frac {
        let pct = (f * 100.0).floor();
        // "42 %" in German, Spanish and Czech; "42%" elsewhere.
        detail.push(if matches!(&*rust_i18n::locale(), "de" | "es" | "cs") {
            format!("{pct}\u{a0}%")
        } else {
            format!("{pct}%")
        });
    }
    if let Some(rate) = pr.rate.filter(|&r| r >= 1.0) {
        detail.push(t!("settings.downloadSpeed", rate => format_size(rate as u64)).to_string());
    }
    if let Some(secs) = pr.seconds_left().filter(|_| frac.is_some_and(|f| f < 1.0)) {
        detail.push(if secs < 60 {
            t!("settings.downloadSecondsLeft", n => secs.max(1)).to_string()
        } else {
            t!("settings.downloadMinutesLeft", n => secs.div_ceil(60)).to_string()
        });
    }
    col()
        .key("update-progress")
        .w_full()
        .gap(space::XS)
        .child(bar)
        .child(
            row()
                .gap(space::SM)
                .flex_wrap()
                .child(
                    text(size)
                        .key("update-progress-size")
                        .font(type_::CAPTION.mono())
                        .color(p.text_secondary),
                )
                .child(el().grow(1.0))
                .child(
                    text(detail.join(" · "))
                        .key("update-progress-detail")
                        .font(type_::CAPTION.mono())
                        .color(p.text_secondary),
                ),
        )
}

/// The download bar's thickness.
const BAR_H: f32 = 6.0;

/// A byte count for people: "850 KB", "12.3 MB", with the locale's decimal
/// separator (a comma in German, Spanish and Czech).
pub(crate) fn format_size(bytes: u64) -> String {
    let comma = matches!(&*rust_i18n::locale(), "de" | "es" | "cs");
    let s = if bytes < 1_000_000 {
        format!("{} KB", bytes.div_ceil(1000))
    } else if bytes < 1_000_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else {
        format!("{:.2} GB", bytes as f64 / 1e9)
    };
    if comma { s.replace('.', ",") } else { s }
}

/// Automatic updates: the two switches. Checking is on by default; installing
/// on its own is opt-in, and even then waits until the user quits.
fn automatic_updates_card(s: &State, p: &Palette) -> El {
    card("automatic-updates", p)
        .child(heading(
            t!("settings.automaticUpdates").to_string(),
            t!("settings.automaticUpdatesDesc").to_string(),
            p,
        ))
        .child(switch_row(
            "auto-check",
            t!("settings.autoCheck").to_string(),
            t!("settings.autoCheckDesc").to_string(),
            s.update.auto_check,
            |s: &mut State| {
                let on = !s.update.auto_check;
                crate::updater::set_auto_check(s, on);
            },
            p,
        ))
        .child(switch_row(
            "auto-install",
            t!("settings.autoInstall").to_string(),
            t!("settings.autoInstallDesc").to_string(),
            s.update.auto_install,
            |s: &mut State| {
                let on = !s.update.auto_install;
                crate::updater::set_auto_install(s, on);
            },
            p,
        ))
}

/// A labelled on/off setting: title + description on the left, an On/Off pill on
/// the right (the same pill as the loudness-columns switch). Keys:
/// `<key>-row` and `<key>-toggle`.
fn switch_row(
    key: &str,
    title: String,
    desc: String,
    on: bool,
    toggle: fn(&mut State),
    p: &Palette,
) -> El {
    row()
        .key(format!("{key}-row"))
        .center_y()
        .gap(space::SM)
        .flex_wrap()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(space::XXS)
                .child(text(title.clone()).font(type_::ITEM).color(p.fg))
                .child(
                    text(desc)
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .wrap(),
                ),
        )
        .child(
            el().key(format!("{key}-toggle"))
                .role("switch")
                .label(title)
                .focusable(true)
                .padding(space::SM)
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .fill(if on { p.primary } else { p.muted })
                .child(
                    text(if on {
                        t!("settings.on").to_string()
                    } else {
                        t!("settings.off").to_string()
                    })
                    .color(if on { p.bg } else { p.fg }),
                )
                .on_press(toggle),
        )
}

// ── Keyboard shortcuts ───────────────────────────────────────────────────────

/// The **Keyboard** category pane (mirrors the original soul-player's Keyboard
/// settings tab), now **editable**: a heading over a card listing every rebindable
/// playback shortcut, each an action label on the left and its current chord in a pill
/// on the right. Clicking a pill arms that row to "listen" for a new key (the next press
/// in `handle_key` is captured); a changed row grows a per-row reset, a clashing key is
/// refused with a note, and a "Reset all" restores the defaults. The pills show the
/// live binding via `Chord::label_on` (so they track the real `handle_key` table), and
/// the action labels are localized.
fn keyboard_settings(s: &State, p: &Palette) -> El {
    let platform = rune::KeyPlatform::current();
    let mut list = card("settings-keyboard-card", p);
    for action in crate::shortcuts::ShortcutAction::ALL {
        let capturing = s.kbd_capturing == Some(action);
        // The chord pill doubles as the "change shortcut" button; while listening it reads
        // "Press a key…" and lights up.
        let pill_text = if capturing {
            t!("settings.kbdListening").to_string()
        } else {
            s.shortcuts.chord(action).label_on(platform)
        };
        let (pill_fill, pill_fg) = if capturing {
            (p.primary.alpha(0.18), p.primary)
        } else {
            (p.muted, p.text_secondary)
        };
        let pill = text(pill_text)
            .font(type_::CAPTION.mono())
            .color(pill_fg)
            .px(space::SM)
            .py(space::XS)
            .radius(radius::SM)
            .fill(pill_fill)
            .key(format!("kbd-edit-{}", action.id()))
            .role("button")
            .label(t!("settings.kbdRebind").to_string())
            .help(t!("settings.kbdRebind").to_string())
            .focusable(true)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut State| crate::start_kbd_capture(st, action));
        let mut right = row().center_y().gap(space::SM).child(pill);
        // A changed row grows a reset-to-default affordance (circular-arrow icon button),
        // with an explicit size so it is a solid, separated hit target next to the pill.
        if !s.shortcuts.is_default(action) {
            right = right.child(
                el().key(format!("kbd-reset-{}", action.id()))
                    .role("button")
                    .label(t!("settings.kbdReset").to_string())
                    .help(t!("settings.kbdReset").to_string())
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .size(26.0, 22.0)
                    .radius(radius::SM)
                    .fill(p.muted)
                    .center()
                    .child(icon(&icons::REFRESH, 13.0).color(p.text_secondary))
                    .on_press(move |st: &mut State| crate::reset_keybind(st, action)),
            );
        }
        list = list.child(
            row()
                .key(format!("kbd-row-{}", action.id()))
                .center_y()
                .justify_between()
                .py(space::SM)
                .child(text(t!(action.label_key()).to_string()).color(p.fg))
                .child(right),
        );
    }
    let mut pane = col()
        .key("settings-keyboard-pane")
        .gap(space::LG)
        .child(heading(
            t!("settings.keyboardShortcuts").to_string(),
            t!("settings.keyboardShortcutsDesc").to_string(),
            p,
        ));
    // A refused rebind (the key was already taken) leaves a note naming the owner.
    if let Some((_, other)) = s.kbd_conflict {
        pane = pane.child(
            text(t!("settings.kbdConflict", action => t!(other.label_key())).to_string())
                .font(type_::CAPTION)
                .color(p.accent)
                .key("kbd-conflict"),
        );
    }
    pane = pane.child(list);
    // "Reset all to defaults", only once something has actually changed.
    if !s.shortcuts.all_default() {
        pane = pane.child(
            row().justify_end().child(
                text(t!("settings.kbdResetAll").to_string())
                    .font(type_::LABEL)
                    .color(p.text_secondary)
                    .px(space::SM)
                    .py(space::XS)
                    .radius(radius::SM)
                    .fill(p.muted)
                    .key("kbd-reset-all")
                    .role("button")
                    .label(t!("settings.kbdResetAll").to_string())
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .on_press(crate::reset_all_keybinds),
            ),
        );
    }
    pane
}

// ── Page ─────────────────────────────────────────────────────────────────────

thread_local! {
    /// Thumb geometry for the Settings scroll viewport: written each frame by the
    /// viewport's `on_scroll_offset` and read by the thumb's `live_rect`, so the
    /// bar follows the scroll in the same frame without re-running the view. One
    /// per render thread (there is a single Settings viewport at a time).
    static SETTINGS_SCROLL_THUMB: Live<[f32; 4]> = Live::new([0.0; 4]);
}

/// The Settings page: the category rail on the left, the selected category's
/// cards centred and width-capped on the right (mirroring the original's
/// `max-w-4xl mx-auto`), scrollable with a themed scrollbar.
pub fn settings_page(s: &State, p: &Palette, cx: &Cx<State>, vp: crate::ui::Viewport) -> El {
    let mobile = vp.is_mobile();
    let content = match s.settings_tab {
        SettingsTab::Appearance => col()
            .key("settings-content")
            .gap(space::LG)
            .child(theme_section_card(s, p, cx.system_dark()))
            .child(appearance_card(s, p))
            .child(navigation_card(s, p))
            .child(language_card(s, p)),
        SettingsTab::MusicData => {
            let mut c = col()
                .key("settings-content")
                .gap(space::LG)
                .child(music_data_card(s, p));
            // The Missing files card only shows when something is actually missing,
            // so the Sources page stays uncluttered on a healthy library.
            if !s.missing.is_empty() {
                c = c.child(missing_files_card(s, p));
            }
            c.child(managed_library_card(s, p))
        }
        SettingsTab::Audio => audio_pipeline(s, p, cx, mobile),
        SettingsTab::Keyboard => keyboard_settings(s, p),
        SettingsTab::Updates => col()
            .key("settings-content")
            .gap(space::LG)
            .child(updates_card(s, p))
            .child(automatic_updates_card(s, p)),
        SettingsTab::About => col()
            .key("settings-content")
            .gap(space::LG)
            .child(about_card(p))
            .child(uninstall_card(p)),
    };
    // Padding lives INSIDE the scroll viewport (no fixed dead gap above the first
    // card; the bottom margin travels with the content). The top inset is `LG`,
    // the same as the category rail and the main sidebar's nav, so the first card
    // lines up with the first rail item and the first nav item.
    let inner = content
        .w_full()
        .max_w(CONTENT_MAX_W)
        // Trim the side padding on a mobile pane so cards get the width back.
        .px(if mobile { space::MD } else { space::XL })
        .pt(space::LG)
        .pb(space::XXL);
    // One Live carries the thumb geometry from the viewport's scroll callback to
    // the thumb element in the same frame.
    let thumb = SETTINGS_SCROLL_THUMB.with(|t| t.clone());
    // The scroll VIEWPORT fills the whole body (so its scrollbar sits at the
    // window's far-right edge, not floating at the content column's edge);
    // `items_center` centers the `max_w`-capped content column within it, so
    // every tab's cards share one consistent width and a centered position
    // even when the window is wider than the column.
    let body = row()
        .key("settings-body")
        .grow(1.0)
        .min_h(0.0)
        .child(scrollbar::attach(
            col()
                .key("settings-scroll")
                .grow(1.0)
                .min_h(0.0)
                .items_center()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                // Fade the top/bottom edges as content runs under them.
                .scroll_edge_fade(20.0)
                .child(inner),
            "settings-scroll",
            &thumb,
            "settings-scrollbar",
            p,
        ));
    // Desktop: a fixed category rail beside the scrolling content. Mobile: the
    // categories ride a horizontal tab strip ABOVE the content (a `col`), so the
    // content gets the full narrow width instead of ~96px beside the 184px rail.
    if mobile {
        col()
            .key("settings")
            .grow(1.0)
            .min_h(0.0)
            .child(category_nav(s, p, true))
            .child(body)
    } else {
        row()
            .key("settings")
            .grow(1.0)
            .min_h(0.0)
            .child(category_nav(s, p, false))
            .child(body)
    }
}

// ── Organize modal (the "Add music → organize" apply flow) ───────────────────

/// Min / max width of the centered organize card, so it reads as a dialog on a
/// wide window and still fits a cramped one.
const ORGANIZE_CARD_MIN_W: f32 = 320.0;
const ORGANIZE_CARD_MAX_W: f32 = 460.0;

/// The shared surface of the organize modal card: a rounded, bordered panel on
/// the card colour, width-bounded so a long path truncates rather than overflows.
fn organize_card(p: &Palette) -> El {
    col()
        .key("organize-card")
        .fill(p.card)
        .radius(radius::LG)
        .border_sides([1.0; 4], p.border)
        .padding(space::LG)
        .gap(space::MD)
        .min_w(ORGANIZE_CARD_MIN_W)
        .max_w(ORGANIZE_CARD_MAX_W)
}

/// A modal title line (wraps so a longer locale reflows instead of overflowing).
fn organize_title(title: String, p: &Palette) -> El {
    text(title).font(type_::TITLE).color(p.fg).wrap()
}

/// One organize-modal action button (Confirm / Cancel / Close), mirroring
/// `theme_button`'s selected/idle fill; `primary` tints it as the affirmative
/// action.
fn organize_button(
    key: &str,
    label: String,
    primary: bool,
    p: &Palette,
    on_press: fn(&mut State),
) -> El {
    el().key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if primary { p.primary } else { p.muted })
        .child(text(label).color(if primary { p.bg } else { p.fg }))
        .on_press(on_press)
}

/// How many left-in-place albums the Confirm modal lists before "and N more".
const LEFT_SHOWN: usize = 5;

/// The localized reason an album's side files stay in place.
fn left_reason(r: organize::SideFilesLeft) -> String {
    use organize::SideFilesLeft::{
        AtSourceRoot, AudioConflict, NoAlbumFolder, NoSourceRoot, PartialSelection,
        SharedAlbumRoot, SplitAlbumFolders,
    };
    match r {
        SharedAlbumRoot => t!("settings.organizeLeftShared"),
        NoAlbumFolder => t!("settings.organizeLeftNoAlbumFolder"),
        AtSourceRoot => t!("settings.organizeLeftAtSourceRoot"),
        NoSourceRoot => t!("settings.organizeLeftNoSourceRoot"),
        AudioConflict => t!("settings.organizeLeftAudioConflict"),
        PartialSelection => t!("settings.organizeLeftPartialSelection"),
        SplitAlbumFolders => t!("settings.organizeLeftSplitAlbumFolders"),
        // `SideFilesLeft` is non-exhaustive: a newer core reason reads generically.
        _ => t!("settings.organizeLeftOther"),
    }
    .to_string()
}

/// The Confirm modal's list of albums whose side files stay behind (`None` when
/// none): one row per album (name, count, reason) with a few of its file names.
fn organize_left_list(left: &[organize_job::LeftAlbum], p: &Palette) -> Option<El> {
    if left.is_empty() {
        return None;
    }
    let mut c = col().key("organize-left").w_full().gap(space::XXS).child(
        text(t!("settings.organizeLeftTitle").to_string())
            .font(type_::CAPTION)
            .color(p.text_secondary),
    );
    for (i, l) in left.iter().take(LEFT_SHOWN).enumerate() {
        let row_text = t!(
            "settings.organizeLeftRow",
            folder => l.folder,
            files => tn("settings.organizeFileCount", l.files),
            reason => left_reason(l.reason)
        );
        c = c.child(
            text(row_text.to_string())
                .key(format!("organize-left-{i}"))
                .font(type_::CAPTION)
                .color(p.fg)
                .wrap(),
        );
        if !l.names.is_empty() {
            c = c.child(
                text(l.names.join(", "))
                    .key(format!("organize-left-{i}-names"))
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .truncate(),
            );
        }
    }
    if left.len() > LEFT_SHOWN {
        c = c.child(
            text(tn("settings.organizeLeftMore", left.len() - LEFT_SHOWN))
                .key("organize-left-more")
                .font(type_::CAPTION)
                .color(p.text_secondary),
        );
    }
    Some(c)
}

/// The Done screen's list of files that failed (`None` when none): the first few
/// as "name: error" (selected and truncated by `organize_job::failed_preview`),
/// then "and N more".
fn organize_failed_list(failed: &organize_job::FailedPreview, p: &Palette) -> Option<El> {
    if failed.rows.is_empty() {
        return None;
    }
    let mut c = col().key("organize-failed").w_full().gap(space::XXS).child(
        text(t!("settings.organizeFailedTitle").to_string())
            .key("organize-failed-title")
            .font(type_::CAPTION)
            .color(p.text_secondary),
    );
    for (i, (name, error)) in failed.rows.iter().enumerate() {
        c = c.child(
            text(t!("settings.organizeFailedRow", name => name, error => error).to_string())
                .key(format!("organize-failed-{i}"))
                .font(type_::CAPTION)
                .color(p.fg)
                .truncate(),
        );
    }
    if failed.more > 0 {
        c = c.child(
            text(tn("settings.organizeLeftMore", failed.more))
                .key("organize-failed-more")
                .font(type_::CAPTION)
                .color(p.text_secondary),
        );
    }
    Some(c)
}

/// The per-phase card content (without the scrim / modal wrapper).
fn organize_content(phase: &OrganizePhase, p: &Palette) -> El {
    match phase {
        OrganizePhase::Planning => organize_card(p).child(
            text(t!("settings.scanning").to_string())
                .key("organize-planning")
                .font(type_::TITLE)
                .color(p.fg)
                .wrap(),
        ),
        OrganizePhase::Confirm { plan, summary } => {
            let actions = t!(
                "settings.organizeConfirmSummary",
                copy => summary.copy,
                moved => summary.moved,
                dup => tn("settings.organizeDuplicates", summary.dup),
                conflict => tn("settings.organizeConflicts", summary.conflict)
            )
            .to_string();
            let files = t!(
                "settings.organizeConfirmFiles",
                audio => tn("settings.organizeAudioFiles", summary.audio),
                side => tn("settings.organizeSideFiles", summary.side)
            )
            .to_string();
            let mut card = organize_card(p)
                .child(organize_title(
                    t!("settings.organizeConfirmTitle").to_string(),
                    p,
                ))
                .child(
                    col()
                        .key("organize-confirm")
                        .w_full()
                        .gap(space::XXS)
                        .child(
                            text(files)
                                .key("organize-confirm-files")
                                .font(type_::BODY)
                                .color(p.fg)
                                .wrap(),
                        )
                        .child(
                            text(actions)
                                .key("organize-confirm-actions")
                                .font(type_::BODY)
                                .color(p.fg)
                                .wrap(),
                        )
                        .child(
                            text(plan.dest_root.to_string_lossy().into_owned())
                                .font(type_::CAPTION)
                                .color(p.text_secondary)
                                .truncate(),
                        ),
                );
            if summary.folder_inferred > 0 {
                let n = summary.folder_inferred;
                let warning = if summary.disc_folders_available {
                    tn("settings.organizeDiscWarning", n)
                } else {
                    tn("settings.organizeDiscWarningFlat", n)
                };
                card = card.child(
                    text(warning)
                        .key("organize-disc-warning")
                        .font(type_::CAPTION)
                        .color(p.warning)
                        .wrap(),
                );
            }
            if summary.cues_not_rewritten > 0 {
                card = card.child(
                    text(tn(
                        "settings.organizeCuesUnchanged",
                        summary.cues_not_rewritten,
                    ))
                    .key("organize-cues-unchanged")
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .wrap(),
                );
            }
            if let Some(list) = organize_left_list(&summary.left, p) {
                card = card.child(list);
            }
            card.child(
                row()
                    .gap(space::SM)
                    .flex_wrap()
                    .child(organize_button(
                        "organize-cancel",
                        t!("settings.cancel").to_string(),
                        false,
                        p,
                        organize_dismiss,
                    ))
                    .child(organize_button(
                        "organize-confirm-go",
                        t!("settings.confirm").to_string(),
                        true,
                        p,
                        organize_confirm,
                    )),
            )
        }
        OrganizePhase::Applying {
            done,
            total,
            current,
        } => organize_card(p)
            .child(organize_title(
                t!("settings.organizeApplying").to_string(),
                p,
            ))
            .child(
                text(format!("{done} / {total}"))
                    .key("organize-progress")
                    .font(type_::BODY)
                    .color(p.fg),
            )
            .child(
                text(current.clone())
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .truncate(),
            ),
        OrganizePhase::Done { summary, failed } => {
            let line = t!(
                "settings.organizeDoneSummary",
                copied => tn("settings.organizeDoneCopied", summary.copied),
                moved => tn("settings.organizeDoneMoved", summary.moved),
                skipped => tn("settings.organizeDoneSkipped", summary.skipped),
                failed => tn("settings.organizeDoneFailed", summary.failed.len())
            )
            .to_string();
            let mut card = organize_card(p)
                .child(organize_title(
                    t!("settings.organizeDoneTitle").to_string(),
                    p,
                ))
                .child(
                    text(line)
                        .key("organize-done")
                        .font(type_::BODY)
                        .color(p.fg)
                        .wrap(),
                );
            if summary.pruned_dirs > 0 {
                card = card.child(
                    text(tn("settings.organizePruned", summary.pruned_dirs))
                        .key("organize-pruned")
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .wrap(),
                );
            }
            if let Some(list) = organize_failed_list(failed, p) {
                card = card.child(list);
            }
            card.child(row().child(organize_button(
                "organize-close",
                t!("settings.close").to_string(),
                true,
                p,
                organize_dismiss,
            )))
        }
    }
}

/// The managed-library organize **modal**: a centered card over a dim scrim,
/// mounted on the root overlay layer (via [`settings_overlays`]) so it shows over
/// any route. `None` when the flow is idle (`State::organize` is `None`).
///
/// The scrim is a full-window element (`absolute` + `w_full`/`h_full`) that dims
/// the pane; the card inside is the `modal`, so rune traps focus in it, makes the
/// background inert, and dismisses on Escape or an outside (scrim) press in every
/// phase, including mid-Confirm, where an outside press simply cancels (the same
/// as the Cancel button).
pub fn organize_overlay(s: &State, p: &Palette) -> Option<El> {
    let phase = s.organize.as_ref()?;
    Some(
        col()
            .key("organize-modal")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .center()
            .fill(Color::BLACK.alpha(0.45))
            .child(organize_content(phase, p).modal(true, organize_dismiss)),
    )
}

/// Settings' root-mounted overlay layer: the open dropdown's floating panel, if
/// any. [`crate::view`] mounts this after the shell so it draws above everything
/// and escapes the content scroll viewport's clip (see [`dropdown::panel`]).
/// Empty when no settings dropdown is open.
pub fn settings_overlays(s: &State, p: &Palette, cx: &Cx<State>) -> Vec<El> {
    let mut overlays = Vec::new();
    if dropdown::is_open(s, LANG_PICKER) {
        // Match the panel width to the trigger (once it has a committed layout).
        let width = cx.layout_size(LANG_PICKER).map(|wh| wh[0]);
        overlays.push(dropdown::panel(
            LANG_PICKER,
            &language_options(),
            &s.locale_pref,
            width,
            |s: &mut State, id: &str| set_locale_pref(s, id),
            None,
            p,
        ));
    }
    if dropdown::is_open(s, ADD_SOURCE_MENU) {
        overlays.push(add_source_menu(s, p));
    }
    // The remote connect form outlives the add-source menu (opening it closes
    // the menu), so it's gated on its own flag rather than `dropdown::is_open`.
    if let Some(form) = remote_form_overlay(s, p) {
        overlays.push(form);
    }
    if let Some(editor) = theme_editor_overlay(s, p, cx) {
        overlays.push(editor);
    }
    if dropdown::is_open(s, ADD_DSP_MENU) {
        overlays.push(add_dsp_menu(p));
    }
    if dropdown::is_open(s, PROFILE_PICKER) {
        // Match the panel width to the trigger; the active profile is pre-selected.
        let width = cx.layout_size(PROFILE_PICKER).map(|wh| wh[0]);
        let active = s.profile_set.active_index().to_string();
        overlays.push(dropdown::panel(
            PROFILE_PICKER,
            &profile_options(s),
            &active,
            width,
            |s: &mut State, id: &str| {
                if let Ok(i) = id.parse::<usize>() {
                    switch_profile(s, i);
                }
            },
            None,
            p,
        ));
    }
    if dropdown::is_open(s, MANAGED_TEMPLATE) {
        // Match the panel width to the trigger (once it has a committed layout).
        let width = cx.layout_size(MANAGED_TEMPLATE).map(|wh| wh[0]);
        overlays.push(dropdown::panel(
            MANAGED_TEMPLATE,
            &preset_options(),
            split_template_id(&s.managed_template).0,
            width,
            |s: &mut State, id: &str| set_managed_layout(s, id),
            None,
            p,
        ));
    }
    if dropdown::is_open(s, MANAGED_MULTI_DISC) {
        let width = cx.layout_size(MANAGED_MULTI_DISC).map(|wh| wh[0]);
        let selected = if split_template_id(&s.managed_template).1 {
            "disc-folders"
        } else {
            "one-folder"
        };
        overlays.push(dropdown::panel(
            MANAGED_MULTI_DISC,
            &multi_disc_options(),
            selected,
            width,
            |s: &mut State, id: &str| set_managed_disc_folders(s, id == "disc-folders"),
            None,
            p,
        ));
    }
    // The Missing files review sub-view draws over the Sources page (below the
    // organize modal, which can still open from anywhere).
    if let Some(modal) = missing_files_overlay(s, p) {
        overlays.push(modal);
    }
    // The managed-library organize modal draws over everything (and any route),
    // last, so it stacks above any dropdown panel still mounted beneath it.
    if let Some(modal) = organize_overlay(s, p) {
        overlays.push(modal);
    }
    overlays
}

// ── Missing files (card + review sub-view) ───────────────────────────────────
//
// Render-only: every decision (grouping, sorting, selection, the confirm wording,
// the relink-failure message) lives in `crate::missing::MissingFilesModel`, built
// from `host.ghosts()` in `apply_watch`. This renders `s.missing` and dispatches
// the Locate / Forget actions to `crate::relink_missing` / the forget handlers.

/// The Missing files card under Sources: a heading, the current missing count,
/// and a "Review" button that opens the sub-view. The caller renders it only when
/// something is missing, so it never shows a "0 missing" card.
pub fn missing_files_card(s: &State, p: &Palette) -> El {
    card("missing-files", p)
        .child(
            row()
                .w_full()
                .gap(space::MD)
                .items_start()
                .flex_wrap()
                .child(
                    heading(
                        t!("settings.missingFiles.card").to_string(),
                        t!("settings.missingFiles.cardDesc").to_string(),
                        p,
                    )
                    .grow(1.0)
                    .min_w(180.0),
                )
                .child(
                    el().key("missing-files-review")
                        .role("button")
                        .label(t!("settings.missingFiles.review").to_string())
                        .focusable(true)
                        .center_y()
                        .px(space::MD)
                        .py(space::SM)
                        .radius(radius::SM)
                        .fill(p.primary)
                        .cursor(Cursor::Pointer)
                        .child(text(t!("settings.missingFiles.review").to_string()).color(p.bg))
                        .on_press(open_missing_review),
                ),
        )
        .child(
            text(tn("settings.missingFiles.count", s.missing.total()))
                .key("missing-files-count")
                .font(type_::BODY)
                .color(p.text_secondary)
                .wrap(),
        )
}

/// The Missing files review sub-view, a centered modal over the Sources page.
/// `None` when it is not open.
pub fn missing_files_overlay(s: &State, p: &Palette) -> Option<El> {
    if !s.settings_missing_open {
        return None;
    }
    Some(
        col()
            .key("missing-files-modal")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .center()
            .fill(Color::BLACK.alpha(0.45))
            .child(missing_files_panel(s, p).modal(true, close_missing_review)),
    )
}

/// The modal card shell (border, padding, width bounds), mirroring the organize
/// modal so the two dialogs read alike.
fn missing_panel_card(p: &Palette) -> El {
    col()
        .key("missing-files-card")
        .fill(p.card)
        .radius(radius::LG)
        .border_sides([1.0; 4], p.border)
        .padding(space::LG)
        .gap(space::MD)
        .min_w(ORGANIZE_CARD_MIN_W)
        .max_w(ORGANIZE_CARD_MAX_W)
}

/// The modal's content: a header, then either the pending "Forget…" confirmation,
/// the empty state, or the grouped list (with an error line + selection action).
fn missing_files_panel(s: &State, p: &Palette) -> El {
    let mut c = missing_panel_card(p).child(missing_panel_header(p));
    // A pending confirmation takes over the body (the same move as the organizer).
    if let Some(msg) = s.missing.confirm_message() {
        return c.child(missing_confirm_block(msg, p));
    }
    if s.missing.is_empty() {
        return c.child(
            text(t!("settings.missingFiles.empty").to_string())
                .key("missing-files-empty")
                .font(type_::BODY)
                .color(p.text_secondary)
                .wrap(),
        );
    }
    let mut list = col().key("missing-files-list").w_full().gap(space::MD);
    for (i, g) in s.missing.groups().iter().enumerate() {
        list = list.child(missing_group(s, i, g, p));
    }
    c = c.child(list);
    if let Some(err) = &s.missing_error {
        c = c.child(
            text(err.clone())
                .key("missing-files-error")
                .font(type_::CAPTION)
                .color(p.danger)
                .wrap(),
        );
    }
    if s.missing.selected_count() > 0 {
        c = c.child(
            row()
                .key("missing-selection-bar")
                .w_full()
                .gap(space::SM)
                .child(organize_button(
                    "missing-forget-selected",
                    t!("settings.missingFiles.forgetSelected").to_string(),
                    true,
                    p,
                    ask_forget_missing_selected,
                )),
        );
    }
    c
}

/// The modal header: the title + description on the left, a close button right.
fn missing_panel_header(p: &Palette) -> El {
    row()
        .w_full()
        .gap(space::MD)
        .items_start()
        .child(
            col()
                .grow(1.0)
                .gap(space::XXS)
                .child(organize_title(
                    t!("settings.missingFiles.card").to_string(),
                    p,
                ))
                .child(
                    text(t!("settings.missingFiles.cardDesc").to_string())
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .wrap(),
                ),
        )
        .child(
            el().key("missing-files-close")
                .role("button")
                .label(t!("common.back").to_string())
                .focusable(true)
                .px(space::SM)
                .py(space::XS)
                .radius(radius::SM)
                .fill(p.muted)
                .cursor(Cursor::Pointer)
                .child(
                    text(t!("common.back").to_string())
                        .font(type_::LABEL)
                        .color(p.fg),
                )
                .on_press(close_missing_review),
        )
}

/// The "Forget…" confirmation body: the counted warning + Cancel / Forget.
fn missing_confirm_block(msg: String, p: &Palette) -> El {
    col()
        .key("missing-forget-confirm")
        .w_full()
        .gap(space::MD)
        .child(text(msg).font(type_::BODY).color(p.fg).wrap())
        .child(
            row()
                .gap(space::SM)
                .flex_wrap()
                .child(organize_button(
                    "missing-forget-cancel",
                    t!("common.cancel").to_string(),
                    false,
                    p,
                    cancel_forget_missing,
                ))
                .child(organize_button(
                    "missing-forget-go",
                    t!("settings.missingFiles.forgetConfirmAction").to_string(),
                    true,
                    p,
                    confirm_forget_missing,
                )),
        )
}

/// One album group: a select-all box + album/artist/count/"missing since", a
/// per-group "Forget…", then its track rows.
fn missing_group(s: &State, i: usize, g: &MissingGroup, p: &Palette) -> El {
    let album = if g.album.is_empty() {
        basename(&g.last_folder)
    } else {
        g.album.clone()
    };
    let mut c = col()
        .key(format!("missing-group-{i}"))
        .w_full()
        .gap(space::SM)
        .child(
            row()
                .w_full()
                .gap(space::SM)
                .items_center()
                .flex_wrap()
                .child(missing_check(
                    format!("missing-group-check-{i}"),
                    s.missing.group_all_selected(i),
                    // The box toggles selection; its label says so (not "Forget"),
                    // so a screen reader does not announce a delete action.
                    t!("settings.missingFiles.selectAllIn", album => album.clone()).to_string(),
                    p,
                    move |s: &mut State| toggle_missing_group(s, i),
                ))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(160.0)
                        .gap(space::XXS)
                        .child(text(album).font(type_::ITEM_STRONG).color(p.fg).wrap())
                        .child(
                            text(missing_group_subtitle(g))
                                .font(type_::CAPTION)
                                .color(p.text_secondary)
                                .wrap(),
                        ),
                )
                .child(
                    el().key(format!("missing-forget-{i}"))
                        .role("button")
                        .label(t!("settings.missingFiles.forget").to_string())
                        .focusable(true)
                        .px(space::SM)
                        .py(space::XS)
                        .radius(radius::SM)
                        .fill(p.muted)
                        .cursor(Cursor::Pointer)
                        .child(
                            text(t!("settings.missingFiles.forget").to_string())
                                .font(type_::LABEL)
                                .color(p.fg),
                        )
                        .on_press(move |s: &mut State| ask_forget_missing_group(s, i)),
                ),
        );
    for (j, track) in g.tracks.iter().enumerate() {
        c = c.child(missing_file_row(s, i, j, g, track, p));
    }
    c
}

/// "Artist · N tracks · Missing <when>" for a group (artist dropped when blank).
fn missing_group_subtitle(g: &MissingGroup) -> String {
    let tracks = tn("settings.missingFiles.groupTracks", g.tracks.len());
    let since = t!(
        "settings.missingFiles.missingSince",
        when => relative_time(now_unix(), Some(u64::from(g.missing_since_s)))
    )
    .to_string();
    if g.artist.is_empty() {
        format!("{tracks} · {since}")
    } else {
        format!("{} · {tracks} · {since}", g.artist)
    }
}

/// One missing track row: a select box, its title + last path, and a "Locate…"
/// button opening a native file dialog to relink it.
fn missing_file_row(
    s: &State,
    i: usize,
    j: usize,
    g: &MissingGroup,
    track: &MissingTrack,
    p: &Palette,
) -> El {
    let key = track.key();
    let title = if track.title.is_empty() {
        basename(&track.last_path)
    } else {
        track.title.clone()
    };
    let select_key = key.clone();
    row()
        .key(format!("missing-row-{i}-{j}"))
        .w_full()
        .gap(space::SM)
        .items_center()
        .flex_wrap()
        .child(missing_check(
            format!("missing-check-{i}-{j}"),
            s.missing.is_selected(&key),
            title.clone(),
            p,
            move |s: &mut State| toggle_missing(s, select_key.clone()),
        ))
        .child(
            col()
                .grow(1.0)
                .min_w(160.0)
                .gap(space::XXS)
                .child(text(title.clone()).font(type_::BODY).color(p.fg).truncate())
                .child(
                    text(track.last_path.to_string_lossy().into_owned())
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .truncate(),
                ),
        )
        .child(missing_locate_button(i, j, g.root.clone(), track, p))
}

/// The per-row "Locate…" button: opens a native file dialog filtered to audio,
/// starting in the track's last folder (or the nearest ancestor that still
/// exists), and relinks the ghost to the chosen file.
fn missing_locate_button(
    i: usize,
    j: usize,
    root: std::path::PathBuf,
    track: &MissingTrack,
    p: &Palette,
) -> El {
    let uid = track.uid;
    let title = if track.title.is_empty() {
        basename(&track.last_path)
    } else {
        track.title.clone()
    };
    let start_dir = nearest_existing_dir(&track.last_path);
    el().key(format!("missing-locate-{i}-{j}"))
        .role("button")
        .label(t!("settings.missingFiles.locate").to_string())
        .focusable(true)
        .px(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .fill(p.primary)
        .cursor(Cursor::Pointer)
        .child(
            text(t!("settings.missingFiles.locate").to_string())
                .font(type_::LABEL)
                .color(p.bg),
        )
        .on_press_tx(move |_s: &mut State, tx: &mut Tx| {
            let relink_root = root.clone();
            tx.open_file(
                FileDialogOptions {
                    title: t!("settings.missingFiles.locateDialog", title => title.clone())
                        .to_string(),
                    directory: start_dir.clone(),
                    ..Default::default()
                }
                .filter("Audio", crate::open_files::AUDIO_EXTS),
                move |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        relink_missing(s, relink_root.clone(), uid, path);
                    }
                },
            );
        })
}

/// A small square check box (shared by the group select-all and per-row ticks).
fn missing_check(
    key: String,
    checked: bool,
    label: String,
    p: &Palette,
    on_press: impl Fn(&mut State) + 'static,
) -> El {
    let mut t = el()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .size(TOGGLE_PX, TOGGLE_PX)
        .radius(radius::XS)
        .center()
        .cursor(Cursor::Pointer)
        .fill(if checked { p.primary } else { p.muted })
        .on_press(on_press);
    if checked {
        t = t.child(icon(&icons::CHECK, TOGGLE_ICON_PX).color(p.bg));
    }
    t
}

/// The nearest ancestor of `path` that still exists on disk, so a "Locate…"
/// dialog opens somewhere real even after the whole folder was removed. `None`
/// when no ancestor exists (or the path is bare).
fn nearest_existing_dir(path: &Path) -> Option<std::path::PathBuf> {
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if dir.is_dir() {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{ExclusiveDisplay, exclusive_display};
    use soul_player_host::{ExclusiveStatus, SignalPath, SourceCodec, SourceFormat};

    fn sp(exclusive: bool) -> SignalPath {
        SignalPath {
            source: SourceFormat::Pcm { bits: 24 },
            codec: SourceCodec::Flac,
            decoded_rate: 96_000,
            decoded_bits: 24,
            channels: 2,
            replay_gain_db: 0.0,
            device_rate: 96_000,
            resampling: false,
            output_bits: 24,
            exclusive,
            loudness: None,
        }
    }

    /// The ReplayGain-preamp slider's position<->dB map must be a true inverse pair
    /// over the ±GAIN_LIMIT_DB range (endpoints, unity midpoint, clamp, round-trip),
    /// so dragging the slider and reading the number back never drift. Both fns were
    /// untested.
    #[test]
    fn preamp_slider_and_db_are_inverse_maps_over_the_gain_range() {
        use super::{GAIN_LIMIT_DB, db_to_slider, slider_to_db};

        // slider_to_db: 0.0 -> -limit, 0.5 -> 0 dB (unity), 1.0 -> +limit (within the
        // 0.1 dB rounding quantum).
        assert!(
            (slider_to_db(0.0) - (-GAIN_LIMIT_DB)).abs() < 0.06,
            "slider 0.0 maps to -GAIN_LIMIT_DB"
        );
        assert!(
            slider_to_db(0.5).abs() < 0.06,
            "slider 0.5 maps to 0 dB (unity)"
        );
        assert!(
            (slider_to_db(1.0) - GAIN_LIMIT_DB).abs() < 0.06,
            "slider 1.0 maps to +GAIN_LIMIT_DB"
        );

        // db_to_slider: the exact affine inverse (no rounding) at the endpoints + unity.
        assert!((db_to_slider(-GAIN_LIMIT_DB) - 0.0).abs() < 1e-6);
        assert!((db_to_slider(0.0) - 0.5).abs() < 1e-6);
        assert!((db_to_slider(GAIN_LIMIT_DB) - 1.0).abs() < 1e-6);

        // Out-of-range dB clamps onto [0, 1], a slider can't leave its track.
        assert_eq!(db_to_slider(GAIN_LIMIT_DB + 100.0), 1.0);
        assert_eq!(db_to_slider(-GAIN_LIMIT_DB - 100.0), 0.0);

        // Round-trip: a grid-aligned dB inside the range survives db -> slider -> db
        // within the 0.1 dB quantum (slider_to_db rounds to 0.1).
        for &db in &[-12.0_f32, -6.0, -0.5, 0.0, 3.0, 6.0, 12.0] {
            if db.abs() <= GAIN_LIMIT_DB {
                let back = slider_to_db(db_to_slider(db));
                assert!((back - db).abs() < 0.05, "dB {db} round-trips to {back}");
            }
        }
    }

    /// Remote-URL equality normalization (persisted-vs-live comparison): trailing
    /// slashes are trimmed so `http://h:8080/` and `http://h:8080` compare equal,
    /// mirroring the host's own `trim_end_matches('/')`. Previously untested.
    #[test]
    fn normalize_remote_url_trims_trailing_slashes_for_equality() {
        use super::normalize_remote_url;

        assert_eq!(normalize_remote_url("http://h:8080/"), "http://h:8080");
        assert_eq!(
            normalize_remote_url("http://h:8080"),
            "http://h:8080",
            "a URL with no trailing slash is unchanged"
        );
        // The one variance a persisted and a live URL can differ by normalizes away.
        assert_eq!(
            normalize_remote_url("http://h:8080/"),
            normalize_remote_url("http://h:8080"),
        );
        // `trim_end_matches` trims ALL trailing slashes (the host mirrors this), but
        // never an interior slash or a path segment's content.
        assert_eq!(normalize_remote_url("http://h:8080//"), "http://h:8080");
        assert_eq!(
            normalize_remote_url("http://h:8080/v0/"),
            "http://h:8080/v0"
        );
    }

    #[test]
    fn exclusive_display_maps_status_to_the_right_message() {
        use ExclusiveDisplay::*;
        // Not requested → shared by choice (the status is irrelevant).
        assert_eq!(
            exclusive_display(true, false, None, ExclusiveStatus::Shared),
            Shared
        );
        // Active: the live signal path says exclusive → show the backend + device format.
        // The API name is platform-specific (CI runs on Linux/macOS too), so assert via
        // the same helper instead of hardcoding "WASAPI".
        assert_eq!(
            exclusive_display(true, true, Some(sp(true)), ExclusiveStatus::Active),
            Active(format!(
                "{} exclusive · 96 kHz · 24-bit",
                crate::views::signal_path::output_api()
            ))
        );
        // Requested, fell back to shared → surface the DEVICE'S reason verbatim.
        assert_eq!(
            exclusive_display(
                true,
                true,
                Some(sp(false)),
                ExclusiveStatus::FellBack("device is in use by another app".into()),
            ),
            FellBack("device is in use by another app".into())
        );
        // Requested + strict, couldn't open → stopped, with the reason.
        assert_eq!(
            exclusive_display(
                true,
                true,
                None,
                ExclusiveStatus::Unavailable("no exclusive format".into()),
            ),
            Stopped("no exclusive format".into())
        );
        // Requested, but no device has spawned yet → pending (applies next session).
        assert_eq!(
            exclusive_display(true, true, None, ExclusiveStatus::Shared),
            Pending
        );

        // No exclusive backend in this build: the answer is the same whatever
        // the toggle, the signal path or the last spawn said, the user must be
        // told the feature isn't there, not shown a stale "fell back" reason or
        // a hopeful "pending" for something that will never apply.
        for (requested, path, status) in [
            (false, None, ExclusiveStatus::Shared),
            (true, None, ExclusiveStatus::Shared),
            (true, Some(sp(true)), ExclusiveStatus::Active),
            (
                true,
                Some(sp(false)),
                ExclusiveStatus::FellBack("not available on this platform".into()),
            ),
            (
                true,
                None,
                ExclusiveStatus::Unavailable("not available on this platform".into()),
            ),
        ] {
            assert_eq!(
                exclusive_display(false, requested, path, status),
                Unsupported,
                "an unsupported build always reports Unsupported (requested={requested})"
            );
        }
    }

    /// The status badge must make "applied right now" visually distinct from "idle"
    /// and "not applied yet", the whole point of the card. Active is its own kind
    /// (prominent); shared is neutral; everything that isn't actually bit-perfect
    /// (pending / fell back / stopped) reads as attention and surfaces its detail.
    #[test]
    fn exclusive_status_badge_distinguishes_applied_from_idle() {
        use super::{StatusKind, exclusive_status};
        use ExclusiveDisplay::*;

        let (txt, kind) = exclusive_status(&Active("96 kHz · 24-bit".to_string()));
        assert_eq!(
            kind,
            StatusKind::Active,
            "live bit-perfect is the Active kind"
        );
        assert!(
            txt.contains("96 kHz · 24-bit"),
            "names the live format: {txt}"
        );

        assert_eq!(
            exclusive_status(&Shared).1,
            StatusKind::Neutral,
            "shared/off is neutral, not a working state"
        );
        assert_eq!(
            exclusive_status(&Pending).1,
            StatusKind::Attention,
            "pending is NOT applied yet → attention, never Active"
        );

        let (fb, fk) = exclusive_status(&FellBack("device in use".to_string()));
        assert_eq!(fk, StatusKind::Attention);
        assert!(
            fb.contains("device in use"),
            "surfaces the fallback reason: {fb}"
        );
        assert_eq!(
            exclusive_status(&Stopped("no format".to_string())).1,
            StatusKind::Attention
        );

        // The three kinds are genuinely distinct, so applied never looks like idle.
        assert_ne!(StatusKind::Active, StatusKind::Neutral);
        assert_ne!(StatusKind::Active, StatusKind::Attention);
    }

    /// A package-managed install must not be told "updates are turned off for
    /// this build". They are not off, they arrive through apt, dnf or flatpak,
    /// and the app deliberately does not touch a root-owned binary. The two
    /// cases look identical to `supported == false`, so the message is the only
    /// thing distinguishing them, and getting it wrong turns working behaviour
    /// into a bug report.
    #[test]
    fn the_updates_page_distinguishes_package_managed_from_disabled() {
        use crate::State;
        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());

        s.update.supported = false;
        s.update.managed_elsewhere = true;
        let managed = super::update_status_text(&s);
        assert!(
            managed.to_lowercase().contains("package manager"),
            "a .deb/.rpm/Flatpak install should be pointed at its package \
             manager, got {managed:?}"
        );

        s.update.managed_elsewhere = false;
        let off = super::update_status_text(&s);
        assert_ne!(
            off, managed,
            "a build with updates compiled out is a different situation and \
             must not reuse the package-manager wording"
        );
        assert!(off.to_lowercase().contains("build"), "got {off:?}");
    }

    /// The skip notice has to answer "how many, which formats, and why", a bare
    /// count is the thing users already complain about, because it does not say
    /// whether the files are unplayable everywhere or just in this build.
    #[test]
    fn skip_notice_names_every_format_and_its_reason() {
        use std::path::Path;

        use super::skip_notice_text;
        use soul_player_host::{SkipReason, SkippedGroup};
        let _locale = crate::config::use_test_locale("en");

        let groups = vec![
            SkippedGroup {
                extension: "aac".into(),
                reason: SkipReason::DecoderDisabled,
                count: 2,
            },
            SkippedGroup {
                extension: "wma".into(),
                reason: SkipReason::UnsupportedFormat,
                count: 1,
            },
        ];
        let text = skip_notice_text(Path::new("/music/Rips"), &groups);
        // The total is the SUM across groups, not the number of groups, the two
        // differ exactly when it matters (here: 3 files, 2 formats).
        assert!(
            text.starts_with("3 files skipped in Rips: "),
            "expected a total and the folder name, got {text:?}"
        );
        assert!(
            text.contains("2 .aac (decoder not enabled in this build)"),
            "the gated-decoder reason must be stated, these files WOULD play in \
             another build, and the user can act on that; got {text:?}"
        );
        assert!(
            text.contains("1 .wma (format not supported)"),
            "an unsupported format must be named too; got {text:?}"
        );
    }

    /// The folder shown is the source's own name, not its whole path, the card
    /// is already narrow and the full path pushes the reason off the end.
    #[test]
    fn skip_notice_shows_the_folder_name_not_the_whole_path() {
        use std::path::Path;

        use super::skip_notice_text;
        use soul_player_host::{SkipReason, SkippedGroup};
        let _locale = crate::config::use_test_locale("en");

        let groups = vec![SkippedGroup {
            extension: "ape".into(),
            reason: SkipReason::UnsupportedFormat,
            count: 7,
        }];
        let text = skip_notice_text(Path::new("/home/me/Music/Lossless Archive"), &groups);
        assert!(text.contains("Lossless Archive"), "got {text:?}");
        assert!(
            !text.contains("/home/me"),
            "the leading path must not be shown; got {text:?}"
        );
        assert!(text.contains("7 .ape"), "got {text:?}");
    }

    /// The output picker says up front which devices can never be bit-perfect.
    #[test]
    fn output_picker_captions_each_device_with_its_transport() {
        use super::{Transport, output_card, transport_caption};
        use crate::State;
        use rune::{Cx, El, Env, Runtime};
        let _locale = crate::config::use_test_locale("en");

        assert_eq!(transport_caption(&Transport::Usb), "USB");
        assert_eq!(transport_caption(&Transport::BuiltIn), "Built-in");
        assert_eq!(
            transport_caption(&Transport::AirPlay),
            "AirPlay · not bit-perfect"
        );
        assert_eq!(
            transport_caption(&Transport::Bluetooth),
            "Bluetooth · not bit-perfect"
        );

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            output_card(s, &p)
        }
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.output_devices = vec!["Speakers".into(), "Living Room".into(), "Unknown".into()];
        s.output_transports = [
            ("Speakers".to_string(), Transport::BuiltIn),
            ("Living Room".to_string(), Transport::AirPlay),
        ]
        .into_iter()
        .collect();
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (900.0, 720.0), env);
        rt.frame(0.0);
        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(texts.iter().any(|t| t == "Built-in"), "{texts:?}");
        assert!(
            texts.iter().any(|t| t == "AirPlay · not bit-perfect"),
            "{texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Unknown"),
            "a device with no known transport still lists"
        );
        let airplay = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("output-1"))
            .expect("the AirPlay button");
        assert_eq!(
            airplay.label.as_deref(),
            Some("Living Room, AirPlay · not bit-perfect"),
            "screen readers hear the warning too"
        );
    }

    /// While the first (off-thread, possibly multi-second) device enumeration is still in
    /// flight, the picker shows a "scanning" row rather than a mistaken "none detected"; once
    /// it lands and the list is genuinely empty, it shows the real "none" message instead.
    #[test]
    fn output_picker_shows_a_scanning_row_until_devices_load() {
        use super::output_card;
        use crate::State;
        use rune::{Cx, El, Env, Runtime};
        let _locale = crate::config::use_test_locale("en");

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            output_card(s, &p)
        }

        // Still enumerating (empty list, loading) → a "scanning" row, NOT "none detected".
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.output_devices.clear();
        s.output_devices_loading = true;
        let mut rt = Runtime::new(
            s,
            test_view,
            (900.0, 720.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(
            texts.iter().any(|t| t.contains("Scanning")),
            "a scanning row shows while the first enumeration is in flight: {texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t.contains("No output devices")),
            "the 'none detected' message must NOT show while still scanning: {texts:?}"
        );

        // Enumeration landed, still empty → the real "none detected" message, no scanning row.
        let mut s2 = State::new(soul_player_host::PlayerHandle::offline());
        s2.output_devices.clear();
        s2.output_devices_loading = false;
        let mut rt2 = Runtime::new(
            s2,
            test_view,
            (900.0, 720.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        rt2.frame(0.0);
        let texts2: Vec<String> = rt2.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(
            texts2.iter().any(|t| t.contains("No output devices")),
            "once loaded and empty, show the real 'none detected' message: {texts2:?}"
        );
        assert!(
            !texts2.iter().any(|t| t.contains("Scanning")),
            "no scanning row once the enumeration has landed: {texts2:?}"
        );
    }
}
