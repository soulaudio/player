//! The ONE `unsafe` module in this crate: Win32 raw-volume access to FAT32-format the
//! device SD (#37, approved exception to the crate's `deny(unsafe_code)`).
//!
//! Sequence (the standard, safe one): open `\\.\X:`, `FSCTL_LOCK_VOLUME` +
//! `FSCTL_DISMOUNT_VOLUME` (required before a raw write since Windows Vista blocks
//! user-mode sector writes to a mounted volume), write a fresh FAT32 via the safe
//! `super::format_fat32`, then `FSCTL_UNLOCK_VOLUME` and close (the OS remounts with the
//! new filesystem). Requires administrator rights; the caller self-elevates. Reformats
//! the existing partition's volume only, so the partition table is untouched.
#![allow(unsafe_code)]

use std::io;
use std::os::windows::io::AsRawHandle;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, FSCTL_UNLOCK_VOLUME,
};

use super::{FormatTarget, check_format_target, format_fat32};

/// Format the removable volume `drive_letter` (e.g. `'F'`) as FAT32, labelled `label`,
/// after re-checking it is a safe target against `expected_bytes` (so a stray USB stick
/// or the OS disk is never formatted). Admin-only.
pub fn format_removable_volume(
    drive_letter: char,
    label: &str,
    expected_bytes: u64,
) -> io::Result<()> {
    // Re-verify the target right before opening it (drive letters can be reassigned).
    let target = probe_target(drive_letter)?;
    check_format_target(&target, expected_bytes).map_err(io::Error::other)?;

    let path = format!(r"\\.\{}:", drive_letter.to_ascii_uppercase());
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)?;
    let handle = HANDLE(file.as_raw_handle());

    // Lock + dismount so the OS filesystem driver releases the volume and lets our raw
    // write through. `FSCTL_LOCK_VOLUME` fails if any file is open on it, which is the
    // safety feature. Closing the handle (on drop below) remounts the new filesystem.
    fsctl(handle, FSCTL_LOCK_VOLUME, "lock")?;
    fsctl(handle, FSCTL_DISMOUNT_VOLUME, "dismount")?;

    let result = format_fat32(&file, label);

    // Release the lock explicitly (dropping the handle also releases it); surface the
    // format error if there was one.
    let _ = fsctl(handle, FSCTL_UNLOCK_VOLUME, "unlock");
    result
}

/// Issue a buffer-less volume control code on `handle`.
fn fsctl(handle: HANDLE, code: u32, what: &str) -> io::Result<()> {
    let mut returned: u32 = 0;
    // SAFETY: `handle` is a live volume handle owned by the caller's open `File`, which
    // outlives this call. FSCTL_{LOCK,DISMOUNT,UNLOCK}_VOLUME take no input or output
    // buffer, so all buffer pointers are `None`/0; `returned` is a valid out pointer.
    let r = unsafe { DeviceIoControl(handle, code, None, 0, None, 0, Some(&mut returned), None) };
    r.map_err(|e| io::Error::other(format!("volume {what} (FSCTL {code:#x}) failed: {e}")))
}

/// Read the drive's safety-relevant facts via `sysinfo` (removable + capacity) and the
/// `SystemDrive` env var (is-system). No unsafe here; the OS metadata is enough.
fn probe_target(drive_letter: char) -> io::Result<FormatTarget> {
    let letter = drive_letter.to_ascii_uppercase();
    let prefix = format!("{letter}:");
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let disk = disks
        .list()
        .iter()
        .find(|d| d.mount_point().to_string_lossy().starts_with(&prefix))
        .ok_or_else(|| io::Error::other(format!("drive {letter}: not found")))?;
    let system = std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".to_owned())
        .to_ascii_uppercase();
    Ok(FormatTarget {
        removable: disk.is_removable(),
        is_system: system.starts_with(&prefix),
        total_bytes: disk.total_space(),
    })
}
