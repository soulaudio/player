//! The dev-only hardware device manager dialog (opened by the Device button next
//! to the Settings gear). A scrim dialog with a top-right close (X), a connection
//! status badge, and, when connected, sections for Firmware (version + update
//! status), Storage (disk icon, total/used, fullness bar), and Health (status +
//! diagnostics flags), read live over the vendor protocol.
//!
//! The view reads only `State.devices` / `State.devices_open` /
//! `State.firmware_update`; the USB transport and checks live in `crate::devices`.
#![forbid(unsafe_code)]

use rune::{Align, Cursor, El, Icon, ScrollSpec, col, el, icon, row, text};

use crate::State;
use crate::devices::{
    ConnectedDevice, DeviceTab, DiffState, FirmwareCheck, FirmwareUpdate, FlashProgress,
    FlashState, FormatState, ImportDiff, ImportProgress, ImportState, ImportSummary,
};
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::{dialog, icons};

/// The device manager overlay: `None` unless the dialog is open.
pub(crate) fn overlay(s: &State, p: &Palette) -> Option<El> {
    if !s.devices_open {
        return None;
    }
    let connected = s.devices.connected();
    let title = match connected {
        Some(c) => c.kind.name.to_owned(),
        None => t!("device.title").to_string(),
    };
    let header = row()
        .w_full()
        .center_y()
        .gap(space::MD)
        .child(
            col()
                .grow(1.0)
                .gap(space::XXS)
                .child(text(title).font(type_::HEADING).color(p.fg).wrap())
                .child(status_badge(connected.is_some(), p)),
        )
        .child(close_x(p));
    let body = match connected {
        Some(c) => {
            col()
                .gap(space::LG)
                .child(tab_bar(s.devices_tab, p))
                .child(match s.devices_tab {
                    DeviceTab::Info => info_body(c, &s.firmware_update, p),
                    DeviceTab::Manage => manage_body(c, s, p),
                })
        }
        None => disconnected_body(p),
    };
    let panel = dialog::card("device", dialog::W_XL, p)
        .child(header)
        .child(body);
    Some(dialog::scrim("device", panel, |s: &mut State| {
        crate::devices::close_device_dialog(s);
    }))
}

/// A small status badge: a colored dot plus a Connected / Not connected label.
fn status_badge(connected: bool, p: &Palette) -> El {
    let (dot, label) = if connected {
        (p.online, t!("device.connected").to_string())
    } else {
        (p.text_secondary, t!("device.disconnected").to_string())
    };
    badge(dot, label, p)
}

/// The top-right close button.
fn close_x(p: &Palette) -> El {
    el().key("device-close-x")
        .role("button")
        .label(t!("device.close").to_string())
        .focusable(true)
        .padding(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .on_press(|s: &mut State| crate::devices::close_device_dialog(s))
        .child(icon(&icons::CLOSE, 16.0).color(p.text_secondary))
}

/// The empty state: a prompt to plug a device in.
fn disconnected_body(p: &Palette) -> El {
    col()
        .gap(space::XS)
        .child(
            text(t!("device.empty").to_string())
                .font(type_::BODY)
                .color(p.fg)
                .wrap(),
        )
        .child(
            text(t!("device.emptyHint").to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        )
}

/// The Info / Manage tab bar (connected state only).
fn tab_bar(active: DeviceTab, p: &Palette) -> El {
    row()
        .gap(space::LG)
        .child(tab(
            "Info",
            active == DeviceTab::Info,
            p,
            |s: &mut State| {
                s.devices_tab = DeviceTab::Info;
            },
        ))
        .child(tab(
            "Manage",
            active == DeviceTab::Manage,
            p,
            |s: &mut State| {
                s.devices_tab = DeviceTab::Manage;
            },
        ))
}

/// One tab: a filled pill when active, a faint hover tint when not, matching the
/// Settings category tabs (`settings::category_item`).
fn tab(label: &str, active: bool, p: &Palette, on: impl Fn(&mut State) + 'static) -> El {
    let fg = if active { p.bg } else { p.text_secondary };
    let item = el()
        .key(format!("device-tab-{label}"))
        .role("tab")
        .label(label.to_string())
        .focusable(true)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::MD)
        .cursor(Cursor::Pointer)
        .child(text(label.to_string()).font(type_::ITEM_STRONG).color(fg))
        .on_press(on);
    if active {
        item.fill(p.primary)
    } else {
        item.hover(p.fg.alpha(0.07))
    }
}

/// Info tab: identity, then Firmware / Storage / Health diagnostics (read-only), laid
/// out as a responsive grid: each section grows to share the row and wraps to the next
/// line when the dialog is too narrow to fit them side by side (a min width keeps each
/// readable), so a wide dialog uses the space and a narrow one stacks.
fn info_body(c: &ConnectedDevice, fw: &FirmwareCheck, p: &Palette) -> El {
    let cell = |child: El| col().grow(1.0).min_w(340.0).child(child);
    row()
        .gap(space::LG)
        .flex_wrap()
        .child(cell(identity_section(c, p)))
        .child(cell(firmware_section(c, fw, p)))
        .child(cell(storage_section(c, p)))
        .child(cell(health_section(c, p)))
}

/// Manage tab: firmware update, and library / DSP import.
fn manage_body(c: &ConnectedDevice, s: &State, p: &Palette) -> El {
    col()
        .gap(space::XL)
        .child(firmware_manage(
            c,
            &s.firmware_update,
            &s.flash,
            s.scan_anim,
            p,
        ))
        .child(import_manage(s, p))
        .child(format_manage(s, p))
}

/// Format SD card (#37): erase + reformat the device card as FAT32 (for a fresh or
/// corrupt card). Destructive + privileged, so it gates behind a typed confirmation and
/// runs via a UAC-elevated self-relaunch.
fn format_manage(s: &State, p: &Palette) -> El {
    let mut body = col()
        .gap(space::SM)
        .child(section_header(&icons::DISK, "Format SD card", p));
    match &s.format {
        FormatState::Idle => {
            body = body
                .child(
                    text(
                        "Erase the card and reformat it as FAT32 (for a fresh or corrupt \
                         card). This deletes everything on it."
                            .to_string(),
                    )
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .wrap(),
                )
                .child(dialog::button(
                    "device-format",
                    "Format SD card…".to_string(),
                    false,
                    true,
                    p,
                    |s: &mut State| s.format = FormatState::Arming,
                ));
        }
        FormatState::Arming => {
            let armed = s.format_confirm.text.trim().eq_ignore_ascii_case("format");
            body = body
                .child(
                    text(
                        "This ERASES everything on the device SD card and reformats it \
                         FAT32. Type FORMAT to confirm; Windows will then ask for admin."
                            .to_string(),
                    )
                    .font(type_::CAPTION)
                    .color(p.danger)
                    .wrap(),
                )
                .child(crate::views::library::search_box(
                    &s.format_confirm,
                    "device-format-confirm",
                    "Type FORMAT".to_string(),
                    p,
                    |st: &mut State| &mut st.format_confirm,
                ))
                .child(
                    row()
                        .center_y()
                        .gap(space::SM)
                        .flex_wrap()
                        .child(dialog::button(
                            "device-format-cancel",
                            "Cancel".to_string(),
                            false,
                            true,
                            p,
                            |s: &mut State| {
                                s.format = FormatState::Idle;
                                s.format_confirm = rune::TextEdit::new("");
                            },
                        ))
                        .child(dialog::button(
                            "device-format-go",
                            "Erase & format".to_string(),
                            true,
                            armed,
                            p,
                            |s: &mut State| crate::devices::format_device(s),
                        )),
                );
        }
        FormatState::Running => {
            body = body.child(dialog::progress_bar_indeterminate(
                s.scan_anim,
                "Formatting… confirm the Windows admin prompt.".to_string(),
                p,
            ));
        }
        FormatState::Succeeded => {
            body = body.child(badge(
                p.online,
                "Card reformatted as FAT32 (now empty; re-import to refill).".to_string(),
                p,
            ));
        }
        FormatState::Failed(e) => {
            body = body
                .child(text(e.clone()).font(type_::CAPTION).color(p.danger).wrap())
                .child(dialog::button(
                    "device-format",
                    "Try again".to_string(),
                    false,
                    true,
                    p,
                    |s: &mut State| s.format = FormatState::Arming,
                ));
        }
    }
    body
}

/// Firmware-update block: installed version, update status, and the Update button.
/// `anim` is the app's free-running `scan_anim` clock, driving the indeterminate
/// phases of the flash progress bar.
fn firmware_manage(
    c: &ConnectedDevice,
    fw: &FirmwareCheck,
    flash: &FlashState,
    anim: f32,
    p: &Palette,
) -> El {
    col()
        .gap(space::SM)
        .child(section_header(&icons::CPU, "Firmware update", p))
        .child(info_row("Installed".to_string(), firmware_version(c), p))
        .child(firmware_update_status(fw, p))
        .child(firmware_action(fw, flash, anim, p))
}

/// Library / DSP import (Phase 4): copy selected albums onto the device, bake the
/// firmware-read catalog + cover art, and optionally write playlists and the player's
/// EQ/DSP profiles. A search box, capacity meter, sync preview, and mirror toggle round
/// out the controls.
fn import_manage(s: &State, p: &Palette) -> El {
    let mut body = col()
        .gap(space::SM)
        .child(section_header(&icons::DISK, "Library & DSP", p))
        .child(
            text(
                "Import albums from your library onto this device. Album art is downscaled \
                 and greyscaled for the e-ink display as it copies."
                    .to_string(),
            )
            .font(type_::CAPTION)
            .color(p.text_secondary)
            .wrap(),
        );

    if let Some(status) = import_status(s, p) {
        body = body.child(status);
    }
    // While an import runs, the live status above is the whole UI.
    if matches!(s.import, ImportState::Running(_)) {
        return body;
    }

    let albums = crate::devices::import_albums(s);
    if albums.is_empty() {
        return body.child(
            text("Your library is empty; add music sources in Settings first.".to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        );
    }
    let total = albums.len();
    let chosen = s.import_selection.len();
    let query = s.import_search.text.to_lowercase();

    // Axis switch (Albums / Artists) + the shared search box. The selection underneath
    // is always album-keyed; the Artists axis just toggles an artist's albums as a group.
    body = body
        .child(axis_switch(s.import_axis, p))
        .child(crate::views::library::search_box(
            &s.import_search,
            "device-import-search",
            "Search albums or artists".to_string(),
            p,
            |st: &mut State| &mut st.import_search,
        ));

    // Build the visible rows and the key set the select-all toggle acts on, per axis.
    let (visible_keys, list) = match s.import_axis {
        crate::devices::ImportAxis::Albums => {
            let visible: Vec<&crate::devices::ImportAlbum> = albums
                .iter()
                .filter(|a| {
                    query.is_empty()
                        || a.title.to_lowercase().contains(&query)
                        || a.artist.to_lowercase().contains(&query)
                })
                .collect();
            let keys: Vec<u32> = visible.iter().map(|a| a.key).collect();
            let mut list = checklist_col("device-import-albums");
            if visible.is_empty() {
                list = list.child(no_match_line("albums", &s.import_search.text, p));
            } else {
                for a in &visible {
                    list = list.child(album_row(a, s.import_selection.contains(&a.key), p));
                }
            }
            (keys, list)
        }
        crate::devices::ImportAxis::Artists => {
            let artists = crate::devices::import_artists(s);
            let visible: Vec<&crate::devices::ImportArtist> = artists
                .iter()
                .filter(|ar| query.is_empty() || ar.name.to_lowercase().contains(&query))
                .collect();
            // The select-all set is the union of every visible artist's album keys.
            let keys: Vec<u32> = visible
                .iter()
                .flat_map(|ar| ar.album_keys.iter().copied())
                .collect();
            let mut list = checklist_col("device-import-artists");
            if visible.is_empty() {
                list = list.child(no_match_line("artists", &s.import_search.text, p));
            } else {
                for (i, ar) in visible.iter().enumerate() {
                    let state = crate::devices::import_selection_state(s, &ar.album_keys);
                    list = list.child(artist_row(i, ar, state, p));
                }
            }
            (keys, list)
        }
    };
    let all_visible_selected =
        !visible_keys.is_empty() && visible_keys.iter().all(|k| s.import_selection.contains(k));

    // Header: select-all / clear (over what's visible), the album count, and Import.
    body = body.child(
        row()
            .center_y()
            .gap(space::MD)
            .flex_wrap()
            .child(select_all_toggle(visible_keys, all_visible_selected, p))
            .child(
                text(format!("{chosen} of {total} albums selected"))
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .grow(1.0),
            )
            .child(import_selected_button(chosen, p)),
    );

    if let Some(meter) = capacity_meter(s, p) {
        body = body.child(meter);
    }
    body = body.child(sync_preview(&s.import_diff, p));

    body.child(list)
        .child(playlists_toggle(s.import_playlists, p))
        .child(mirror_toggle(s.import_mirror, p))
        .child(dsp_toggle(s.import_dsp, p))
}

/// The "copy EQ/DSP profiles" checkbox: when on, a device import also writes the
/// player's audio profiles to the device as the shared `soul-audio-dsp` portable JSON
/// the firmware reads, so the device reproduces the same sound. Off by default.
fn dsp_toggle(on: bool, p: &Palette) -> El {
    let checkbox = el()
        .w(16.0)
        .h(16.0)
        .radius(radius::XS)
        .border(1.0, if on { p.primary } else { p.border })
        .fill(if on { p.primary } else { p.card });
    row()
        .key("device-import-dsp")
        .role("checkbox")
        .label("Also copy EQ profiles".to_string())
        .focusable(true)
        .center_y()
        .gap(space::SM)
        .px(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(0.06))
        .on_press(|s: &mut State| crate::devices::toggle_import_dsp(s))
        .child(checkbox)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text("Also copy EQ/DSP profiles".to_string())
                        .font(type_::ITEM)
                        .color(p.fg),
                )
                .child(
                    text(
                        "Writes your audio profiles to the device so it sounds the same."
                            .to_string(),
                    )
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .wrap(),
                ),
        )
}

/// The "mirror" checkbox: when on, an import also removes files it previously placed on
/// the device (per the import manifest) that are no longer selected, so the device
/// matches the selection. Destructive but scoped to the importer's own files; the label
/// is a danger caption, and the sync preview shows how many it would remove.
fn mirror_toggle(on: bool, p: &Palette) -> El {
    let checkbox = el()
        .w(16.0)
        .h(16.0)
        .radius(radius::XS)
        .border(1.0, if on { p.danger } else { p.border })
        .fill(if on { p.danger } else { p.card });
    row()
        .key("device-import-mirror")
        .role("checkbox")
        .label("Mirror: remove deselected".to_string())
        .focusable(true)
        .center_y()
        .gap(space::SM)
        .px(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(0.06))
        .on_press(|s: &mut State| crate::devices::toggle_import_mirror(s))
        .child(checkbox)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text("Mirror (remove deselected)".to_string())
                        .font(type_::ITEM)
                        .color(p.fg),
                )
                .child(
                    text(
                        "Deletes files this importer put on the device that you have \
                         since deselected. Never touches your own files. Run Check device \
                         to preview."
                            .to_string(),
                    )
                    .font(type_::CAPTION)
                    .color(if on { p.danger } else { p.text_secondary })
                    .wrap(),
                ),
        )
}

/// The "also copy playlists" checkbox: when on, a device import additionally writes the
/// user's playlists as root-level `.m3u8` files (entries filtered to what landed on the
/// device). A plain opt-in; off by default.
fn playlists_toggle(on: bool, p: &Palette) -> El {
    let checkbox = el()
        .w(16.0)
        .h(16.0)
        .radius(radius::XS)
        .border(1.0, if on { p.primary } else { p.border })
        .fill(if on { p.primary } else { p.card });
    row()
        .key("device-import-playlists")
        .role("checkbox")
        .label("Also copy playlists".to_string())
        .focusable(true)
        .center_y()
        .gap(space::SM)
        .px(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(0.06))
        .on_press(|s: &mut State| crate::devices::toggle_import_playlists(s))
        .child(checkbox)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text("Also copy playlists".to_string())
                        .font(type_::ITEM)
                        .color(p.fg),
                )
                .child(
                    text("Writes your playlists as .m3u8 on the device.".to_string())
                        .font(type_::CAPTION)
                        .color(p.text_secondary),
                ),
        )
}

/// The device sync preview: a "Check device" button plus a line showing how much of the
/// selection is new versus already on the device. Non-destructive (it only stats the
/// device); it answers "what will actually copy?" before the user commits, and the
/// resumable import then skips what is already there.
fn sync_preview(diff: &DiffState, p: &Palette) -> El {
    let checking = matches!(diff, DiffState::Checking);
    let status = match diff {
        DiffState::Idle => {
            text("Check what is already on the device before importing.".to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary)
        }
        DiffState::Checking => text("Checking device…".to_string())
            .font(type_::CAPTION)
            .color(p.text_secondary),
        DiffState::Ready(d) => sync_result_line(d, p),
        DiffState::Failed(e) => text(e.clone()).font(type_::CAPTION).color(p.danger),
    };
    row()
        .center_y()
        .gap(space::MD)
        .flex_wrap()
        .child(dialog::button(
            "device-import-diff",
            if checking {
                "Checking…".to_string()
            } else {
                "Check device".to_string()
            },
            false,
            !checking,
            p,
            |s: &mut State| crate::devices::compute_import_diff(s),
        ))
        .child(status.grow(1.0).wrap())
}

/// The computed sync line: "N new (~bytes), M already on device", so the user sees how
/// much the import will actually transfer versus skip.
fn sync_result_line(d: &ImportDiff, p: &Palette) -> El {
    let mut msg = if d.new_files == 0 {
        format!(
            "All {} files already on the device; nothing to copy",
            d.present_files
        )
    } else {
        format!(
            "{} new (~{}), {} already on the device",
            d.new_files,
            format_bytes(d.new_bytes),
            d.present_files
        )
    };
    if d.extra_files > 0 {
        msg.push_str(&format!(
            "; mirror would remove {} (~{})",
            d.extra_files,
            format_bytes(d.extra_bytes)
        ));
    }
    let color = if d.new_files == 0 {
        p.online
    } else {
        p.text_secondary
    };
    text(msg)
        .key("device-import-diff-result")
        .font(type_::CAPTION)
        .color(color)
}

/// A scrollable, height-capped checklist column (album or artist rows), so the dialog
/// stays a reasonable size no matter how large the library is.
fn checklist_col(key: &str) -> El {
    col()
        .key(key.to_string())
        .gap(space::XXS)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .max_h(260.0)
        .min_h(0.0)
}

/// The empty-filter line shown when a search matches no rows on the current axis.
fn no_match_line(axis_noun: &str, query: &str, p: &Palette) -> El {
    text(format!("No {axis_noun} match \"{query}\""))
        .font(type_::CAPTION)
        .color(p.text_secondary)
}

/// The Albums / Artists axis switch: two pills choosing how the import checklist groups
/// the library. The selection stays album-keyed either way.
fn axis_switch(active: crate::devices::ImportAxis, p: &Palette) -> El {
    use crate::devices::ImportAxis;
    row()
        .gap(space::XS)
        .child(axis_pill(
            "device-import-axis-albums",
            "Albums",
            active == ImportAxis::Albums,
            p,
            |s: &mut State| s.import_axis = ImportAxis::Albums,
        ))
        .child(axis_pill(
            "device-import-axis-artists",
            "Artists",
            active == ImportAxis::Artists,
            p,
            |s: &mut State| s.import_axis = ImportAxis::Artists,
        ))
}

/// One axis-switch pill: filled when active, a faint hover tint when not.
fn axis_pill(
    key: &str,
    label: &str,
    active: bool,
    p: &Palette,
    on: impl Fn(&mut State) + 'static,
) -> El {
    let fg = if active { p.bg } else { p.text_secondary };
    let item = el()
        .key(key.to_string())
        .role("tab")
        .label(label.to_string())
        .focusable(true)
        .px(space::MD)
        .py(space::XS)
        .radius(radius::MD)
        .cursor(Cursor::Pointer)
        .child(text(label.to_string()).font(type_::CAPTION).color(fg))
        .on_press(on);
    if active {
        item.fill(p.primary)
    } else {
        item.hover(p.fg.alpha(0.07))
    }
}

/// One artist checklist row: a tri-state box (none / some / all of the artist's albums
/// selected), the artist name, and album + track counts. Pressing it selects all the
/// artist's albums, or clears them when all are already selected.
fn artist_row(
    idx: usize,
    ar: &crate::devices::ImportArtist,
    state: crate::devices::SelectionState,
    p: &Palette,
) -> El {
    use crate::devices::SelectionState;
    let keys = ar.album_keys.clone();
    let select = !matches!(state, SelectionState::All);
    let (border, fill) = match state {
        SelectionState::None => (p.border, p.card),
        SelectionState::Some => (p.primary, p.muted),
        SelectionState::All => (p.primary, p.primary),
    };
    let checkbox = el()
        .w(16.0)
        .h(16.0)
        .radius(radius::XS)
        .border(1.0, border)
        .fill(fill);
    row()
        .key(format!("device-artist-{idx}"))
        .role("checkbox")
        .label(ar.name.clone())
        .focusable(true)
        .center_y()
        .gap(space::SM)
        .px(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(0.06))
        .on_press(move |s: &mut State| crate::devices::set_import_albums(s, &keys, select))
        .child(checkbox)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(text(ar.name.clone()).font(type_::ITEM).color(p.fg)),
        )
        .child(
            text(format!("{} albums · {} tracks", ar.albums, ar.tracks))
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
}

/// One album checklist row: a check box, the album title over its artist, and the
/// track count. Pressing the row toggles the album in the import selection.
fn album_row(a: &crate::devices::ImportAlbum, checked: bool, p: &Palette) -> El {
    let key = a.key;
    let checkbox = el()
        .w(16.0)
        .h(16.0)
        .radius(radius::XS)
        .border(1.0, if checked { p.primary } else { p.border })
        .fill(if checked { p.primary } else { p.card });
    row()
        .key(format!("device-album-{key}"))
        .role("checkbox")
        .label(format!("{} by {}", a.title, a.artist))
        .focusable(true)
        .center_y()
        .gap(space::SM)
        .px(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(0.06))
        .on_press(move |s: &mut State| crate::devices::toggle_import_album(s, key))
        .child(checkbox)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(text(a.title.clone()).font(type_::ITEM).color(p.fg))
                .child(
                    text(a.artist.clone())
                        .font(type_::CAPTION)
                        .color(p.text_secondary),
                ),
        )
        .child(
            text(format!("{} tracks", a.tracks))
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
}

/// The select-all / clear toggle, operating on the currently-visible (filtered) albums
/// so it respects an active search. Disabled when nothing is visible.
fn select_all_toggle(visible_keys: Vec<u32>, all_selected: bool, p: &Palette) -> El {
    let label = if all_selected { "Clear" } else { "Select all" };
    dialog::button(
        "device-import-all",
        label.to_string(),
        false,
        !visible_keys.is_empty(),
        p,
        move |s: &mut State| crate::devices::set_import_albums(s, &visible_keys, !all_selected),
    )
}

/// A capacity line + bar: the selection's estimated size against the device's free
/// space. `None` when nothing is selected or the device reported no free figure.
fn capacity_meter(s: &State, p: &Palette) -> Option<El> {
    if s.import_selection.is_empty() {
        return None;
    }
    let est = crate::devices::import_estimated_bytes(s);
    let free = s
        .devices
        .connected()
        .and_then(|d| d.report.storage)
        .and_then(|st| st.free())?;
    let fits = est <= free;
    let frac = if free > 0 {
        (est as f32 / free as f32).min(1.0)
    } else {
        1.0
    };
    let label = if fits {
        format!(
            "~{} selected, {} free",
            format_bytes(est),
            format_bytes(free)
        )
    } else {
        format!(
            "~{} selected, {} free (may not fit)",
            format_bytes(est),
            format_bytes(free)
        )
    };
    Some(
        col()
            .gap(space::XXS)
            .child(text(label).font(type_::CAPTION).color(if fits {
                p.text_secondary
            } else {
                p.danger
            }))
            .child(fullness_bar(frac, p)),
    )
}

/// The button that imports the checked albums; disabled until at least one is checked.
fn import_selected_button(chosen: usize, p: &Palette) -> El {
    let label = if chosen == 0 {
        "Import".to_string()
    } else if chosen == 1 {
        "Import 1 album".to_string()
    } else {
        format!("Import {chosen} albums")
    };
    dialog::button(
        "device-import-lib",
        label,
        true,
        chosen > 0,
        p,
        |s: &mut State| crate::devices::import_library(s),
    )
}

/// The live import status under the description, or `None` when idle: an indeterminate
/// bar while scanning, a byte-accurate determinate bar while copying, and a summary
/// line (or error) when done.
fn import_status(s: &State, p: &Palette) -> Option<El> {
    match &s.import {
        ImportState::Idle => None,
        ImportState::Running(ImportProgress::Scanning) => Some(
            dialog::progress_bar_indeterminate(s.scan_anim, "Scanning library…".to_string(), p)
                .key("device-import-progress"),
        ),
        ImportState::Running(ImportProgress::Copying {
            done_files,
            total_files,
            done_bytes,
            total_bytes,
        }) => {
            let frac = if *total_bytes > 0 {
                *done_bytes as f32 / *total_bytes as f32
            } else {
                0.0
            };
            let label = format!(
                "Copying {done_files} / {total_files} files · {} / {}",
                format_bytes(*done_bytes),
                format_bytes(*total_bytes),
            );
            Some(dialog::progress_bar(frac, label, p).key("device-import-progress"))
        }
        ImportState::Running(ImportProgress::Done(sum)) | ImportState::Succeeded(sum) => {
            Some(import_done_line(sum, p))
        }
        ImportState::Failed(e) => Some(text(e.clone()).font(type_::CAPTION).color(p.danger).wrap()),
    }
}

/// The post-import summary line: files + covers written, and how many were already on
/// the device (a resumed or repeat import), so a re-run reads as "nothing to do" rather
/// than looking like it copied zero by mistake.
fn import_done_line(sum: &ImportSummary, p: &Palette) -> El {
    let mut msg = format!(
        "Imported {} files ({} covers) to the device",
        sum.files, sum.covers
    );
    if sum.skipped > 0 {
        msg.push_str(&format!(", {} already present", sum.skipped));
    }
    if sum.playlists > 0 {
        msg.push_str(&format!(", {} playlists", sum.playlists));
    }
    if sum.removed > 0 {
        msg.push_str(&format!(", {} removed", sum.removed));
    }
    if sum.indexed {
        msg.push_str(", indexed");
    }
    if sum.dsp {
        msg.push_str(", EQ profiles");
    }
    text(msg).font(type_::CAPTION).color(p.online).wrap()
}

/// Manufacturer and serial, as plain identity rows (no section header).
fn identity_section(c: &ConnectedDevice, p: &Palette) -> El {
    let mut rows = col().gap(space::SM);
    if let Some(manufacturer) = &c.info.manufacturer {
        rows = rows.child(info_row(
            t!("device.manufacturer").to_string(),
            manufacturer.clone(),
            p,
        ));
    }
    if let Some(serial) = &c.info.serial {
        rows = rows.child(info_row(t!("device.serial").to_string(), serial.clone(), p));
    }
    rows
}

/// Firmware section (Info tab): a CPU-icon header, the version, and the update status.
fn firmware_section(c: &ConnectedDevice, fw: &FirmwareCheck, p: &Palette) -> El {
    col()
        .gap(space::SM)
        .child(section_header(&icons::CPU, "Firmware", p))
        .child(info_row(
            t!("device.firmware").to_string(),
            firmware_version(c),
            p,
        ))
        .child(firmware_update_status(fw, p))
}

/// The firmware-update action (Manage tab): a prominent Update button, live progress,
/// or the result. The image source is `SOUL_AUDIO_PLAYER_FIRMWARE_IMAGE` (see
/// `crate::devices::flash_firmware`); the shipped flow downloads the GitHub release asset.
fn firmware_action(fw: &FirmwareCheck, flash: &FlashState, anim: f32, p: &Palette) -> El {
    match flash {
        FlashState::Flashing(progress) => flash_progress(progress, anim, p),
        FlashState::Succeeded => {
            badge(p.online, "Update complete, device rebooting".to_string(), p)
        }
        FlashState::Failed(msg) => {
            let mut c = col().gap(space::SM).child(
                text(msg.clone())
                    .font(type_::CAPTION)
                    .color(p.danger)
                    .wrap(),
            );
            if let Some((_version, url)) = available_url(fw) {
                c = c.child(row().child(update_button("Retry update".to_string(), url, p)));
            }
            c
        }
        // Idle: offer the update only when the check found a newer release WITH an
        // installable image. Up-to-date / no-release / still-checking is conveyed by
        // `firmware_update_status`, so there is no button then.
        FlashState::Idle => match available_url(fw) {
            Some((version, url)) => {
                row().child(update_button(format!("Update to {version}"), url, p))
            }
            None => col(),
        },
    }
}

/// `(version, asset_url)` when the update check found a newer release that ships an
/// installable firmware image; `None` otherwise (up to date, no release, still checking,
/// or a release with no `.bin` asset).
fn available_url(fw: &FirmwareCheck) -> Option<(String, String)> {
    match fw {
        FirmwareCheck::Done(FirmwareUpdate::Available {
            version,
            asset_url: Some(url),
            ..
        }) => Some((version.clone(), url.clone())),
        _ => None,
    }
}

/// The Update button: downloads the release's firmware image and flashes it over DFU.
fn update_button(label: String, url: String, p: &Palette) -> El {
    dialog::button(
        "device-flash",
        label,
        true,
        true,
        p,
        move |s: &mut State| {
            crate::devices::flash_firmware(s, url.clone());
        },
    )
}

/// The full flash progress UI: a four-step indicator (Download, Reboot, Flash, Finish)
/// over a progress bar that is determinate where a byte count exists (downloading the
/// release, writing the image) and an animated indeterminate sweep for the phases with
/// no measurable ETA (rebooting into the updater, waiting for re-enumeration, applying
/// the A/B swap). A caution line reminds the user not to unplug mid-update.
fn flash_progress(progress: &FlashProgress, anim: f32, p: &Palette) -> El {
    let det = |done: u64, total: u64, label: String| {
        if total > 0 {
            dialog::progress_bar(done as f32 / total as f32, label, p)
        } else {
            dialog::progress_bar_indeterminate(anim, label, p)
        }
    };
    let (step, bar) = match progress {
        FlashProgress::Fetching { done, total } => (
            0,
            det(
                *done,
                *total,
                format!(
                    "Downloading firmware… {} / {}",
                    format_bytes(*done),
                    format_bytes(*total)
                ),
            ),
        ),
        FlashProgress::Detaching => (
            1,
            dialog::progress_bar_indeterminate(anim, "Rebooting into updater…".to_string(), p),
        ),
        FlashProgress::WaitingForDfu => (
            1,
            dialog::progress_bar_indeterminate(anim, "Waiting for device…".to_string(), p),
        ),
        FlashProgress::Downloading { done, total } => (
            2,
            det(
                *done as u64,
                *total as u64,
                format!(
                    "Writing image… {} / {}",
                    format_bytes(*done as u64),
                    format_bytes(*total as u64)
                ),
            ),
        ),
        FlashProgress::Finishing => (
            3,
            dialog::progress_bar_indeterminate(
                anim,
                "Applying update, device rebooting…".to_string(),
                p,
            ),
        ),
    };
    col()
        .key("device-flash-progress")
        .gap(space::SM)
        .child(flash_steps(step, p))
        .child(bar)
        .child(
            text("Keep the device connected until this finishes.".to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        )
}

/// The four-step flash indicator: a labelled dot per phase, coloured done / active /
/// pending, so the user can see where a multi-minute update is in its sequence.
fn flash_steps(active: usize, p: &Palette) -> El {
    const LABELS: [&str; 4] = ["Download", "Reboot", "Flash", "Finish"];
    let mut r = row().center_y().gap(space::MD).flex_wrap();
    for (i, label) in LABELS.iter().enumerate() {
        let (dot, fg) = if i < active {
            (p.online, p.text_secondary)
        } else if i == active {
            (p.primary, p.fg)
        } else {
            (p.border, p.text_secondary)
        };
        r = r.child(
            row()
                .center_y()
                .gap(space::XS)
                .child(el().size(8.0, 8.0).radius(radius::XS).fill(dot))
                .child(text((*label).to_string()).font(type_::CAPTION).color(fg)),
        );
    }
    r
}

/// Storage section: a disk-icon header, then total / used with a fullness bar, or
/// "No SD card" / "unknown".
fn storage_section(c: &ConnectedDevice, p: &Palette) -> El {
    let section = col()
        .gap(space::SM)
        .child(section_header(&icons::DISK, "Storage", p));
    match &c.report.storage {
        None => section.child(info_row("SD card".to_string(), "unknown".to_string(), p)),
        Some(s) if !s.present => {
            section.child(info_row("SD card".to_string(), "No SD card".to_string(), p))
        }
        Some(s) => {
            let section = section.child(info_row(
                "Total".to_string(),
                format_bytes(s.total_bytes),
                p,
            ));
            match s.used() {
                Some(used) if s.total_bytes > 0 => {
                    let frac = (used as f64 / s.total_bytes as f64).clamp(0.0, 1.0) as f32;
                    let pct = (frac * 100.0).round() as u32;
                    section
                        .child(info_row(
                            "Used".to_string(),
                            format!("{} ({pct}%)", format_bytes(used)),
                            p,
                        ))
                        .child(fullness_bar(frac, p))
                }
                _ => section.child(info_row("Used".to_string(), "unknown".to_string(), p)),
            }
        }
    }
}

/// Health section: an activity-icon header, an overall status badge, and the
/// diagnostics flags (when the device reported any).
fn health_section(c: &ConnectedDevice, p: &Palette) -> El {
    let mut section = col()
        .gap(space::SM)
        .child(section_header(&icons::ACTIVITY, "Health", p))
        .child(health_badge(c, p));
    if let Some(line) = diagnostics_line(c) {
        section = section.child(
            text(line)
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        );
    }
    section
}

/// A section header: a small glyph plus a muted section title.
fn section_header(glyph: &'static Icon, title: &str, p: &Palette) -> El {
    row()
        .center_y()
        .gap(space::XS)
        .child(icon(glyph, 14.0).color(p.text_secondary))
        .child(
            text(title.to_string())
                .font(type_::SECTION)
                .color(p.text_secondary),
        )
}

/// A colored-dot + label badge (connection status, firmware update, health).
fn badge(dot: rune::Color, label: String, p: &Palette) -> El {
    row()
        .center_y()
        .gap(space::XS)
        .child(el().size(8.0, 8.0).radius(radius::XS).fill(dot))
        .child(text(label).font(type_::CAPTION).color(p.text_secondary))
}

/// The firmware-update status badge from the background check.
fn firmware_update_status(fw: &FirmwareCheck, p: &Palette) -> El {
    let (dot, label) = match fw {
        FirmwareCheck::Idle => (p.text_secondary, "update status unknown".to_string()),
        FirmwareCheck::Checking => (p.text_secondary, "checking for updates".to_string()),
        FirmwareCheck::Done(FirmwareUpdate::UpToDate) => (p.online, "up to date".to_string()),
        FirmwareCheck::Done(FirmwareUpdate::Available { version, .. }) => {
            (p.primary, format!("update available: {version}"))
        }
        FirmwareCheck::Done(FirmwareUpdate::Unknown) => {
            (p.text_secondary, "latest version unknown".to_string())
        }
    };
    badge(dot, label, p)
}

/// The overall health status badge, derived from the device's diagnostics flags.
fn health_badge(c: &ConnectedDevice, p: &Palette) -> El {
    let (dot, label) = match &c.report.status {
        Some(s) if s.filesystem_error => (p.danger, "Filesystem error"),
        Some(s) if s.sd_present && s.sd_mounted => (p.online, "Healthy"),
        Some(s) if !s.sd_present => (p.warning, "No storage"),
        Some(_) => (p.text_secondary, "OK"),
        None => (p.text_secondary, "unknown"),
    };
    badge(dot, label.to_string(), p)
}

/// One labelled identity row: a muted caption on the left, the value right-aligned.
fn info_row(label: String, value: String, p: &Palette) -> El {
    row()
        .w_full()
        .center_y()
        .gap(space::MD)
        .child(text(label).font(type_::CAPTION).color(p.text_secondary))
        .child(
            text(value)
                .font(type_::BODY)
                .color(p.fg)
                .grow(1.0)
                .align(Align::End),
        )
}

/// The firmware version: the full `major.minor.patch` (+ git short hash, + a
/// `.dirty` marker) read over the vendor protocol, or, when the device did not
/// answer, the coarse `bcdDevice` from the USB descriptor as a fallback.
fn firmware_version(c: &ConnectedDevice) -> String {
    if let Some(i) = &c.report.info {
        let mut s = format!("{}.{}.{}", i.fw_major, i.fw_minor, i.fw_patch);
        if let Some(git) = i.git_short_str().filter(|g| !g.is_empty()) {
            s.push_str("+g");
            s.push_str(git);
        }
        if i.fw_dirty {
            s.push_str(".dirty");
        }
        s
    } else {
        format!("{}.{}", c.info.bcd_device >> 8, c.info.bcd_device & 0xff)
    }
}

/// A horizontal fullness bar: `frac` of the width filled with the accent, the
/// remainder muted.
fn fullness_bar(frac: f32, p: &Palette) -> El {
    let frac = frac.clamp(0.0, 1.0);
    row()
        .w_full()
        .h(6.0)
        .radius(radius::XS)
        .fill(p.muted)
        .child(el().grow(frac).radius(radius::XS).fill(p.primary))
        .child(el().grow(1.0 - frac))
}

/// A compact diagnostics line from the device's status flags, or `None` when the
/// device did not report any. Dev-only surface, so the labels are plain text.
fn diagnostics_line(c: &ConnectedDevice) -> Option<String> {
    let s = c.report.status.as_ref()?;
    let mut parts: Vec<&str> = Vec::new();
    if s.sd_mounted {
        parts.push("SD mounted");
    }
    if s.usb_mass_storage_active {
        parts.push("USB drive active");
    }
    if s.filesystem_error {
        parts.push("filesystem error");
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(", "))
    }
}

/// Human-readable byte count for the dev diagnostics panel (decimal units).
fn format_bytes(n: u64) -> String {
    const GB: u64 = 1_000_000_000;
    const MB: u64 = 1_000_000;
    if n >= GB {
        format!("{:.1} GB", n as f64 / GB as f64)
    } else if n >= MB {
        format!("{:.1} MB", n as f64 / MB as f64)
    } else {
        format!("{n} B")
    }
}
