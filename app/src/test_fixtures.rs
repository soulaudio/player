//! Test-only fixture writers for app e2e tests: a minimal real FLAC carrying a
//! VORBIS_COMMENT (mirrors `soul-player-backend`'s private `flac_with_comments`,
//! which every backend scan test uses) and a `put` that writes a file at a
//! `/`-separated relative path, creating its folders.

use std::path::{Path, PathBuf};

/// A FLAC with STREAMINFO (44.1 kHz, stereo, 16-bit, 1 s) and the given
/// `KEY=value` comments, no audio frames: enough for the import + organize tag paths.
pub(crate) fn flac_with_comments(comments: &[&str]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"fLaC");
    v.push(0x00); // STREAMINFO (type 0), not last
    v.extend_from_slice(&[0, 0, 34]);
    let mut si = [0u8; 34];
    let (sr, ch, bps, total): (u32, u32, u32, u64) = (44_100, 2, 16, 44_100);
    si[10] = (sr >> 12) as u8;
    si[11] = (sr >> 4) as u8;
    let (sr_lo, ch_bits) = (((sr & 0xF) as u8) << 4, (((ch - 1) & 0x7) as u8) << 1);
    si[12] = sr_lo | ch_bits | (((bps - 1) >> 4) as u8);
    si[13] = ((((bps - 1) & 0xF) as u8) << 4) | (((total >> 32) & 0xF) as u8);
    si[14] = (total >> 24) as u8;
    si[15] = (total >> 16) as u8;
    si[16] = (total >> 8) as u8;
    si[17] = total as u8;
    v.extend_from_slice(&si);
    let mut vc = Vec::new();
    vc.extend_from_slice(&6u32.to_le_bytes());
    vc.extend_from_slice(b"vendor");
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in comments {
        vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
        vc.extend_from_slice(c.as_bytes());
    }
    v.push(0x84); // last block, type 4 (VORBIS_COMMENT)
    v.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..]);
    v.extend_from_slice(&vc);
    v
}

/// Like [`flac_with_comments`] but also embeds a front-cover PICTURE block (a 1x1
/// JPEG stub), so the album's displayed cover resolves to the EMBEDDED art rather
/// than an external sidecar image. Scans fixtures use this so their external side
/// images (`front.jpg`, booklets, …) are all genuine gallery scans, independent of
/// the header cover, and none is dropped as "the cover" (see
/// `soul_player_host::album_cover_side_index`). Mirrors `soul-player-backend`'s
/// private `flac_with_art` byte layout.
pub(crate) fn flac_with_comments_and_art(comments: &[&str]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"fLaC");
    v.push(0x00); // STREAMINFO (type 0), not last
    v.extend_from_slice(&[0, 0, 34]);
    let mut si = [0u8; 34];
    let (sr, ch, bps, total): (u32, u32, u32, u64) = (44_100, 2, 16, 44_100);
    si[10] = (sr >> 12) as u8;
    si[11] = (sr >> 4) as u8;
    let (sr_lo, ch_bits) = (((sr & 0xF) as u8) << 4, (((ch - 1) & 0x7) as u8) << 1);
    si[12] = sr_lo | ch_bits | (((bps - 1) >> 4) as u8);
    si[13] = ((((bps - 1) & 0xF) as u8) << 4) | (((total >> 32) & 0xF) as u8);
    si[14] = (total >> 24) as u8;
    si[15] = (total >> 16) as u8;
    si[16] = (total >> 8) as u8;
    si[17] = total as u8;
    v.extend_from_slice(&si);
    let mut vc = Vec::new();
    vc.extend_from_slice(&6u32.to_le_bytes());
    vc.extend_from_slice(b"vendor");
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in comments {
        vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
        vc.extend_from_slice(c.as_bytes());
    }
    v.push(0x04); // VORBIS_COMMENT (type 4), not last
    v.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..]);
    v.extend_from_slice(&vc);
    // A minimal front-cover PICTURE: a 1x1 JPEG stub is enough for the tag reader to
    // report an embedded picture (the bytes are never decoded by the scans tests).
    let data = b"\xFF\xD8\xFF\xEE";
    let mut pic = Vec::new();
    pic.extend_from_slice(&3u32.to_be_bytes()); // type 3 = front cover
    let mime = b"image/jpeg";
    pic.extend_from_slice(&(mime.len() as u32).to_be_bytes());
    pic.extend_from_slice(mime);
    pic.extend_from_slice(&0u32.to_be_bytes()); // description length
    pic.extend_from_slice(&1u32.to_be_bytes()); // width
    pic.extend_from_slice(&1u32.to_be_bytes()); // height
    pic.extend_from_slice(&24u32.to_be_bytes()); // colour depth
    pic.extend_from_slice(&0u32.to_be_bytes()); // indexed colours
    pic.extend_from_slice(&(data.len() as u32).to_be_bytes());
    pic.extend_from_slice(data);
    v.push(0x86); // last block, type 6 (PICTURE)
    v.extend_from_slice(&(pic.len() as u32).to_be_bytes()[1..]);
    v.extend_from_slice(&pic);
    v
}

/// Write `bytes` at `root/rel` (`rel` is `/`-separated), creating folders.
pub(crate) fn put(root: &Path, rel: &str, bytes: &[u8]) -> PathBuf {
    let mut p = root.to_path_buf();
    for c in rel.split('/') {
        p.push(c);
    }
    std::fs::create_dir_all(p.parent().expect("rel has a parent")).unwrap();
    std::fs::write(&p, bytes).unwrap();
    p
}
