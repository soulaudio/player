//! The persistent, content-addressed disk thumb cache and the app-side ThumbHash
//! placeholder. The expensive full decode (a ~700 ms full-JXL scan thumb, a ~170 ms
//! full-res cover) happens once ever: its small downscaled RGBA and a ~23-byte ThumbHash
//! are written here keyed by a content stamp, so the second view and every later launch
//! read a tiny file instead of re-decoding the source.

use std::io::Write;
use std::path::PathBuf;

/// Compute a ThumbHash (~23 bytes) from straight-alpha (non-premultiplied) RGBA. The
/// `thumbhash` crate refuses an image larger than 100px per side, so the caller passes an
/// already-downscaled thumb (see `MediaCache::finish`).
pub(crate) fn thumbhash_of(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    thumbhash::rgba_to_thumb_hash(w as usize, h as usize, rgba)
}

/// Decode a ThumbHash back to a tiny RGBA (~32px long edge), the instant blurred
/// placeholder. Returns `None` for a hash the crate cannot parse (e.g. a corrupt sidecar).
pub(crate) fn placeholder_rgba(hash: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    // The crate indexes the first few header bytes unconditionally; guard the obvious
    // too-short case so a truncated hash is a miss, never a panic.
    if hash.len() < 5 {
        return None;
    }
    let (w, h, rgba) = thumbhash::thumb_hash_to_rgba(hash).ok()?;
    Some((w as u32, h as u32, rgba))
}

/// A content-addressed on-disk thumbnail cache. Each entry is `<shard>/<stamp>.thumb`: a
/// tiny header (magic, w, h, hash_len, hash) followed by raw downscaled RGBA. Writes are
/// temp+rename, because multiple decode workers and multiple app instances race on the same
/// key. A corrupt or partial file is ignored (re-decoded), never a panic.
pub(crate) struct DiskThumbCache {
    root: PathBuf,
    budget_bytes: u64,
}

const MAGIC: &[u8; 4] = b"STH1";
const HEADER_LEN: usize = 4 + 4 + 4 + 2; // magic + w + h + hash_len

impl DiskThumbCache {
    pub(crate) fn open(root: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&root);
        Self {
            root,
            budget_bytes: 512 * 1024 * 1024,
        }
    }

    /// Production root: the app's own cache dir (never the shared freedesktop thumbnail dir).
    pub(crate) fn default_root() -> PathBuf {
        dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("soul-player")
            .join("thumbs")
    }

    fn path_for(&self, stamp: u64) -> PathBuf {
        let shard = format!("{:02x}", (stamp & 0xff) as u8);
        self.root.join(shard).join(format!("{stamp:016x}.thumb"))
    }

    /// Returns `(w, h, rgba, thumbhash)` if a well-formed entry is present. Any
    /// inconsistency (bad magic, truncation, a pixel count that disagrees with `w`/`h`,
    /// or dimensions that would overflow) is treated as a miss.
    pub(crate) fn get(&self, stamp: u64) -> Option<(u32, u32, Vec<u8>, Vec<u8>)> {
        let bytes = std::fs::read(self.path_for(stamp)).ok()?;
        if bytes.len() < HEADER_LEN || &bytes[0..4] != MAGIC {
            return None;
        }
        let w = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
        let h = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
        let hlen = u16::from_le_bytes(bytes[12..14].try_into().ok()?) as usize;
        let hash = bytes
            .get(HEADER_LEN..HEADER_LEN.checked_add(hlen)?)?
            .to_vec();
        let rgba = bytes.get(HEADER_LEN + hlen..)?.to_vec();
        // Checked, so an adversarial `w`/`h` from a corrupt file can never overflow+panic.
        let expected = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
        if rgba.len() as u64 != expected {
            return None;
        }
        Some((w, h, rgba, hash))
    }

    /// Decode the stored ThumbHash straight to a tiny placeholder RGBA, without uploading the
    /// full thumb. Used to answer the Placeholder tier.
    pub(crate) fn placeholder(&self, stamp: u64) -> Option<(u32, u32, Vec<u8>)> {
        let (_, _, _, hash) = self.get(stamp)?;
        placeholder_rgba(&hash)
    }

    pub(crate) fn put(&self, stamp: u64, w: u32, h: u32, rgba: &[u8], hash: &[u8]) {
        let path = self.path_for(stamp);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // A per-stamp temp name (not a shared `.tmp`) so concurrent writers of DIFFERENT
        // stamps in the same shard never clobber each other's in-progress file.
        let tmp = path.with_extension("tmp");
        let mut buf = Vec::with_capacity(HEADER_LEN + hash.len() + rgba.len());
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&w.to_le_bytes());
        buf.extend_from_slice(&h.to_le_bytes());
        buf.extend_from_slice(&(hash.len() as u16).to_le_bytes());
        buf.extend_from_slice(hash);
        buf.extend_from_slice(rgba);
        if let Ok(mut f) = std::fs::File::create(&tmp)
            && f.write_all(&buf).is_ok()
            && f.sync_all().is_ok()
        {
            let _ = std::fs::rename(&tmp, &path);
            return;
        }
        let _ = std::fs::remove_file(&tmp);
    }

    /// Size-capped prune: if total bytes exceed the budget, delete oldest-modified entries
    /// until back under it. Cheap and best-effort; a failed delete just leaves that entry.
    pub(crate) fn prune(&self) {
        let mut entries: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
        let mut total: u64 = 0;
        for shard in std::fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten()
        {
            for e in std::fs::read_dir(shard.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                if let Ok(m) = e.metadata() {
                    total += m.len();
                    let t = m.modified().unwrap_or(std::time::UNIX_EPOCH);
                    entries.push((t, m.len(), e.path()));
                }
            }
        }
        if total <= self.budget_bytes {
            return;
        }
        entries.sort_by_key(|(t, _, _)| *t);
        for (_, len, path) in entries {
            if total <= self.budget_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total -= len;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn path_for_test(&self, stamp: u64) -> PathBuf {
        self.path_for(stamp)
    }

    #[cfg(test)]
    pub(crate) fn set_budget_for_test(&mut self, bytes: u64) {
        self.budget_bytes = bytes;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbhash_round_trips_to_a_small_placeholder() {
        // A 16x16 solid-ish RGBA source.
        let (w, h) = (16u32, 16u32);
        let rgba: Vec<u8> = (0..w * h)
            .flat_map(|i| [((i * 7) % 256) as u8, 40, 200, 255])
            .collect();
        let hash = thumbhash_of(&rgba, w, h);
        assert!(
            hash.len() < 40,
            "thumbhash is compact: {} bytes",
            hash.len()
        );
        let (pw, ph, prgba) = placeholder_rgba(&hash).expect("decodes");
        assert!(pw.max(ph) <= 100, "placeholder is tiny");
        assert_eq!(prgba.len(), (pw as usize) * (ph as usize) * 4);
    }

    #[test]
    fn placeholder_rgba_tolerates_a_too_short_hash() {
        assert!(placeholder_rgba(&[]).is_none());
        assert!(placeholder_rgba(&[0, 1, 2]).is_none());
    }

    #[test]
    fn put_then_get_round_trips_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskThumbCache::open(dir.path().to_path_buf());
        let (w, h) = (4u32, 2u32);
        let rgba: Vec<u8> = (0..w * h * 4).map(|i| i as u8).collect();
        let hash = vec![1u8, 2, 3, 4];
        cache.put(0xDEAD_BEEF, w, h, &rgba, &hash);
        let (gw, gh, grgba, ghash) = cache.get(0xDEAD_BEEF).expect("hit");
        assert_eq!((gw, gh), (w, h));
        assert_eq!(grgba, rgba);
        assert_eq!(ghash, hash);
        assert!(cache.get(0x1234).is_none(), "miss on an unknown stamp");
        // No .tmp left behind.
        let shard = dir.path().join(format!("{:02x}", 0xEFu8));
        let leftover: Vec<_> = std::fs::read_dir(shard)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().map(|x| x == "tmp").unwrap_or(false))
            .collect();
        assert!(leftover.is_empty(), "temp file renamed away");
    }

    #[test]
    fn a_corrupt_or_partial_entry_is_ignored_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskThumbCache::open(dir.path().to_path_buf());
        // Garbage with the right magic but absurd dimensions: must return None (re-decode),
        // never panic on an overflowing `w * h * 4`.
        let stamp = 0xABCD_1234_5678_9A00u64;
        let path = cache.path_for_test(stamp);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"STH1\xff\xff\xff\xff not a real entry").unwrap();
        assert!(cache.get(stamp).is_none(), "corrupt entry ignored");
        // Wrong magic is ignored.
        let stamp2 = 1u64;
        let p2 = cache.path_for_test(stamp2);
        std::fs::create_dir_all(p2.parent().unwrap()).unwrap();
        std::fs::write(&p2, vec![0u8; 64]).unwrap();
        assert!(cache.get(stamp2).is_none(), "bad magic ignored");
        // A file shorter than the header is ignored.
        let stamp3 = 2u64;
        let p3 = cache.path_for_test(stamp3);
        std::fs::create_dir_all(p3.parent().unwrap()).unwrap();
        std::fs::write(&p3, b"ST").unwrap();
        assert!(cache.get(stamp3).is_none(), "too-short file ignored");
    }

    #[test]
    fn prune_evicts_oldest_modified_until_under_budget() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = DiskThumbCache::open(dir.path().to_path_buf());
        // Three equal-sized entries: 14-byte header + 2-byte hash + 64-byte rgba = 80 bytes.
        let (w, h) = (4u32, 4u32);
        let rgba = vec![7u8; (w * h * 4) as usize];
        let hash = vec![9u8, 9];
        let stamps = [10u64, 20u64, 30u64];
        for s in stamps {
            cache.put(s, w, h, &rgba, &hash);
        }
        // Give each a distinct, controlled mtime (oldest -> newest) so eviction order is
        // deterministic regardless of the filesystem's timestamp resolution.
        let base = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        for (i, s) in stamps.iter().enumerate() {
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(cache.path_for_test(*s))
                .unwrap();
            f.set_modified(base + std::time::Duration::from_secs(100 * i as u64))
                .unwrap();
        }
        // Budget fits exactly one 80-byte entry; prune drops the two oldest.
        cache.set_budget_for_test(90);
        cache.prune();
        assert!(cache.get(10).is_none(), "oldest evicted");
        assert!(cache.get(20).is_none(), "second-oldest evicted");
        assert!(cache.get(30).is_some(), "newest survives");
    }
}
