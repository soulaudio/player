//! Format a removable drive as FAT32 for the device (#37).
//!
//! The Listener's SD must be FAT32 (the firmware reads FAT32 via `embedded-sdmmc`;
//! exFAT is avoided for patent reasons). Windows' own formatter refuses FAT32 larger
//! than 32 GB, so we bake the filesystem ourselves with `fatfs` (no size limit; it
//! auto-selects a firmware-safe 32 KB cluster size on a large card). This is
//! architecturally what Rufus does, in-process.
//!
//! This module is the SAFE core: the pure format algorithm (into any
//! `Read + Write + Seek`, so a file image exercises it in tests) and the target-safety
//! checks. The privileged raw-volume open + lock + dismount (Windows) and the UAC
//! self-elevation live in `raw_volume` (the one isolated `unsafe` module), so everything
//! here stays safe.

use std::io::{Read, Seek, Write};

/// Clamp a label to FAT's 11-byte volume-label field: uppercased graphic ASCII, the
/// rest space-padded.
fn label_bytes(label: &str) -> [u8; 11] {
    let mut out = [b' '; 11];
    for (slot, b) in out
        .iter_mut()
        .zip(label.bytes().filter(u8::is_ascii_graphic))
    {
        *slot = b.to_ascii_uppercase();
    }
    out
}

/// Quick-format FAT32 into `storage` (a whole-volume byte stream), labelled `label`:
/// writes a fresh boot sector + FATs, reusing the drive's existing partition. `fatfs`
/// sizes the filesystem from the storage length and auto-selects the cluster size (32 KB
/// for a large card, which the firmware reads). The caller supplies the volume: a raw
/// device handle on the real path, a plain file in tests. Blocking.
pub fn format_fat32<T: Read + Write + Seek>(storage: T, label: &str) -> std::io::Result<()> {
    let options = fatfs::FormatVolumeOptions::new()
        .fat_type(fatfs::FatType::Fat32)
        .volume_label(label_bytes(label));
    fatfs::format_volume(fscommon::BufStream::new(storage), options)
        .map_err(|e| std::io::Error::other(format!("fatfs FAT32 format failed: {e:?}")))
}

/// A candidate drive to format, as the safety checks see it.
#[derive(Clone, Copy, Debug)]
pub struct FormatTarget {
    /// Whether the OS reports the drive as removable media.
    pub removable: bool,
    /// Whether this is the system/boot drive (or otherwise hosts the OS).
    pub is_system: bool,
    /// The drive's total capacity in bytes.
    pub total_bytes: u64,
}

/// Decide whether `target` is safe to format, matched against the device's
/// `expected_bytes` (its reported SD capacity; `0` means unknown, which skips the
/// capacity match). `Err` carries a human-readable reason. Fails closed: a non-removable
/// drive, the system drive, a zero-capacity drive, or a capacity far from the connected
/// device is refused, so a stray USB stick or the OS disk is never formatted.
pub fn check_format_target(target: &FormatTarget, expected_bytes: u64) -> Result<(), String> {
    if target.is_system {
        return Err("refusing to format the system drive".to_owned());
    }
    if !target.removable {
        return Err("refusing to format a non-removable drive".to_owned());
    }
    if target.total_bytes == 0 {
        return Err("the drive reports zero capacity".to_owned());
    }
    if expected_bytes > 0 {
        let tolerance = expected_bytes / 100 * 15; // within 15% of the device's size
        if target.total_bytes.abs_diff(expected_bytes) > tolerance {
            return Err("the drive capacity does not match the connected device".to_owned());
        }
    }
    Ok(())
}

/// The one isolated `unsafe` module: Win32 raw-volume access for the actual format.
#[cfg(windows)]
pub mod raw_volume;

/// Format the removable volume at `drive_letter` (e.g. `'F'`) as FAT32 labelled `label`,
/// after re-checking it is a safe target against the device's `expected_bytes`. The
/// raw-volume write needs administrator rights on Windows (the caller self-elevates), so
/// this is meant to run in the elevated helper. Only implemented on Windows; elsewhere it
/// returns an error.
#[cfg(windows)]
pub fn format_removable_volume(
    drive_letter: char,
    label: &str,
    expected_bytes: u64,
) -> std::io::Result<()> {
    raw_volume::format_removable_volume(drive_letter, label, expected_bytes)
}

/// Non-Windows stub: the device SD format path is Windows-only for now.
#[cfg(not(windows))]
pub fn format_removable_volume(
    _drive_letter: char,
    _label: &str,
    _expected_bytes: u64,
) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "device SD formatting is only implemented on Windows",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, SeekFrom};

    #[test]
    fn formats_a_mountable_fat32_image() {
        let path = std::env::temp_dir().join(format!("soul-fat32-{}.img", std::process::id()));
        // A 512 MB (sparse) image: large enough that fatfs makes FAT32, small enough to
        // bake quickly (a quick format only writes the boot sector + FATs).
        {
            let f = std::fs::File::create(&path).unwrap();
            f.set_len(512 * 1024 * 1024).unwrap();
        }
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        format_fat32(f, "SOULSD").expect("format the image FAT32");

        // Re-open and mount it back: it must read as FAT32 with an empty root.
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        let fs = fatfs::FileSystem::new(fscommon::BufStream::new(f), fatfs::FsOptions::new())
            .expect("mount the freshly formatted image");
        assert_eq!(fs.fat_type(), fatfs::FatType::Fat32, "it is FAT32");
        assert_eq!(fs.root_dir().iter().count(), 0, "a fresh volume is empty");
        drop(fs);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn safety_checks_refuse_dangerous_targets() {
        let device = 256_000_000_000u64;
        let ok = FormatTarget {
            removable: true,
            is_system: false,
            total_bytes: device,
        };
        assert!(check_format_target(&ok, device).is_ok());

        // The system drive is refused even if it looks removable + matches.
        assert!(
            check_format_target(
                &FormatTarget {
                    is_system: true,
                    ..ok
                },
                device
            )
            .is_err()
        );
        // A fixed (non-removable) drive is refused.
        assert!(
            check_format_target(
                &FormatTarget {
                    removable: false,
                    ..ok
                },
                device
            )
            .is_err()
        );
        // A capacity far from the device (a small unrelated USB stick) is refused.
        assert!(
            check_format_target(
                &FormatTarget {
                    total_bytes: 8_000_000_000,
                    ..ok
                },
                device
            )
            .is_err()
        );
        // Unknown device size (0) skips the capacity match but still needs removable.
        assert!(check_format_target(&ok, 0).is_ok());
    }

    #[test]
    fn label_is_clamped_to_eleven_bytes() {
        assert_eq!(&label_bytes("SoulSD"), b"SOULSD     ");
        assert_eq!(&label_bytes("waytoolonglabelname"), b"WAYTOOLONGL");
        assert_eq!(&label_bytes(""), b"           ");
    }
}
