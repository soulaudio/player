//! Bake the Listener's on-SD catalog for a tree the player imported onto the device.
//!
//! The firmware reads a `.soulidx` catalog (SIDX v11) plus an `art.blob` (SART, 1-bpp
//! 200x200 covers) to browse the library quickly and show cover art, rather than
//! walking the FAT tree. This reuses the player's standard scan+bake pipeline
//! (`soul_audio_import::export`) pointed at the device drive AFTER the import copy, so
//! the baked catalog reflects exactly the files present on the device.

use std::collections::HashMap;
use std::path::Path;

use crate::TrackLoudness;

/// Scan the music tree at `root` (the device drive) and write the firmware-read catalog
/// under `root/.soulidx/` (`index.sidx` + `art.blob`). The index is baked from the files
/// actually on the device, so it matches the device's own `Artist/Album/file` layout and
/// the covers present there. Each track whose audio key is in `loudness` is stamped with
/// that measurement, so the device catalog carries loudness (for volume normalization)
/// without re-decoding anything over the slow USB link. Returns how many tracks were
/// stamped. Blocking: run on a worker thread after the copy completes; best-effort at the
/// call site (a failure leaves the copied files intact, the firmware just falls back to
/// the FAT walk).
pub fn bake_device_catalog(
    root: &Path,
    loudness: &HashMap<u64, TrackLoudness>,
) -> std::io::Result<usize> {
    use soul_audio_index::build::{ART_H, ART_W, bake_art, write_index_to};

    let mut input = soul_audio_import::scan(root)?;
    // Stamp the loudness the player already measured onto each scanned track, matched by
    // audio key (content-derived, so a copied file matches its source).
    let mut stamped = 0usize;
    for track in &mut input.tracks {
        if let Some(l) = loudness.get(&track.audio_key) {
            track.loudness = Some((*l).into());
            stamped += 1;
        }
    }

    let (art_blob, album_art_id) = bake_art(&input, ART_W, ART_H);
    let dir = root.join(soul_audio_import::INDEX_DIR);
    std::fs::create_dir_all(&dir)?;
    write_index_to(
        &input,
        &album_art_id,
        &dir.join(soul_audio_import::INDEX_FILE),
    )
    .map_err(|e| std::io::Error::other(format!("bake .soulidx: {e:?}")))?;
    std::fs::write(dir.join(soul_audio_import::ART_FILE), &art_blob)?;
    Ok(stamped)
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

        let stamped = bake_device_catalog(&dir, &HashMap::new()).expect("bake the device catalog");
        assert_eq!(stamped, 0, "an empty tree stamps no loudness");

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
