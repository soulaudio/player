//! In-process over-USB firmware flashing (#103 Phase 3b, ADR 0020).
//!
//! Orchestrates a firmware update with the pure-Rust DFU host (`dfu-nusb` +
//! `dfu-core`): no `dfu-util` / probe-rs / CubeProgrammer, the end user installs
//! nothing (ADR 0020, enforced by `tests/architecture.rs`):
//!
//! 1. The running application exposes no USB DFU interface (a 2nd WinUSB interface
//!    breaks Windows composite enumeration), so we send it the `EnterDfu` vendor
//!    command; the app marks the bootloader STATE and resets into the bootloader's
//!    DFU mode.
//! 2. The device re-enumerates (same VID/PID) as a *DFU-mode* device whose DFU
//!    interface can receive a download.
//! 3. We download the new image into the DFU partition. The device (WILL_DETACH)
//!    resets itself to apply the embassy-boot A/B swap and boots the new image on
//!    trial; if it fails to confirm (`mark_booted`), the bootloader rolls back, so a
//!    bad image can't brick.
//!
//! The firmware image is the raw ACTIVE-slot binary (the app linked at 0x08040000,
//! `objcopy -O binary`), NOT an ELF.

use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use dfu_nusb::DfuNusb;
use futures_lite::future::block_on;
use nusb::MaybeFuture;
use nusb::transfer::{ControlIn, ControlType, Recipient};

/// USB DFU interface identifiers (USB DFU 1.1 spec, Table 4.1).
const DFU_CLASS: u8 = 0xFE;
const DFU_SUBCLASS: u8 = 0x01;
/// `bInterfaceProtocol`: 0x01 = runtime (application mode), 0x02 = DFU mode.
const DFU_PROTO_RUNTIME: u8 = 0x01;

/// How long to wait for the device to re-enumerate in DFU mode after a detach.
const REENUMERATE_TIMEOUT: Duration = Duration::from_secs(20);
/// Poll interval while waiting for re-enumeration.
const POLL_INTERVAL: Duration = Duration::from_millis(400);

/// Progress of an over-USB firmware update, streamed to the caller (the dialog
/// renders it). The caller reads these off an [`std::sync::mpsc`] channel so the
/// flasher never borrows UI state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlashProgress {
    /// Downloading the firmware image from its GitHub release asset. `total` is `0`
    /// when the server sent no Content-Length (render an indeterminate bar then).
    Fetching {
        /// Bytes downloaded so far.
        done: u64,
        /// Total image size in bytes, or `0` if unknown.
        total: u64,
    },
    /// Asking the running application to reboot into the bootloader's DFU mode.
    Detaching,
    /// Waiting for the device to re-enumerate as a DFU-mode device.
    WaitingForDfu,
    /// Writing the image.
    Downloading {
        /// Bytes transferred so far.
        done: usize,
        /// Total image size in bytes.
        total: usize,
    },
    /// Image written; the device is applying the A/B swap and rebooting.
    Finishing,
}

/// A fatal update error, with a reason suitable for the dialog.
#[derive(Clone, Debug)]
pub struct FlashError(pub String);

impl std::fmt::Display for FlashError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for FlashError {}

fn err(context: &str, e: impl std::fmt::Debug) -> FlashError {
    FlashError(format!("{context}: {e:?}"))
}

/// Flash `firmware` (a raw ACTIVE-slot image) to the device at `(vid, pid)`,
/// streaming [`FlashProgress`] to `progress`. Blocking: run on a worker thread.
///
/// On success the device has written the image and reset into the new firmware on
/// trial. The caller should re-query the device afterwards to confirm the new version
/// (the bootloader rolls back automatically if the trial image never confirms).
pub fn update_firmware(
    vid: u16,
    pid: u16,
    firmware: &[u8],
    progress: Sender<FlashProgress>,
) -> Result<(), FlashError> {
    if firmware.is_empty() {
        return Err(FlashError("firmware image is empty".into()));
    }

    // 1. If no DFU-mode device is present yet, the application is running: send the
    //    EnterDfu vendor command to reboot it into the bootloader's DFU mode. The app
    //    exposes no USB DFU interface (a 2nd WinUSB interface breaks Windows composite
    //    enumeration, see the firmware), so the detach goes over the vendor channel.
    //    If a DFU device is already present (a retried update), skip to the download.
    if find_dfu(vid, pid)?.is_none() {
        let _ = progress.send(FlashProgress::Detaching);
        let (device, vendor_iface) = find_vendor(vid, pid)?
            .ok_or_else(|| FlashError("no Soul Audio device found to update".into()))?;
        enter_dfu(device, vendor_iface)?;
        let _ = progress.send(FlashProgress::WaitingForDfu);
        wait_until_no_vendor(vid, pid);
    }

    // 2. Wait for the bootloader's DFU-mode device to appear.
    let (device, iface, alt) = wait_for_dfu_mode(vid, pid)?;

    // nusb's Windows (WinUSB) backend runs some interface operations (notably
    // `set_alt_setting`, which `DfuNusb::open` calls) via `tokio::spawn_blocking`,
    // and that panics ("no reactor running") unless a Tokio runtime is in context.
    // dfu-nusb awaits those internally, so hold a runtime for the whole DFU phase.
    // (The earlier steps use nusb's blocking `.wait()`, which needs no runtime.)
    let rt =
        tokio::runtime::Runtime::new().map_err(|e| err("creating the DFU runtime failed", e))?;
    let _rt_guard = rt.enter();

    // 3. Open the DFU interface and download the image.
    let interface = device
        .claim_interface(iface)
        .wait()
        .map_err(|e| err("claiming the DFU interface failed", e))?;
    let dfu = block_on(DfuNusb::open(device, interface, alt))
        .map_err(|e| err("opening the DFU device failed", e))?;

    let total = firmware.len();
    let mut sync = dfu.into_sync_dfu();
    let p = progress.clone();
    sync.with_progress(move |done| {
        let _ = p.send(FlashProgress::Downloading { done, total });
    });
    // Download the image. The device advertises WILL_DETACH, so when it reaches the
    // manifest phase (on dfu-core's final GETSTATUS) it resets ITSELF to apply the A/B
    // swap, dropping off the bus mid-transfer. dfu-core therefore does NOT attempt the
    // host USB bus reset that nusb's WinUSB backend can't perform, but the transfer
    // carrying that GETSTATUS does fail as the device detaches. That failure is the
    // expected terminal signal, not an error: `download_from_slice` consumes `sync`,
    // and success is judged below by the application coming back, not by this result.
    let download_result = sync.download_from_slice(firmware);

    let _ = progress.send(FlashProgress::Finishing);

    // Confirm the update applied: the device reboots and the application re-enumerates
    // (its vendor interface returns). The new image boots on trial; if it never
    // confirms, the bootloader rolls back to the previous one, so a healthy app comes
    // back either way. If nothing returns, surface the download error (or a timeout).
    if wait_for_app_mode(vid, pid) {
        Ok(())
    } else {
        match download_result {
            Ok(_) => Err(FlashError(
                "the device did not re-appear as an application after the update".into(),
            )),
            Err(e) => Err(err("DFU download failed", e)),
        }
    }
}

/// How long to wait for the application to re-enumerate after the manifest detach:
/// the bootloader's copy-swap of the ~0.4 MB image takes a few seconds before the new
/// app boots, so this is longer than [`REENUMERATE_TIMEOUT`].
const APP_REAPPEAR_TIMEOUT: Duration = Duration::from_secs(40);

/// Poll until the device re-enumerates with its application (vendor-class) interface:
/// the sign that the update applied and the app booted (or the bootloader rolled back
/// to a working image). Returns `false` if it never returns within the timeout.
fn wait_for_app_mode(vid: u16, pid: u16) -> bool {
    let deadline = Instant::now() + APP_REAPPEAR_TIMEOUT;
    while Instant::now() < deadline {
        if let Ok(Some(_)) = find_vendor(vid, pid) {
            return true;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    false
}

/// Open each `(vid, pid)` device and return the first DFU interface found, as
/// `(device, interface_number, alt_setting, protocol)`.
fn find_dfu(vid: u16, pid: u16) -> Result<Option<(nusb::Device, u8, u8, u8)>, FlashError> {
    let devices = nusb::list_devices()
        .wait()
        .map_err(|e| err("listing USB devices failed", e))?;
    for di in devices {
        if di.vendor_id() != vid || di.product_id() != pid {
            continue;
        }
        let Ok(device) = di.open().wait() else {
            continue;
        };
        if let Some((iface, alt, proto)) = dfu_interface(&device) {
            return Ok(Some((device, iface, alt, proto)));
        }
    }
    Ok(None)
}

/// The device's DFU interface `(interface_number, alt_setting, protocol)`, if any.
fn dfu_interface(device: &nusb::Device) -> Option<(u8, u8, u8)> {
    let config = device.active_configuration().ok()?;
    for iface in config.interfaces() {
        for alt in iface.alt_settings() {
            if alt.class() == DFU_CLASS && alt.subclass() == DFU_SUBCLASS {
                return Some((
                    iface.interface_number(),
                    alt.alternate_setting(),
                    alt.protocol(),
                ));
            }
        }
    }
    None
}

/// The app's vendor-class (`0xFF`) interface, as `(device, interface_number)`.
fn find_vendor(vid: u16, pid: u16) -> Result<Option<(nusb::Device, u8)>, FlashError> {
    let devices = nusb::list_devices()
        .wait()
        .map_err(|e| err("listing USB devices failed", e))?;
    for di in devices {
        if di.vendor_id() != vid || di.product_id() != pid {
            continue;
        }
        let Ok(device) = di.open().wait() else {
            continue;
        };
        if let Some(iface) = vendor_interface(&device) {
            return Ok(Some((device, iface)));
        }
    }
    Ok(None)
}

/// The device's vendor-class (`0xFF`) interface number, if any.
fn vendor_interface(device: &nusb::Device) -> Option<u8> {
    let config = device.active_configuration().ok()?;
    config
        .interfaces()
        .find(|iface| iface.alt_settings().any(|alt| alt.class() == 0xFF))
        .map(|iface| iface.interface_number())
}

/// Send the `EnterDfu` vendor command, which makes the app mark its bootloader STATE
/// and reset into DFU mode. The device resets mid-transfer, so the control request is
/// expected to fail / time out, and the error is ignored.
fn enter_dfu(device: nusb::Device, vendor_iface: u8) -> Result<(), FlashError> {
    let interface = device
        .claim_interface(vendor_iface)
        .wait()
        .map_err(|e| err("claiming the vendor interface failed", e))?;
    let _ = interface
        .control_in(
            ControlIn {
                control_type: ControlType::Vendor,
                recipient: Recipient::Interface,
                request: soul_usb_protocol::Command::EnterDfu.as_u8(),
                value: 0,
                index: u16::from(vendor_iface),
                length: 0,
            },
            Duration::from_millis(500),
        )
        .wait();
    Ok(())
}

/// Block until the app's vendor interface is gone (it reset into the bootloader), or
/// the timeout elapses (best-effort: we proceed to wait for DFU mode either way).
fn wait_until_no_vendor(vid: u16, pid: u16) {
    let deadline = Instant::now() + REENUMERATE_TIMEOUT;
    while Instant::now() < deadline {
        match find_vendor(vid, pid) {
            Ok(Some(_)) => std::thread::sleep(POLL_INTERVAL),
            _ => return,
        }
    }
}

/// Block until a DFU-mode device (`bInterfaceProtocol != runtime`) for `(vid, pid)`
/// appears, then return it ready to claim.
fn wait_for_dfu_mode(vid: u16, pid: u16) -> Result<(nusb::Device, u8, u8), FlashError> {
    let deadline = Instant::now() + REENUMERATE_TIMEOUT;
    while Instant::now() < deadline {
        if let Some((device, iface, alt, proto)) = find_dfu(vid, pid)? {
            if proto != DFU_PROTO_RUNTIME {
                return Ok((device, iface, alt));
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    Err(FlashError(
        "device did not re-enumerate in DFU mode within the timeout".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_firmware_is_rejected() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let e = update_firmware(0x1209, 0x0001, &[], tx).unwrap_err();
        assert!(e.0.contains("empty"), "{e}");
    }

    #[test]
    fn flash_progress_variants_are_distinct() {
        assert_ne!(FlashProgress::Detaching, FlashProgress::WaitingForDfu);
        assert_ne!(
            FlashProgress::Downloading { done: 1, total: 2 },
            FlashProgress::Downloading { done: 2, total: 2 }
        );
    }
}
