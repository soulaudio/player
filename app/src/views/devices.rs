//! The dev-only hardware device manager dialog (opened by the Device button next
//! to the Settings gear). A standard scrim dialog: when a recognised Soul Audio
//! device is connected it shows the device's identity, otherwise it prompts the
//! user to connect one. Diagnostics, firmware update, and import are later phases.
//!
//! The view reads only `State.devices` / `State.devices_open`; the USB transport
//! and state live in `crate::devices`.
#![forbid(unsafe_code)]

use rune::{Align, El, col, row, text};

use crate::State;
use crate::devices::ConnectedDevice;
use crate::theme::Palette;
use crate::ui::{space, type_};
use crate::views::dialog;

/// The device manager overlay: `None` unless the dialog is open. A scrim dialog
/// dismissed by its Close button, an outside press, or Escape.
pub(crate) fn overlay(s: &State, p: &Palette) -> Option<El> {
    if !s.devices_open {
        return None;
    }
    let connected = s.devices.connected();
    let title = match connected {
        // The product name is a brand string from the registry, not a localized key.
        Some(c) => c.kind.name.to_owned(),
        None => t!("device.title").to_string(),
    };
    let subtitle = connected.map(|_| t!("device.connected").to_string());
    let body = match connected {
        Some(c) => connected_body(c, p),
        None => disconnected_body(p),
    };
    let panel = dialog::card("device", dialog::W_MD, p)
        .child(dialog::heading(title, subtitle, p))
        .child(body)
        .child(dialog::footer(vec![dialog::button(
            "device-close",
            t!("device.close").to_string(),
            false,
            true,
            p,
            |s: &mut State| s.devices_open = false,
        )]));
    Some(dialog::scrim("device", panel, |s: &mut State| {
        s.devices_open = false;
    }))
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

/// The connected state: identity, firmware version, storage, and diagnostics
/// read live from the device over the vendor protocol (falling back to the USB
/// descriptor when the device did not answer).
fn connected_body(c: &ConnectedDevice, p: &Palette) -> El {
    let mut ident = col().gap(space::SM);
    if let Some(manufacturer) = &c.info.manufacturer {
        ident = ident.child(info_row(
            t!("device.manufacturer").to_string(),
            manufacturer.clone(),
            p,
        ));
    }
    if let Some(serial) = &c.info.serial {
        ident = ident.child(info_row(t!("device.serial").to_string(), serial.clone(), p));
    }
    ident = ident.child(info_row(
        t!("device.firmware").to_string(),
        firmware_version(c),
        p,
    ));

    let mut body = col()
        .gap(space::MD)
        .child(ident)
        .child(storage_section(c, p));
    if let Some(line) = diagnostics_line(c) {
        body = body.child(
            text(line)
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        );
    }
    body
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

/// The Storage section: total and used (or "No SD card", or "unknown" when the
/// device did not report free space / did not answer). Plain labels: this is a
/// dev-only diagnostics surface, not a shipped view.
fn storage_section(c: &ConnectedDevice, p: &Palette) -> El {
    let section = col()
        .gap(space::SM)
        .child(text("Storage").font(type_::SECTION).color(p.text_secondary));
    match &c.report.storage {
        None => section.child(info_row("SD card".to_string(), "unknown".to_string(), p)),
        Some(s) if !s.present => {
            section.child(info_row("SD card".to_string(), "No SD card".to_string(), p))
        }
        Some(s) => {
            let used = match s.used() {
                Some(used) => format_bytes(used),
                None => "unknown".to_string(),
            };
            section
                .child(info_row(
                    "Total".to_string(),
                    format_bytes(s.total_bytes),
                    p,
                ))
                .child(info_row("Used".to_string(), used, p))
        }
    }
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
