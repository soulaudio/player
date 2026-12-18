//! USB transport for the dev-only hardware device manager.
//!
//! A pure-Rust [`nusb`] hotplug watcher over a connected Soul Audio device: it
//! reports a matching device's cached identity ([`HardwareInfo`]) as the device
//! connects and disconnects, and on connect it claims the vendor interface and
//! reads the device's version, storage, and diagnostics over the vendor control
//! protocol ([`DeviceReport`], #105). All USB is in-process pure Rust and no
//! external process is ever run, an architectural invariant (ADR 0020) enforced
//! by `crates/soul-player-host/tests/architecture.rs`. A later phase adds
//! in-process DFU flashing on this same transport.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use futures_lite::StreamExt;
use nusb::MaybeFuture;
use nusb::transfer::{ControlIn, ControlType, Recipient};

/// How long a single vendor control-IN request may take before it is abandoned
/// (the field it would fill stays `None`). Connects are rare, so a bounded wait
/// per request keeps a non-answering device from stalling the watch thread.
const CONTROL_TIMEOUT: Duration = Duration::from_millis(200);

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

/// What the device reports over the vendor protocol (#105). Each field is `None`
/// when that query failed (old firmware, a stalled request, or no vendor
/// interface to claim), so the dialog degrades gracefully to the descriptor
/// identity in [`HardwareInfo`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceReport {
    /// Device identity: firmware version, model, git provenance.
    pub info: Option<soul_usb_protocol::DeviceInfo>,
    /// Storage status: presence, total, and free (or unknown).
    pub storage: Option<soul_usb_protocol::Storage>,
    /// Health and diagnostics flags.
    pub status: Option<soul_usb_protocol::Status>,
}

/// A hotplug transition for a device matching the watched id set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HardwareEvent {
    /// A matching device appeared (or was already present when the watch began),
    /// with whatever the vendor protocol returned.
    Connected(HardwareInfo, DeviceReport),
    /// A previously reported device went away.
    Disconnected(HardwareInfo),
}

/// Find the mount point of the device's SD card, which it presents as a USB mass-
/// storage drive, so the library importer can write to it. Matches a *removable* disk
/// whose total capacity is within ~10% of `expected_total_bytes` (the device's
/// reported storage), which disambiguates it from other removable media such as the
/// debug probe's own tiny drive or an unrelated USB stick. Returns the closest match,
/// or `None` if nothing plausible is mounted (or `expected_total_bytes` is 0, since
/// then it cannot be told apart from any other removable drive).
pub fn find_device_drive(expected_total_bytes: u64) -> Option<PathBuf> {
    if expected_total_bytes == 0 {
        return None;
    }
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let tolerance = expected_total_bytes / 10;
    let mut best: Option<(u64, PathBuf)> = None;
    for disk in disks.list() {
        let total = disk.total_space();
        if !disk.is_removable() || total == 0 {
            continue;
        }
        let diff = total.abs_diff(expected_total_bytes);
        if diff > tolerance {
            continue; // not this device's card; never write to an unrelated drive
        }
        if best.as_ref().is_none_or(|(d, _)| diff < *d) {
            best = Some((diff, disk.mount_point().to_path_buf()));
        }
    }
    best.map(|(_, mount)| mount)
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

/// Open `d`, claim its vendor-class (`0xFF`) interface, and read the device's
/// version, storage, and diagnostics over the vendor control protocol (#105).
/// Best-effort: any open / claim / transfer failure leaves that field `None`.
/// All in-process pure-Rust USB (ADR 0020); never runs an external process.
fn query(d: &nusb::DeviceInfo) -> DeviceReport {
    use soul_usb_protocol::Command;

    let mut report = DeviceReport::default();
    let device = match d.open().wait() {
        Ok(dev) => dev,
        Err(e) => {
            tracing::debug!("opening device for the vendor query failed: {e}");
            return report;
        }
    };
    let Some(iface_num) = vendor_interface_number(&device) else {
        tracing::debug!("device has no vendor interface to query");
        return report;
    };
    let interface = match device.claim_interface(iface_num).wait() {
        Ok(i) => i,
        Err(e) => {
            tracing::debug!("claiming the vendor interface failed: {e}");
            return report;
        }
    };
    let read = |cmd: Command, len: u16| -> Option<Vec<u8>> {
        interface
            .control_in(
                ControlIn {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Interface,
                    request: cmd.as_u8(),
                    value: 0,
                    index: u16::from(iface_num),
                    length: len,
                },
                CONTROL_TIMEOUT,
            )
            .wait()
            .ok()
    };
    report.info = read(
        Command::DeviceInfo,
        soul_usb_protocol::DeviceInfo::LEN as u16,
    )
    .and_then(|b| soul_usb_protocol::DeviceInfo::from_bytes(&b).ok());
    report.storage = read(Command::Storage, soul_usb_protocol::Storage::LEN as u16)
        .and_then(|b| soul_usb_protocol::Storage::from_bytes(&b).ok());
    report.status = read(Command::Status, soul_usb_protocol::Status::LEN as u16)
        .and_then(|b| soul_usb_protocol::Status::from_bytes(&b).ok());
    report
}

/// The number of the device's vendor-specific (class `0xFF`) interface, if any.
fn vendor_interface_number(device: &nusb::Device) -> Option<u8> {
    let config = device.active_configuration().ok()?;
    config
        .interfaces()
        .find(|iface| iface.alt_settings().any(|alt| alt.class() == 0xFF))
        .map(|iface| iface.interface_number())
}

/// Watch for devices whose `(vendor, product)` id is in `match_keys`, reporting
/// every connect and disconnect to `on_event`, forever. Devices already present
/// when the watch begins are reported as [`HardwareEvent::Connected`] first, then
/// changes stream in. This blocks the calling thread (run it on a dedicated one)
/// and returns only if the platform's hotplug watch cannot be created.
///
/// Pure-Rust USB throughout: all work (including the per-connect [`query`]) is
/// in-process and no external process is ever run (ADR 0020).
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
                    let report = query(&d);
                    seen.insert(d.id(), info.clone());
                    on_event(HardwareEvent::Connected(info, report));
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
                    let report = query(&d);
                    seen.insert(id, info.clone());
                    on_event(HardwareEvent::Connected(info, report));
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

    /// Hardware write-throughput benchmark for the device SD over USB MSC (#55). Prints
    /// the negotiated USB link speed (the hard ceiling: Full-Speed is ~1 MB/s, High-
    /// Speed ~20+ MB/s) and the MB/s of several host write strategies, so we can pick
    /// the import's copy path from measurement rather than guesswork. Writes a few
    /// dozen MB to `SOUL_IMPORT_DRIVE` (default `F:\`) under `soul-sd-bench\`, then
    /// cleans up. Ignored by default; run it explicitly against a mounted device:
    /// `cargo test -p soul-player-host sd_write_benchmark -- --ignored --nocapture`.
    #[test]
    #[ignore = "hardware: writes to the device SD (SOUL_IMPORT_DRIVE, default F:\\)"]
    fn sd_write_benchmark() {
        use std::io::{Read, Write};
        use std::time::Instant;

        // The negotiated link speed bounds everything (the STM32H7A3 only does USB HS
        // with an external ULPI PHY; otherwise it falls back to FS ~1 MB/s).
        if let Ok(list) = nusb::list_devices().wait() {
            for d in list {
                if d.vendor_id() == 0x1209 && d.product_id() == 0x0001 {
                    println!("USB link speed: {:?}", d.speed());
                }
            }
        }

        const MB: usize = 1 << 20;
        let payload_mb: usize = std::env::var("SOUL_SD_BENCH_MB")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(16);
        let drive = std::env::var("SOUL_IMPORT_DRIVE").unwrap_or_else(|_| "F:\\".into());
        let dir = std::path::Path::new(&drive).join("soul-sd-bench");
        std::fs::create_dir_all(&dir).expect("create bench dir on device");

        // Prepare the source payload on the local disk (not timed).
        let src = std::env::temp_dir().join("soul-sd-bench-src.bin");
        {
            let mut f = std::fs::File::create(&src).unwrap();
            let block = vec![0xABu8; MB];
            for _ in 0..payload_mb {
                f.write_all(&block).unwrap();
            }
            f.sync_all().unwrap();
        }
        let total_mb = payload_mb as f64;
        let mbps = |dur: std::time::Duration| total_mb / dur.as_secs_f64();

        println!("payload: {payload_mb} MB -> {}", dir.display());

        // A: std::fs::copy (buffered CopyFileExW).
        {
            let dest = dir.join("a_fscopy.bin");
            let t = Instant::now();
            std::fs::copy(&src, &dest).unwrap();
            let d = t.elapsed();
            println!("A fs::copy            : {:6.2} MB/s  ({d:?})", mbps(d));
            std::fs::remove_file(&dest).ok();
        }

        // B: chunked read -> BufWriter write_all, at several buffer sizes, one sync at end.
        for &buf_kb in &[256usize, 1024, 4096] {
            let dest = dir.join(format!("b_{buf_kb}k.bin"));
            let t = Instant::now();
            {
                let mut r = std::fs::File::open(&src).unwrap();
                let mut w = std::io::BufWriter::with_capacity(
                    buf_kb * 1024,
                    std::fs::File::create(&dest).unwrap(),
                );
                let mut buf = vec![0u8; buf_kb * 1024];
                loop {
                    let n = r.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    w.write_all(&buf[..n]).unwrap();
                }
                w.flush().unwrap();
                w.into_inner().unwrap().sync_all().unwrap();
            }
            let d = t.elapsed();
            println!(
                "B chunked {buf_kb:>4}K buf  : {:6.2} MB/s  ({d:?})",
                mbps(d)
            );
            std::fs::remove_file(&dest).ok();
        }

        // C: double-buffered pipeline (reader thread || writer), 1 MB chunks.
        {
            let dest = dir.join("c_pipeline.bin");
            let t = Instant::now();
            {
                let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(4);
                let src2 = src.clone();
                let reader = std::thread::spawn(move || {
                    let mut r = std::fs::File::open(&src2).unwrap();
                    loop {
                        let mut buf = vec![0u8; MB];
                        let n = r.read(&mut buf).unwrap();
                        if n == 0 {
                            break;
                        }
                        buf.truncate(n);
                        if tx.send(buf).is_err() {
                            break;
                        }
                    }
                });
                let mut w = std::fs::File::create(&dest).unwrap();
                while let Ok(chunk) = rx.recv() {
                    w.write_all(&chunk).unwrap();
                }
                w.sync_all().unwrap();
                reader.join().unwrap();
            }
            let d = t.elapsed();
            println!("C pipelined 1M rd||wr : {:6.2} MB/s  ({d:?})", mbps(d));
            std::fs::remove_file(&dest).ok();
        }

        std::fs::remove_file(&src).ok();
        std::fs::remove_dir_all(&dir).ok();
    }
}
