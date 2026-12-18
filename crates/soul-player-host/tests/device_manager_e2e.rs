//! Operator-driven hardware e2e for the dev-only device manager (#105): with a
//! real Soul Audio Listener on the bus, prove the whole host transport end to end:
//! the pure-Rust `nusb` watcher reports the device, the vendor control protocol
//! query returns a *decodable* identity / storage / status (the enumerate-but-won't-
//! talk failure we chased is exactly what this catches), and the firmware-update
//! check runs against the reported version.
//!
//! `#[ignore]`d: it needs the physical device plugged in, so CI never runs it.
//! Connect the Listener (CN13, green LED on) and run:
//!
//! ```text
//! cargo test -p soul-player-host --test device_manager_e2e -- --ignored --nocapture
//! ```
//!
//! Modeled on `device_change_manual.rs`: a person provides the hardware, the test
//! asserts on the signals the host layer reports, and prints what it saw.
#![cfg(any(windows, target_os = "macos", target_os = "linux"))]

use std::sync::mpsc;
use std::time::Duration;

use soul_player_host::hardware::{self, HardwareEvent};
use soul_player_host::soul_usb_protocol::Model;

/// Listener USB ids, which must match the app's device registry and the firmware's
/// descriptors (`0x1209` is the pid.codes VID, `0x0001` the Listener product).
const LISTENER_VID: u16 = 0x1209;
const LISTENER_PID: u16 = 0x0001;

/// How long to wait for the device to appear before failing with a plug-it-in hint.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[test]
#[ignore = "needs a real Soul Audio Listener on the USB bus"]
fn listener_reports_decodable_identity_storage_and_status_over_usb() {
    let (tx, rx) = mpsc::channel();
    // `watch` blocks forever; run it on a dedicated thread and take the first event
    // off the channel. After that the thread stays parked on the watch; the test
    // process exits and tears it down.
    std::thread::Builder::new()
        .name("e2e-device-watch".into())
        .spawn(move || {
            hardware::watch(vec![(LISTENER_VID, LISTENER_PID)], move |event| {
                let _ = tx.send(event); // receiver may already be gone; that's fine
            });
        })
        .expect("spawn the device-watch thread");

    // The initial snapshot reports an already-present device immediately.
    let (info, report) = loop {
        match rx.recv_timeout(CONNECT_TIMEOUT) {
            Ok(HardwareEvent::Connected(info, report)) => break (info, report),
            Ok(HardwareEvent::Disconnected(_)) => continue,
            Err(_) => panic!(
                "no Listener appeared within {CONNECT_TIMEOUT:?}: plug it in \
                 (CN13, green LED on) and re-run with --ignored --nocapture"
            ),
        }
    };

    println!(
        "connected: vid={:04x} pid={:04x} serial={:?} product={:?}",
        info.vid, info.pid, info.serial, info.product,
    );
    assert_eq!(info.vid, LISTENER_VID);
    assert_eq!(info.pid, LISTENER_PID);

    // The vendor protocol must have answered all three queries. A device that
    // enumerates but will not talk (a claim/transfer failure) leaves these `None`:
    // that is precisely the regression this e2e exists to catch.
    let di = report.info.expect("device answered Command::DeviceInfo");
    let storage = report.storage.expect("device answered Command::Storage");
    let status = report.status.expect("device answered Command::Status");

    println!(
        "firmware {}.{}.{}{} (git {}), model {:?}, hw_rev {}",
        di.fw_major,
        di.fw_minor,
        di.fw_patch,
        if di.fw_dirty { "-dirty" } else { "" },
        di.git_short_str().unwrap_or("?"),
        di.model,
        di.hw_rev,
    );
    println!(
        "storage: present={} total={} B free={:?} used={:?}",
        storage.present,
        storage.total_bytes,
        storage.free(),
        storage.used(),
    );
    println!("status: {status:?}");

    // The library importer locates the device's own drive by matching this reported
    // storage size against the mounted removable volumes.
    let drive = hardware::find_device_drive(storage.total_bytes);
    println!("device drive (by {} B): {drive:?}", storage.total_bytes);
    assert!(
        drive.is_some(),
        "the device's SD should be found as a mounted drive (is it mounted?)"
    );

    assert_eq!(
        di.model,
        Model::Listener,
        "the device identifies as a Listener"
    );
    assert_eq!(di.protocol_version, 1, "speaks protocol v1");

    // The firmware-update check runs against the reported version. It reaches
    // GitHub, so this is informational (do not assert on the network result).
    let version = format!("{}.{}.{}", di.fw_major, di.fw_minor, di.fw_patch);
    let update = soul_player_host::firmware_update::check_latest(&version);
    println!("firmware-update check for v{version}: {update:?}");
}
