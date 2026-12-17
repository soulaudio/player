//! The dev-only hardware device manager dialog (opened by the Device button next
//! to the Settings gear). A scrim dialog with a top-right close (X), a connection
//! status badge, and, when connected, sections for Firmware (version + update
//! status), Storage (disk icon, total/used, fullness bar), and Health (status +
//! diagnostics flags), read live over the vendor protocol.
//!
//! The view reads only `State.devices` / `State.devices_open` /
//! `State.firmware_update`; the USB transport and checks live in `crate::devices`.
#![forbid(unsafe_code)]

use rune::{Align, Cursor, El, Icon, col, el, icon, row, text};

use crate::State;
use crate::devices::{ConnectedDevice, FirmwareCheck, FirmwareUpdate};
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
        Some(c) => connected_body(c, &s.firmware_update, p),
        None => disconnected_body(p),
    };
    let panel = dialog::card("device", dialog::W_MD, p)
        .child(header)
        .child(body);
    Some(dialog::scrim("device", panel, |s: &mut State| {
        s.devices_open = false;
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
        .on_press(|s: &mut State| s.devices_open = false)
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

/// The connected state: identity, then Firmware / Storage / Health sections.
fn connected_body(c: &ConnectedDevice, fw: &FirmwareCheck, p: &Palette) -> El {
    col()
        .gap(space::MD)
        .child(identity_section(c, p))
        .child(firmware_section(c, fw, p))
        .child(storage_section(c, p))
        .child(health_section(c, p))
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

/// Firmware section: a CPU-icon header, the version, and the update status.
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
        .child(el().size(8.0, 8.0).radius(4.0).fill(dot))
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
