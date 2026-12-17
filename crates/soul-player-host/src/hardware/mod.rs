//! USB transport for the dev-only hardware device manager.
//!
//! A pure-Rust [`nusb`] hotplug watcher over a connected Soul Audio device: it
//! reports a matching device's cached identity ([`HardwareInfo`]) as the device
//! connects and disconnects. Phase 1 never opens the device (the identity is read
//! from the operating system's enumeration cache) and never runs an external
//! process; later phases add the vendor-protocol client and in-process DFU
//! flashing on this same transport. The "no external toolchain" rule is an
//! architectural invariant (ADR 0020), enforced by
//! `crates/soul-player-host/tests/architecture.rs`.

use std::collections::HashMap;

use futures_lite::StreamExt;
use nusb::MaybeFuture;

/// A connected USB device's cached identity, read from operating-system
/// enumeration data without opening the device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HardwareInfo {
    /// USB vendor id (`idVendor`).
    pub vid: u16,
    /// USB product id (`idProduct`).
    pub pid: u16,
    /// `bcdDevice`: the device-release version, BCD-packed (e.g. `0x0102` is 1.02).
    pub bcd_device: u16,
    /// The product string descriptor, when the system cached one.
    pub product: Option<String>,
    /// The manufacturer string descriptor, when the system cached one.
    pub manufacturer: Option<String>,
    /// The serial-number string descriptor (the device's unique id), when present.
    pub serial: Option<String>,
}

/// A hotplug transition for a device matching the watched id set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HardwareEvent {
    /// A matching device appeared, or was already present when the watch began.
    Connected(HardwareInfo),
    /// A previously reported device went away.
    Disconnected(HardwareInfo),
}

/// Whether `(vid, pid)` is one of the watched `(vendor, product)` pairs.
fn key_matches(vid: u16, pid: u16, keys: &[(u16, u16)]) -> bool {
    keys.iter().any(|&(v, p)| v == vid && p == pid)
}

/// Read a device's cached identity into a [`HardwareInfo`] (no device open).
fn info_of(d: &nusb::DeviceInfo) -> HardwareInfo {
    HardwareInfo {
        vid: d.vendor_id(),
        pid: d.product_id(),
        bcd_device: d.device_version(),
        product: d.product_string().map(str::to_owned),
        manufacturer: d.manufacturer_string().map(str::to_owned),
        serial: d.serial_number().map(str::to_owned),
    }
}

/// Watch for devices whose `(vendor, product)` id is in `match_keys`, reporting
/// every connect and disconnect to `on_event`, forever. Devices already present
/// when the watch begins are reported as [`HardwareEvent::Connected`] first, then
/// changes stream in. This blocks the calling thread (run it on a dedicated one)
/// and returns only if the platform's hotplug watch cannot be created.
///
/// Pure-Rust USB throughout: no device is opened in this phase and no external
/// process is ever run (ADR 0020).
pub fn watch(match_keys: Vec<(u16, u16)>, mut on_event: impl FnMut(HardwareEvent)) {
    // Create the hotplug watch first, so a device plugged in during the initial
    // snapshot below still arrives (as a stream event we dedup against `seen`).
    let mut events = match nusb::watch_devices() {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("hardware watch unavailable: {e}");
            return;
        }
    };

    // The devices we have reported Connected, by opaque id, so a Disconnected(id)
    // resolves back to its identity and the snapshot dedups against the stream.
    let mut seen: HashMap<nusb::DeviceId, HardwareInfo> = HashMap::new();

    // Initial snapshot of already-connected matches.
    match nusb::list_devices().wait() {
        Ok(list) => {
            for d in list {
                if key_matches(d.vendor_id(), d.product_id(), &match_keys) {
                    let info = info_of(&d);
                    seen.insert(d.id(), info.clone());
                    on_event(HardwareEvent::Connected(info));
                }
            }
        }
        Err(e) => tracing::warn!("listing usb devices failed: {e}"),
    }

    // Stream subsequent changes until the watch ends (it does not, in practice).
    while let Some(event) = futures_lite::future::block_on(events.next()) {
        match event {
            nusb::hotplug::HotplugEvent::Connected(d) => {
                let id = d.id();
                if key_matches(d.vendor_id(), d.product_id(), &match_keys)
                    && !seen.contains_key(&id)
                {
                    let info = info_of(&d);
                    seen.insert(id, info.clone());
                    on_event(HardwareEvent::Connected(info));
                }
            }
            nusb::hotplug::HotplugEvent::Disconnected(id) => {
                if let Some(info) = seen.remove(&id) {
                    on_event(HardwareEvent::Disconnected(info));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_matches_only_the_listed_pairs() {
        let keys = [(0x1209, 0x0001)];
        assert!(key_matches(0x1209, 0x0001, &keys));
        assert!(!key_matches(0x1209, 0x0002, &keys));
        assert!(!key_matches(0x2341, 0x0001, &keys));
        assert!(!key_matches(0x1209, 0x0001, &[]));
    }
}
