//! Reproduce, at the public host API, the cover resolution the app's media
//! store performs for a cue-image virtual track: `core_library().path_of(id)`
//! on the id a browse view carries, then the external-cover folder scan.
//!
//! The GUI shows a generated (not real) cover for a cue album even though the
//! `front.png` sits right beside the image. Core's own `soul-audio-media`
//! resolves it; this asserts the HOST hands the store an id that resolves to
//! the image path (so `external_cover` can find the sibling `front.png`),
//! isolating an id-space mismatch between `views()` and `core_library()`.

use std::path::Path;

use soul_player_host::PlayerHandle;

/// A minimal valid 16-bit stereo PCM WAV of `secs` seconds of silence at 44.1k.
fn wav(secs: u32) -> Vec<u8> {
    let rate: u32 = 44_100;
    let channels: u16 = 2;
    let bits: u16 = 16;
    let block_align = channels * bits / 8;
    let byte_rate = rate * u32::from(block_align);
    let frames = rate * secs;
    let data_len = frames * u32::from(block_align);
    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVE");
    v.extend_from_slice(b"fmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&channels.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&byte_rate.to_le_bytes());
    v.extend_from_slice(&block_align.to_le_bytes());
    v.extend_from_slice(&bits.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    v.resize(v.len() + data_len as usize, 0);
    v
}

/// A tiny but real 1x1 PNG (so `cover_bytes` both finds AND could decode it).
const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x00, 0x03, 0x00, 0x01, 0x6E, 0xF8, 0x3F, 0xC5, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn a_cue_virtual_tracks_view_id_resolves_a_path_with_the_sibling_cover() {
    let tmp = tempfile::tempdir().unwrap();
    let album = tmp.path().join("Album");
    let wav_path = album.join("Album.wav");
    write(&wav_path, &wav(3));
    write(
        &album.join("Album.cue"),
        b"PERFORMER \"Test Artist\"\n\
          TITLE \"Cue Split Demo\"\n\
          FILE \"Album.wav\" WAVE\n\
          TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
          TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 00:01:00\n\
          TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 00:02:00\n",
    );
    write(&album.join("front.png"), PNG_1X1);

    // Load the album folder through the SAME synchronous watched-folder path the
    // dev harness (`SOUL_AUDIO_PLAYER_FOLDER` / `autoload_from_env`) uses.
    let handle = PlayerHandle::offline();
    handle.add_folder(&album).expect("add_folder");

    let views = handle.views();
    assert_eq!(
        views.len(),
        3,
        "the cue image must expose 3 virtual tracks: {views:#?}"
    );

    let core = handle
        .core_library()
        .expect("a library is loaded so core_library() is Some");

    for v in &views {
        // EXACTLY what the media store's `retrieve` -> `track_cover` does: resolve
        // the request id's path on the core library, then scan its folder.
        let path = core.path_of(v.id);
        assert_eq!(
            path.as_deref(),
            Some(wav_path.as_path()),
            "core_library().path_of({}) must be the image path for virtual track {:?}; \
             a None/other here is why the store falls back to a generated cover",
            v.id,
            v.title
        );

        // And the host's own cover path (path_of + cover_bytes) must find front.png.
        assert!(
            handle.art(v.id).is_some(),
            "handle.art({}) must resolve the sibling front.png for {:?}",
            v.id,
            v.title
        );
    }
}
