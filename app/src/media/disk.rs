//! The persistent, content-addressed disk thumb cache and the app-side ThumbHash
//! placeholder. The expensive full decode (a ~700 ms full-JXL scan thumb, a ~170 ms
//! full-res cover) happens once ever: its small downscaled thumb (stored as a quality-85
//! JPEG) and a ~23-byte ThumbHash are written here keyed by a content stamp, so the second
//! view and every later launch decode a tiny JPEG instead of re-decoding the source.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// Compute a ThumbHash (~23 bytes) from straight-alpha (non-premultiplied) RGBA. The
/// `thumbhash` crate refuses an image larger than 100px per side, so the caller passes an
/// already-downscaled thumb (see `MediaCache::persist_thumb`).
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

/// A content-addressed on-disk thumbnail cache. Each entry is `<shard>/<stamp>.thumb`: a tiny
/// header (magic, w, h, hash_len, hash) followed by a quality-85 JPEG of the downscaled thumb.
/// Writes are temp+rename, because multiple decode workers and multiple app instances race on
/// the same key. A corrupt or partial file is ignored (re-decoded), never a panic.
pub(crate) struct DiskThumbCache {
    root: PathBuf,
    budget_bytes: AtomicU64,
    /// Successful writes since the last prune. Every `prune_every` writes the writer (a decode
    /// worker, off the UI thread) runs an opportunistic prune so the budget is enforced as the
    /// cache grows, without a directory walk on every single write.
    puts_since_prune: AtomicU64,
    prune_every: AtomicU64,
}

const MAGIC: &[u8; 4] = b"STH2";
const HEADER_LEN: usize = 4 + 4 + 4 + 2; // magic + w + h + hash_len
/// ~1 GiB. A quality-85 JPEG thumb is ~10-30 KB (vs ~250 KB raw RGBA), so this holds tens of
/// thousands of covers + scans, enough for a large library; `prune` enforces it.
const DEFAULT_BUDGET: u64 = 1024 * 1024 * 1024;
/// Run an opportunistic prune every this-many successful writes.
const PRUNE_EVERY_PUTS: u64 = 128;
/// JPEG quality for the stored thumb: visually indistinguishable at thumb sizes, far smaller
/// than raw RGBA, and a sub-millisecond decode on a hit (negligible beside the avoided source
/// decode). Alpha is dropped (JPEG has none) and restored as opaque on read; album covers and
/// scans are opaque, and the ThumbHash sidecar still carries an approximate alpha.
const JPEG_QUALITY: u8 = 85;

impl DiskThumbCache {
    pub(crate) fn open(root: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&root);
        Self {
            root,
            budget_bytes: AtomicU64::new(DEFAULT_BUDGET),
            puts_since_prune: AtomicU64::new(0),
            prune_every: AtomicU64::new(PRUNE_EVERY_PUTS),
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

    /// Returns `(w, h, rgba, thumbhash)` if a well-formed entry is present. Any inconsistency
    /// (bad magic, truncation, a JPEG that fails to decode, or decoded dimensions that disagree
    /// with the header) is treated as a miss (re-decode), never a panic.
    pub(crate) fn get(&self, stamp: u64) -> Option<(u32, u32, Vec<u8>, Vec<u8>)> {
        let bytes = std::fs::read(self.path_for(stamp)).ok()?;
        let (w, h, hash, jpeg) = parse_entry(&bytes)?;
        let (jw, jh, rgba) = decode_jpeg_rgba(jpeg)?;
        // The stored dimensions must match what the JPEG actually decoded to, or the entry is
        // corrupt and we re-decode the source.
        if jw != w || jh != h {
            return None;
        }
        Some((w, h, rgba, hash))
    }

    /// Decode just the stored ThumbHash to a tiny placeholder RGBA, without decoding the JPEG
    /// thumb. Used to answer the Placeholder tier.
    pub(crate) fn placeholder(&self, stamp: u64) -> Option<(u32, u32, Vec<u8>)> {
        let bytes = std::fs::read(self.path_for(stamp)).ok()?;
        let (_, _, hash, _) = parse_entry(&bytes)?;
        placeholder_rgba(&hash)
    }

    pub(crate) fn put(&self, stamp: u64, w: u32, h: u32, rgba: &[u8], hash: &[u8]) {
        let Some(jpeg) = encode_jpeg(w, h, rgba) else {
            return;
        };
        let path = self.path_for(stamp);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // A per-stamp temp name (not a shared `.tmp`) so concurrent writers of DIFFERENT
        // stamps in the same shard never clobber each other's in-progress file.
        let tmp = path.with_extension("tmp");
        let mut buf = Vec::with_capacity(HEADER_LEN + hash.len() + jpeg.len());
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&w.to_le_bytes());
        buf.extend_from_slice(&h.to_le_bytes());
        buf.extend_from_slice(&(hash.len() as u16).to_le_bytes());
        buf.extend_from_slice(hash);
        buf.extend_from_slice(&jpeg);
        if let Ok(mut f) = std::fs::File::create(&tmp)
            && f.write_all(&buf).is_ok()
            && f.sync_all().is_ok()
        {
            let _ = std::fs::rename(&tmp, &path);
            self.maybe_prune();
            return;
        }
        let _ = std::fs::remove_file(&tmp);
    }

    /// Opportunistic, off-UI-thread prune: the decode worker that just wrote an entry runs a
    /// prune every `prune_every` writes, so a growing cache is kept under budget without a
    /// directory walk on every write.
    fn maybe_prune(&self) {
        let every = self.prune_every.load(Ordering::Relaxed).max(1);
        if self.puts_since_prune.fetch_add(1, Ordering::Relaxed) + 1 >= every {
            self.puts_since_prune.store(0, Ordering::Relaxed);
            self.prune();
        }
    }

    /// Size-capped prune: if total bytes exceed the budget, delete oldest-modified entries
    /// until back under it. Cheap and best-effort; a failed delete just leaves that entry.
    pub(crate) fn prune(&self) {
        let budget = self.budget_bytes.load(Ordering::Relaxed);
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
        if total <= budget {
            return;
        }
        entries.sort_by_key(|(t, _, _)| *t);
        for (_, len, path) in entries {
            if total <= budget {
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
    pub(crate) fn set_budget_for_test(&self, bytes: u64) {
        self.budget_bytes.store(bytes, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn set_prune_every_for_test(&self, n: u64) {
        self.prune_every.store(n, Ordering::Relaxed);
    }
}

/// Parse the fixed header + sidecar hash, returning the trailing JPEG bytes borrowed from the
/// input. Any structural inconsistency is `None`.
fn parse_entry(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>, &[u8])> {
    if bytes.len() < HEADER_LEN || &bytes[0..4] != MAGIC {
        return None;
    }
    let w = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    let h = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let hlen = u16::from_le_bytes(bytes[12..14].try_into().ok()?) as usize;
    let hash = bytes
        .get(HEADER_LEN..HEADER_LEN.checked_add(hlen)?)?
        .to_vec();
    let jpeg = bytes.get(HEADER_LEN + hlen..)?;
    Some((w, h, hash, jpeg))
}

/// Encode straight-alpha RGBA to a quality-85 JPEG, dropping the alpha channel (JPEG has
/// none). `None` if the buffer is too small for the dimensions or the encoder errors.
fn encode_jpeg(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let px = (w as usize).checked_mul(h as usize)?;
    let need = px.checked_mul(4)?;
    if w == 0 || h == 0 || rgba.len() < need {
        return None;
    }
    let mut rgb = Vec::with_capacity(px.checked_mul(3)?);
    for p in rgba[..need].as_chunks::<4>().0 {
        rgb.extend_from_slice(&p[0..3]);
    }
    let mut buf = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, JPEG_QUALITY)
        .encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
        .ok()?;
    Some(buf)
}

/// Decode stored JPEG bytes back to opaque RGBA (alpha restored as 255).
fn decode_jpeg_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg).ok()?;
    let rgba = img.to_rgba8();
    Some((rgba.width(), rgba.height(), rgba.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mean absolute per-channel difference between two equal-length RGBA buffers.
    fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
        assert_eq!(a.len(), b.len());
        let sum: u64 = a
            .iter()
            .zip(b)
            .map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64)
            .sum();
        sum as f64 / a.len() as f64
    }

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
    fn put_then_get_round_trips_to_a_visually_equivalent_thumb() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskThumbCache::open(dir.path().to_path_buf());
        // A smooth gradient: JPEG at q85 reproduces it near-exactly, so the round-trip is
        // visually equivalent (not byte-identical, as it was with raw RGBA).
        let (w, h) = (32u32, 24u32);
        let rgba: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let x = (i % w) as u8;
                let y = (i / w) as u8;
                [x.wrapping_mul(4), y.wrapping_mul(8), 128, 255]
            })
            .collect();
        let hash = vec![1u8, 2, 3, 4];
        cache.put(0xDEAD_BEEF, w, h, &rgba, &hash);
        let (gw, gh, grgba, ghash) = cache.get(0xDEAD_BEEF).expect("hit");
        assert_eq!((gw, gh), (w, h), "dimensions preserved");
        assert_eq!(grgba.len(), (w * h * 4) as usize, "correct size");
        assert_eq!(ghash, hash, "sidecar hash is stored verbatim");
        // Alpha restored as opaque; colour visually equivalent (small JPEG error).
        assert!(
            grgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255),
            "opaque alpha"
        );
        assert!(
            mean_abs_diff(&grgba, &rgba) < 6.0,
            "JPEG round-trip stays visually equivalent: mean diff {}",
            mean_abs_diff(&grgba, &rgba)
        );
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
        // Right magic + a plausible header, but the "JPEG" body is garbage: the decode fails,
        // so this is a miss (re-decode), never a panic.
        let stamp = 0xABCD_1234_5678_9A00u64;
        let path = cache.path_for_test(stamp);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut entry = Vec::new();
        entry.extend_from_slice(MAGIC);
        entry.extend_from_slice(&4u32.to_le_bytes());
        entry.extend_from_slice(&4u32.to_le_bytes());
        entry.extend_from_slice(&0u16.to_le_bytes());
        entry.extend_from_slice(b"not a real jpeg");
        std::fs::write(&path, &entry).unwrap();
        assert!(cache.get(stamp).is_none(), "corrupt JPEG body ignored");
        // Wrong magic (e.g. a v1 raw-RGBA entry from an older build) is ignored.
        let stamp2 = 1u64;
        let p2 = cache.path_for_test(stamp2);
        std::fs::create_dir_all(p2.parent().unwrap()).unwrap();
        std::fs::write(&p2, b"STH1\x04\x00\x00\x00\x04\x00\x00\x00\x00\x00rawrgba").unwrap();
        assert!(cache.get(stamp2).is_none(), "bad/old magic ignored");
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
        let cache = DiskThumbCache::open(dir.path().to_path_buf());
        // Keep the opportunistic in-`put` prune out of the way; this test drives `prune`
        // directly with a controlled budget and controlled mtimes.
        cache.set_prune_every_for_test(u64::MAX);
        let (w, h) = (8u32, 8u32);
        let rgba = vec![7u8; (w * h * 4) as usize];
        let hash = vec![9u8, 9];
        let stamps = [10u64, 20u64, 30u64];
        for s in stamps {
            cache.put(s, w, h, &rgba, &hash);
        }
        // Equal content -> equal (deterministic) JPEG entries, so each file is the same size.
        let one = std::fs::metadata(cache.path_for_test(10)).unwrap().len();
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
        // Budget fits exactly one entry; prune drops the two oldest.
        cache.set_budget_for_test(one);
        cache.prune();
        assert!(cache.get(10).is_none(), "oldest evicted");
        assert!(cache.get(20).is_none(), "second-oldest evicted");
        assert!(cache.get(30).is_some(), "newest survives");
    }

    #[test]
    fn writes_trigger_an_opportunistic_prune_over_budget() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskThumbCache::open(dir.path().to_path_buf());
        let (w, h) = (8u32, 8u32);
        let rgba = vec![7u8; (w * h * 4) as usize];
        let hash = vec![9u8, 9];
        // Seed one entry to learn its on-disk size, then set a budget that fits a single entry
        // and ask for a prune on every subsequent write.
        cache.put(1, w, h, &rgba, &hash);
        let one = std::fs::metadata(cache.path_for_test(1)).unwrap().len();
        cache.set_budget_for_test(one);
        cache.set_prune_every_for_test(1);
        // Each further write pushes over budget and the in-`put` prune pulls it back.
        for s in 2..=6u64 {
            cache.put(s, w, h, &rgba, &hash);
        }
        let remaining: usize = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .flat_map(|shard| std::fs::read_dir(shard.path()).unwrap().flatten())
            .filter(|e| e.path().extension().map(|x| x == "thumb").unwrap_or(false))
            .count();
        assert_eq!(
            remaining, 1,
            "the write-path prune enforced the one-entry budget"
        );
    }
}
