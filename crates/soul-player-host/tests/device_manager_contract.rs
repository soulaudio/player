//! The firmware↔player wire contract for the dev-only device manager (#105).
//!
//! `hardware::query` sends vendor control-IN requests whose `bRequest` is a
//! [`Command`] opcode and decodes the fixed little-endian responses
//! ([`DeviceInfo`] / [`Storage`] / [`Status`]) the Listener firmware returns. The
//! firmware lives in a *separate repository* (`soulaudio/listener`), so nothing in
//! the player's own CI would otherwise notice if that wire format drifted out from
//! under us. These golden vectors pin the exact bytes and opcodes both sides agree
//! on: change the layout on either side without updating the other and this fails.
//!
//! The vectors are the bytes a real Listener on firmware 0.3.0 emits, captured off
//! the wire. The matching encode-side golden tests live in the protocol crate
//! itself (`dap/usb-protocol/src/lib.rs`); this is the decode-side half, owned by
//! the consumer that depends on it.
#![cfg(any(windows, target_os = "macos", target_os = "linux"))]

use soul_player_host::soul_usb_protocol::{
    Command, DeviceInfo, GIT_SHORT_LEN, Model, Status, Storage,
};

/// The 23 `DeviceInfo` bytes a real Listener on firmware 0.3.0 (git `d8258c1`)
/// returns to `Command::DeviceInfo`, captured off the wire.
const DEVICE_INFO_0_3_0: [u8; DeviceInfo::LEN] = [
    0x01, 0x00, // protocol_version = 1
    0x00, 0x00, // fw_major = 0
    0x03, 0x00, // fw_minor = 3
    0x00, 0x00, // fw_patch = 0
    0x00, // fw_dirty = false
    0x01, // model = Listener
    0x00, // hw_rev = 0
    b'd', b'8', b'2', b'5', b'8', b'c', b'1', 0, 0, 0, 0, 0, // git_short = "d8258c1"
];

#[test]
fn device_info_wire_bytes_decode_to_the_0_3_0_identity() {
    // The exact path `hardware::query` takes: raw bytes -> from_bytes.
    let info = DeviceInfo::from_bytes(&DEVICE_INFO_0_3_0).expect("golden bytes decode");
    assert_eq!(info.protocol_version, 1);
    assert_eq!((info.fw_major, info.fw_minor, info.fw_patch), (0, 3, 0));
    assert!(!info.fw_dirty);
    assert_eq!(info.model, Model::Listener);
    assert_eq!(info.hw_rev, 0);
    assert_eq!(info.git_short_str(), Some("d8258c1"));
    // The decode must be exactly reversible: a round-trip reproduces the wire bytes.
    assert_eq!(info.to_bytes(), DEVICE_INFO_0_3_0);
    // The length the player asks for in the control-IN `wLength` field.
    assert_eq!(DeviceInfo::LEN, 23);
    assert_eq!(GIT_SHORT_LEN, 12);
}

#[test]
fn an_unknown_model_byte_still_decodes_the_rest() {
    // Forward compatibility: a newer device reporting an unknown model must not
    // make the whole identity undecodable: the player degrades to Model::Unknown.
    let mut bytes = DEVICE_INFO_0_3_0;
    bytes[9] = 0x7F; // some future model
    let info = DeviceInfo::from_bytes(&bytes).expect("unknown model still decodes");
    assert_eq!(info.model, Model::Unknown);
    assert_eq!((info.fw_major, info.fw_minor, info.fw_patch), (0, 3, 0));
}

#[test]
fn storage_wire_layout_is_byte_exact_and_computes_usage() {
    // A ~256 GB card with ~100 GB free, as the device would report it.
    let storage = Storage {
        present: true,
        total_bytes: 256_000_000_000,
        free_bytes: 100_000_000_000,
    };
    let bytes = storage.to_bytes();
    assert_eq!(Storage::LEN, 17);
    assert_eq!(bytes.len(), Storage::LEN);
    // present flag, then total (LE u64), then free (LE u64).
    assert_eq!(bytes[0], 0x01);
    assert_eq!(&bytes[1..9], &256_000_000_000u64.to_le_bytes());
    assert_eq!(&bytes[9..17], &100_000_000_000u64.to_le_bytes());
    // The player decodes those same bytes back and derives what the dialog shows.
    let decoded = Storage::from_bytes(&bytes).expect("storage decodes");
    assert_eq!(decoded, storage);
    assert_eq!(decoded.free(), Some(100_000_000_000));
    assert_eq!(decoded.used(), Some(156_000_000_000));
}

#[test]
fn storage_free_unknown_sentinel_is_honoured() {
    // A device that cannot cheaply compute free space sends the sentinel; the
    // dialog must show "unknown", never a wrong number.
    let storage = Storage {
        present: true,
        total_bytes: 256_000_000_000,
        free_bytes: Storage::FREE_UNKNOWN,
    };
    let decoded = Storage::from_bytes(&storage.to_bytes()).expect("decodes");
    assert_eq!(decoded.free(), None);
    assert_eq!(decoded.used(), None);
}

#[test]
fn status_wire_bits_decode_to_the_expected_flags() {
    // The real 0.3.0 device, SD mounted and exported as mass storage, returns
    // 0x0000_0007 (sd_present | sd_mounted | usb_mass_storage_active).
    let bytes: [u8; Status::LEN] = [0x07, 0x00, 0x00, 0x00];
    let status = Status::from_bytes(&bytes).expect("status decodes");
    assert!(status.sd_present);
    assert!(status.sd_mounted);
    assert!(status.usb_mass_storage_active);
    assert!(!status.filesystem_error);
    assert_eq!(Status::LEN, 4);
    // Reserved high bits are ignored, so a future firmware setting new flags does
    // not break an older player reading the ones it knows.
    let future = Status::from_bytes(&[0x07, 0x00, 0x00, 0x80]).expect("decodes");
    assert!(future.sd_present && future.sd_mounted && future.usb_mass_storage_active);
}

#[test]
fn command_opcodes_the_player_sends_are_the_values_the_firmware_dispatches_on() {
    // These are the `bRequest` bytes `hardware::query` / `firmware_flash` put on
    // the wire. They must equal the opcodes the firmware's vendor handler matches,
    // or the player would query the wrong thing (or fail to trigger DFU).
    assert_eq!(Command::DeviceInfo.as_u8(), 0x11);
    assert_eq!(Command::Storage.as_u8(), 0x12);
    assert_eq!(Command::Status.as_u8(), 0x13);
    // EnterDfu reboots the device into the bootloader's DFU mode (#103). It is sent
    // over this vendor channel, never a second USB DFU interface (a 2nd WinUSB
    // interface breaks Windows composite enumeration).
    assert_eq!(Command::EnterDfu.as_u8(), 0x20);
    // Opcodes start at 0x10, clear of the device-level MS-OS 2.0 (0x01) / WebUSB
    // (0x02) vendor requests, so they never alias.
    assert!([0x11, 0x12, 0x13, 0x20].iter().all(|&c| c >= 0x10));
}
