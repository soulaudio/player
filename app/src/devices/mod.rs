//! The dev-only hardware device manager (the Device button next to Settings).
//!
//! This module owns the [`DevicesState`] slice of `State`, the [`DeviceKind`]
//! registry (so future hardware plugs in, see [`registry`]), and the background
//! USB hotplug watcher that feeds connect and disconnect events from the host's
//! pure-Rust transport (`soul_player_host::hardware`) into `State.devices`. The
//! dialog view lives in `crate::views::devices`.
//!
//! The whole feature is gated by [`enabled`]: debug builds, or any build with
//! `SOUL_PLAYER_DEVICE_MANAGER` set (a release end-to-end escape hatch, mirroring
//! `SOUL_PLAYER_DEMO`). In a shipped release it never watches and never renders.
#![forbid(unsafe_code)]
// Staged wiring: the `DeviceKind` capability flags (diagnostics / updatable /
// importable) are read by the Phase 2 to 4 dialog sections, not yet in Phase 1.
#![allow(dead_code)]

use rune::{AppHandle, Tx};
use soul_player_host::hardware::{self, HardwareEvent, HardwareInfo};

use crate::State;

mod registry;

pub(crate) use registry::DeviceKind;
pub(crate) use soul_player_host::firmware_update::FirmwareUpdate;

/// The firmware-update check's state for the dialog: idle until it opens, then
/// checking, then the result. Lives on `State.firmware_update`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum FirmwareCheck {
    /// Not yet checked (or reset because nothing is connected).
    #[default]
    Idle,
    /// A check is running in the background.
    Checking,
    /// The check finished with this result.
    Done(FirmwareUpdate),
}

/// Where the device manager stands: nothing recognised is connected, or a
/// recognised device is present.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum DevicesState {
    /// No recognised Soul Audio device is connected.
    #[default]
    Disconnected,
    /// A recognised device is connected.
    Connected(ConnectedDevice),
}

/// A connected, recognised device: its kind (from the registry), the cached USB
/// identity, and whatever the vendor protocol returned (version, storage,
/// diagnostics; see [`hardware::DeviceReport`]).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ConnectedDevice {
    /// Which recognised hardware this is.
    pub(crate) kind: DeviceKind,
    /// The device's cached USB identity (ids, version, strings).
    pub(crate) info: HardwareInfo,
    /// The live vendor-protocol report (version, storage, diagnostics).
    pub(crate) report: hardware::DeviceReport,
}

impl DevicesState {
    /// Fold a host hotplug event into the slice. A `Connected` for a recognised
    /// kind becomes the shown device; an unrecognised one is ignored. A
    /// `Disconnected` clears the state only when it is the device on show.
    pub(crate) fn apply(&mut self, event: HardwareEvent) {
        match event {
            HardwareEvent::Connected(info, report) => {
                if let Some(kind) = registry::match_device(info.vid, info.pid) {
                    *self = DevicesState::Connected(ConnectedDevice { kind, info, report });
                }
            }
            HardwareEvent::Disconnected(info) => {
                if let DevicesState::Connected(shown) = self
                    && shown.info.vid == info.vid
                    && shown.info.pid == info.pid
                    && shown.info.serial == info.serial
                {
                    *self = DevicesState::Disconnected;
                }
            }
        }
    }

    /// The connected device, if any.
    pub(crate) fn connected(&self) -> Option<&ConnectedDevice> {
        match self {
            DevicesState::Connected(c) => Some(c),
            DevicesState::Disconnected => None,
        }
    }
}

/// Whether the dev-only device manager is available in this build: debug builds,
/// or any build with `SOUL_PLAYER_DEVICE_MANAGER` set (a release end-to-end escape
/// hatch, mirroring `SOUL_PLAYER_DEMO`). Both the sidebar button and the hotplug
/// watch are gated on this, so a shipped release has neither.
pub(crate) fn enabled() -> bool {
    cfg!(debug_assertions) || std::env::var_os("SOUL_PLAYER_DEVICE_MANAGER").is_some()
}

/// Start the background USB hotplug watch (only when [`enabled`]). It reports a
/// connected Soul Audio device's identity into `State.devices` and clears it on
/// disconnect. Spawned once at launch; runs for the process lifetime on its own
/// thread. All USB work is pure-Rust and in-process (ADR 0020).
pub(crate) fn start(ah: AppHandle<State>) {
    if !enabled() {
        return;
    }
    let keys = registry::match_keys();
    let spawned = std::thread::Builder::new()
        .name("device-watch".into())
        .spawn(move || {
            hardware::watch(keys, |event| {
                ah.update(move |s: &mut State, _tx: &mut Tx| s.devices.apply(event));
            });
        });
    if let Err(e) = spawned {
        tracing::warn!("device watch thread failed to start: {e}");
    }
}

/// The connected device's reported version as a plain string for the update check
/// (the full semver when the device answered, else the coarse `bcdDevice`).
fn device_version(dev: &ConnectedDevice) -> String {
    match &dev.report.info {
        Some(i) => format!("{}.{}.{}", i.fw_major, i.fw_minor, i.fw_patch),
        None => format!(
            "{}.{}",
            dev.info.bcd_device >> 8,
            dev.info.bcd_device & 0xff
        ),
    }
}

/// Start a firmware-update check for the connected device, off-thread, folding the
/// result into `State.firmware_update` via the `AppHandle` (mirrors `updater`). A
/// no-op when nothing is connected or a check is already running.
pub(crate) fn check_update(s: &mut State) {
    if matches!(s.firmware_update, FirmwareCheck::Checking) {
        return;
    }
    let Some(dev) = s.devices.connected() else {
        s.firmware_update = FirmwareCheck::Idle;
        return;
    };
    let version = device_version(dev);
    let Some(ah) = s.app_handle.clone() else {
        return;
    };
    s.firmware_update = FirmwareCheck::Checking;
    std::thread::spawn(move || {
        let result = soul_player_host::firmware_update::check_latest(&version);
        ah.update(move |s: &mut State, _tx: &mut Tx| {
            s.firmware_update = FirmwareCheck::Done(result);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(vid: u16, pid: u16, serial: &str) -> HardwareInfo {
        HardwareInfo {
            vid,
            pid,
            bcd_device: 0x0102,
            product: Some("Soul Audio Listener".to_owned()),
            manufacturer: Some("Soul Audio".to_owned()),
            serial: Some(serial.to_owned()),
        }
    }

    #[test]
    fn connecting_a_known_device_shows_it() {
        let mut s = DevicesState::default();
        assert_eq!(s, DevicesState::Disconnected);
        s.apply(HardwareEvent::Connected(
            info(0x1209, 0x0001, "ABC"),
            hardware::DeviceReport::default(),
        ));
        let shown = s.connected().expect("the known device is shown");
        assert_eq!(shown.kind.name, "Soul Audio Listener");
        assert_eq!(shown.info.serial.as_deref(), Some("ABC"));
    }

    #[test]
    fn an_unknown_device_is_ignored() {
        let mut s = DevicesState::default();
        s.apply(HardwareEvent::Connected(
            info(0x1209, 0x9999, "ABC"),
            hardware::DeviceReport::default(),
        ));
        assert_eq!(s, DevicesState::Disconnected);
    }

    #[test]
    fn disconnecting_the_shown_device_clears_it() {
        let mut s = DevicesState::default();
        s.apply(HardwareEvent::Connected(
            info(0x1209, 0x0001, "ABC"),
            hardware::DeviceReport::default(),
        ));
        s.apply(HardwareEvent::Disconnected(info(0x1209, 0x0001, "ABC")));
        assert_eq!(s, DevicesState::Disconnected);
    }

    #[test]
    fn a_different_unit_disconnecting_leaves_the_shown_one() {
        let mut s = DevicesState::default();
        s.apply(HardwareEvent::Connected(
            info(0x1209, 0x0001, "ABC"),
            hardware::DeviceReport::default(),
        ));
        s.apply(HardwareEvent::Disconnected(info(0x1209, 0x0001, "XYZ")));
        assert!(matches!(s, DevicesState::Connected(_)));
    }

    #[test]
    fn registry_keys_and_lookup_agree() {
        assert_eq!(registry::match_keys(), vec![(0x1209, 0x0001)]);
        assert!(registry::match_device(0x1209, 0x0001).is_some());
        assert!(registry::match_device(0x1209, 0x0002).is_none());
    }
}
