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

/// The connected state: the device's identity, read from its USB descriptors.
fn connected_body(c: &ConnectedDevice, p: &Palette) -> El {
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
    rows.child(info_row(
        t!("device.firmware").to_string(),
        firmware_coarse(c.info.bcd_device),
        p,
    ))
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

/// The coarse firmware version carried in the USB `bcdDevice` descriptor field
/// (high byte major, low byte minor). Phase 2 replaces this with the full
/// semantic version read over the vendor protocol.
fn firmware_coarse(bcd: u16) -> String {
    format!("{}.{}", bcd >> 8, bcd & 0xff)
}
