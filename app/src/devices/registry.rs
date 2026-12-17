//! The known Soul Audio hardware, keyed by USB id. Adding a device is adding a
//! row to [`KINDS`]; the watcher, the matcher, and the dialog all read from this
//! table, so a new hardware type plugs in without touching any of them.

/// A recognised Soul Audio hardware type and what the device manager can do with
/// it. The capability flags gate the dialog's sections per phase and per device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeviceKind {
    /// A short, stable identifier for the kind (tests, telemetry, logs).
    pub(crate) id: &'static str,
    /// The product name shown in the dialog header.
    pub(crate) name: &'static str,
    /// USB vendor id this kind enumerates with.
    pub(crate) vid: u16,
    /// USB product id this kind enumerates with.
    pub(crate) pid: u16,
    /// Whether the device reports diagnostics over the vendor protocol (Phase 2).
    pub(crate) diagnostics: bool,
    /// Whether firmware can be updated from this app (Phase 3).
    pub(crate) updatable: bool,
    /// Whether a tailored library import targets this device (Phase 4).
    pub(crate) importable: bool,
}

/// Every recognised Soul Audio device. The Listener is the first; future hardware
/// is a new row here.
pub(crate) const KINDS: &[DeviceKind] = &[DeviceKind {
    id: "soul-audio-listener",
    name: "Soul Audio Listener",
    vid: 0x1209,
    pid: 0x0001,
    diagnostics: true,
    updatable: true,
    importable: true,
}];

/// The `(vendor, product)` id pairs the hotplug watcher should report.
pub(crate) fn match_keys() -> Vec<(u16, u16)> {
    KINDS.iter().map(|k| (k.vid, k.pid)).collect()
}

/// The kind a `(vid, pid)` belongs to, if it is a recognised Soul Audio device.
pub(crate) fn match_device(vid: u16, pid: u16) -> Option<DeviceKind> {
    KINDS.iter().copied().find(|k| k.vid == vid && k.pid == pid)
}
