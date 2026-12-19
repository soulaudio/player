//! Bake the Listener's on-SD catalog for a tree the player imported onto the device.
//!
//! The firmware reads a `.soulidx` catalog (SIDX v11) plus an `art.blob` (SART, 1-bpp
//! 200x200 covers) to browse the library quickly and show cover art, rather than
//! walking the FAT tree. This reuses the player's standard scan+bake pipeline
//! (`soul_audio_import::export`) pointed at the device drive AFTER the import copy, so
//! the baked catalog reflects exactly the files present on the device.

use std::path::Path;

/// Scan the music tree at `root` (the device drive) and write the firmware-read catalog
/// under `root/.soulidx/` (`index.sidx` + `art.blob`). The index is baked from the
/// files actually on the device, so it matches the device's own `Artist/Album/file`
/// layout and the covers present there. Blocking: run on a worker thread after the copy
/// completes. Best-effort at the call site (a failure leaves the copied files intact;
/// the device just has no fast index yet, and the firmware falls back to the FAT walk).
pub fn bake_device_catalog(root: &Path) -> std::io::Result<()> {
    soul_audio_import::export(root, root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bakes_catalog_files_with_the_firmware_magics() {
        // An empty-but-readable tree bakes a valid (empty) catalog: this exercises the
        // whole scan -> bake -> write pipeline and the output file layout the firmware
        // reads (`.soulidx/index.sidx` = SIDX, `.soulidx/art.blob` = SART).
        let dir = std::env::temp_dir().join(format!("soul-devcat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        bake_device_catalog(&dir).expect("bake the device catalog");

        let idx =
            std::fs::read(dir.join(".soulidx").join("index.sidx")).expect("index.sidx is written");
        assert!(
            idx.starts_with(b"SIDX"),
            "index.sidx carries the SIDX magic"
        );
        let art =
            std::fs::read(dir.join(".soulidx").join("art.blob")).expect("art.blob is written");
        assert!(art.starts_with(b"SART"), "art.blob carries the SART magic");

        std::fs::remove_dir_all(&dir).ok();
    }
}
