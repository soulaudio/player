//! The unified media-loading slice: every image the app shows flows through `MediaCache`.
//! Decoding happens in-app (image crate + jxl-oxide) on a priority pool, sized to the
//! display tier, cached to byte-budgeted memory + a disk thumb cache, with a ThumbHash
//! placeholder and a blur-up crossfade. Enforced by `crate::arch_tests` (Task 4).
#![forbid(unsafe_code)]
#![allow(dead_code)] // consumers/variants land in Tasks 4-7, mirroring scan_art.rs staging.

pub(crate) mod cache;
pub(crate) mod decode;
pub(crate) mod disk;
pub(crate) mod key;
pub(crate) mod pool;

pub(crate) use key::{DisplaySize, MediaKey, Tier};

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use rune::{AppHandle, Image, ImageCache, Waker};
use soul_player_host::{PlayerHandle, generated_cover};

use crate::views::player::BoundedCache;
use cache::ByteLru;
use decode::{Produced, decode_any_rgba};
use key::{target_px, tier_for};
use pool::{PoolHandle, Priority, pool_size};

/// Memory budget for decoded textures (bytes). 160 MB generously covers a scroll window of
/// downscaled thumbs plus a few viewer-size pages.
const MEM_BUDGET: usize = 160 * 1024 * 1024;
const FAILED_CAP: usize = 2048;
/// Decoded ThumbHash placeholder textures, one per source key. Tiny (~32px), so a generous
/// count bound is cheap; separate from `mem` so a placeholder outlives the thumb's eviction.
const PLACEHOLDER_CAP: usize = 8192;

/// A decode finished on the pool, waiting to be pumped into the cache on the UI thread. The
/// trailing `Option<u64>` is the content stamp computed when the request was scheduled, so
/// `finish` can write the Thumb tier to the disk cache under the right key.
type Completion = (MediaKey, Tier, Produced, Option<u64>);

pub(crate) struct MediaFrame {
    pub placeholder: Option<Image>,
    pub full: Option<Image>,
    pub tier: Tier,
    pub alpha: f32,
}

pub(crate) struct MediaCache {
    cache: Option<ImageCache>,
    mem: RefCell<ByteLru<(MediaKey, Tier)>>,
    inflight: RefCell<HashSet<(MediaKey, Tier)>>,
    failed: RefCell<BoundedCache<(MediaKey, Tier), ()>>,
    has_art: RefCell<BoundedCache<u32, bool>>,
    /// Persistent content-addressed thumb cache (decode-once-ever). `None` until `wire`
    /// (production) or `set_disk_root_for_test`; when `None` the module behaves exactly as
    /// the Task-2 skeleton (memory + pool only).
    disk: Option<disk::DiskThumbCache>,
    /// ThumbHash placeholder textures, keyed by source so a placeholder can be returned even
    /// after the full thumb is evicted from `mem` and before a re-decode lands.
    placeholders: RefCell<BoundedCache<MediaKey, Image>>,
    pool: Option<PoolHandle>,
    /// Decodes finished on the pool land here (thread-safe), then `pump` moves them into
    /// `mem`/`failed` on the UI thread. A panicking decode is recovered to `Produced::Failed`
    /// before it reaches the mailbox, so `finish` always runs and a key is never left zombied.
    done: Arc<Mutex<VecDeque<Completion>>>,
    /// Test-only decode override: when set the pool runs this instead of `produce`, so a test can
    /// count decodes (dedup) or force a panic (recovery) against the real pool.
    #[cfg(test)]
    decode_hook: Option<Arc<dyn Fn() -> Produced + Send + Sync>>,
}

impl Default for MediaCache {
    fn default() -> Self {
        Self::new()
    }
}

fn token(key: &(MediaKey, Tier)) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

fn lock_mailbox(
    done: &Mutex<VecDeque<Completion>>,
) -> std::sync::MutexGuard<'_, VecDeque<Completion>> {
    done.lock().unwrap_or_else(|e| e.into_inner())
}

impl MediaCache {
    pub(crate) fn new() -> Self {
        Self {
            cache: None,
            mem: RefCell::new(ByteLru::new(MEM_BUDGET)),
            inflight: RefCell::new(HashSet::new()),
            failed: RefCell::new(BoundedCache::new(FAILED_CAP)),
            has_art: RefCell::new(BoundedCache::new(16_384)),
            disk: None,
            placeholders: RefCell::new(BoundedCache::new(PLACEHOLDER_CAP)),
            pool: None,
            done: Arc::new(Mutex::new(VecDeque::new())),
            #[cfg(test)]
            decode_hook: None,
        }
    }

    pub(crate) fn wire(&mut self, waker: Waker) {
        self.cache = Some(ImageCache::new(waker));
        if self.pool.is_none() {
            self.pool = Some(PoolHandle::new(pool_size()));
        }
        // Open the persistent disk cache at the app's own cache dir. Skipped under `cfg(test)`
        // so unit tests never touch the real cache dir; tests inject a tempdir root via
        // `set_disk_root_for_test`.
        #[cfg(not(test))]
        if self.disk.is_none() {
            self.disk = Some(disk::DiskThumbCache::open(
                disk::DiskThumbCache::default_root(),
            ));
        }
    }

    pub(crate) fn clear(&self) {
        self.mem.borrow_mut().clear();
        *self.placeholders.borrow_mut() = BoundedCache::new(PLACEHOLDER_CAP);
        self.inflight.borrow_mut().clear();
        *self.failed.borrow_mut() = BoundedCache::new(FAILED_CAP);
        lock_mailbox(&self.done).clear();
    }

    /// Whether a track has real art (memoized; `host.art` re-reads tags).
    pub(crate) fn has_art(&self, host: &PlayerHandle, id: u32) -> bool {
        if let Some(v) = self.has_art.borrow().get(&id).copied() {
            return v;
        }
        let v = host.art(id).is_some();
        self.has_art.borrow_mut().insert(id, v);
        v
    }

    pub(crate) fn image(
        &self,
        key: MediaKey,
        host: &PlayerHandle,
        app_handle: Option<AppHandle<crate::State>>,
        want: DisplaySize,
    ) -> MediaFrame {
        let tier = tier_for(want);
        if let Some(img) = self.mem.borrow_mut().get(&(key.clone(), tier)) {
            return MediaFrame {
                placeholder: self.cached_placeholder(&key),
                full: Some(img),
                tier,
                alpha: 1.0,
            };
        }
        // The content stamp keys both the disk lookup and (threaded through the decode) the
        // disk write. Only the Thumb tier is disk-cached, so skip the (possibly byte-fetching)
        // stamp computation for Full.
        let stamp = if tier == Tier::Thumb {
            self.stamp_for(&key, host)
        } else {
            None
        };
        self.resolve(key, tier, host, app_handle, want, stamp)
    }

    /// Resolve a request whose Thumb is not already in memory: try the disk cache, else schedule
    /// a decode. Returns the best frame available now (a disk-served thumb, or a cached
    /// placeholder while the decode runs). Split out so `image_with_stamp_for_test` can drive
    /// the disk + placeholder path with a known stamp and no real byte source.
    fn resolve(
        &self,
        key: MediaKey,
        tier: Tier,
        host: &PlayerHandle,
        app_handle: Option<AppHandle<crate::State>>,
        want: DisplaySize,
        stamp: Option<u64>,
    ) -> MediaFrame {
        if tier == Tier::Thumb
            && let Some(stamp) = stamp
            && let Some(frame) = self.try_disk(&key, tier, stamp)
        {
            return frame;
        }
        if self.failed.borrow().get(&(key.clone(), tier)).is_none()
            && self.inflight.borrow_mut().insert((key.clone(), tier))
        {
            self.schedule(key.clone(), tier, host, app_handle, want, stamp);
        }
        MediaFrame {
            placeholder: self.cached_placeholder(&key),
            full: None,
            tier,
            alpha: 1.0,
        }
    }

    /// A disk hit (Thumb only): upload the stored thumb and decode its ThumbHash sidecar to a
    /// placeholder, both without touching the source. The expensive decode happened once, long
    /// ago, possibly in a previous run.
    fn try_disk(&self, key: &MediaKey, tier: Tier, stamp: u64) -> Option<MediaFrame> {
        let disk = self.disk.as_ref()?;
        let cache = self.cache.as_ref()?;
        let (w, h, rgba, hash) = disk.get(stamp)?;
        let size_bytes = (w as usize) * (h as usize) * 4;
        let img = cache.rgba(w, h, rgba);
        self.mem
            .borrow_mut()
            .insert((key.clone(), tier), img.clone(), size_bytes.max(4));
        let placeholder = self.build_placeholder(key, cache, &hash);
        Some(MediaFrame {
            placeholder,
            full: Some(img),
            tier,
            alpha: 1.0,
        })
    }

    /// Return the cached placeholder texture for a key, building and caching it from `hash` on
    /// the first request. `None` only if the hash cannot be decoded.
    fn build_placeholder(&self, key: &MediaKey, cache: &ImageCache, hash: &[u8]) -> Option<Image> {
        if let Some(img) = self.placeholders.borrow().get(key).cloned() {
            return Some(img);
        }
        let (pw, ph, prgba) = disk::placeholder_rgba(hash)?;
        let img = cache.rgba(pw, ph, prgba);
        self.placeholders
            .borrow_mut()
            .insert(key.clone(), img.clone());
        Some(img)
    }

    fn cached_placeholder(&self, key: &MediaKey) -> Option<Image> {
        self.placeholders.borrow().get(key).cloned()
    }

    /// The content stamp that keys the disk cache per source variant: core's content hash where
    /// it already rides in the key (scans / remote covers), a cheap (size, mtime) mix for a
    /// custom-cover file, or a hash of the embedded cover bytes. `None` for sources that decode
    /// to encoded PNGs (generated covers, the artist avatar fallback), which are not disk-cached.
    fn stamp_for(&self, key: &MediaKey, host: &PlayerHandle) -> Option<u64> {
        match key {
            MediaKey::Scan { stamp, .. } | MediaKey::AlbumCover { stamp, .. } => Some(*stamp),
            MediaKey::CustomCover(path) => {
                let m = std::fs::metadata(path).ok()?;
                let mtime = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as u32)
                    .unwrap_or(0);
                Some(key::mix_stamp(0, m.len(), mtime))
            }
            MediaKey::TrackEmbedded(id) => host.art(*id).map(|c| key::bytes_stamp(&c.bytes)),
            MediaKey::Artist { cover_id, .. } => {
                host.art(*cover_id).map(|c| key::bytes_stamp(&c.bytes))
            }
            MediaKey::Generated(_) => None,
        }
    }

    fn schedule(
        &self,
        key: MediaKey,
        tier: Tier,
        host: &PlayerHandle,
        app_handle: Option<AppHandle<crate::State>>,
        want: DisplaySize,
        stamp: Option<u64>,
    ) {
        let max_px = target_px(tier, want);
        let produce_fn = {
            let key = key.clone();
            let host = host.clone();
            move || produce(&host, &key, max_px, want)
        };
        let Some(pool) = self.pool.as_ref() else {
            // No pool wired (an unwired cache): decode inline, recovering a panic to `Failed`.
            let p = std::panic::catch_unwind(std::panic::AssertUnwindSafe(produce_fn))
                .unwrap_or(Produced::Failed);
            self.finish(key, tier, p, stamp);
            return;
        };
        let ck = (key, tier);
        let tok = token(&ck);
        let done = self.done.clone();
        #[cfg(test)]
        let hook = self.decode_hook.clone();
        pool.submit(
            tok,
            Priority::Visible,
            Box::new(move || {
                // Recover a panicking decode to `Failed` so the key is negatively cached
                // (recoverable), never left in-flight (zombied). The worker also catch_unwinds,
                // as a backstop for a panic outside the decode itself.
                let p = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    #[cfg(test)]
                    if let Some(hook) = &hook {
                        return (**hook)();
                    }
                    produce_fn()
                }))
                .unwrap_or(Produced::Failed);
                lock_mailbox(&done).push_back((ck.0, ck.1, p, stamp));
                // Pump on the UI thread (which also redraws). A headless caller (tests/scenes)
                // has no handle and drives `pump`/`settle` itself; the result just waits.
                if let Some(h) = app_handle {
                    h.update(|s: &mut crate::State, _tx: &mut rune::Tx| s.media.pump());
                }
            }),
        );
    }

    /// Move decodes finished on the pool into `mem`/`failed`. Runs on the UI thread, scheduled by
    /// the decode job via `AppHandle::update` (or called directly by a headless driver).
    pub(crate) fn pump(&self) {
        loop {
            let next = lock_mailbox(&self.done).pop_front();
            match next {
                Some((key, tier, produced, stamp)) => self.finish(key, tier, produced, stamp),
                None => break,
            }
        }
    }

    pub(crate) fn finish(&self, key: MediaKey, tier: Tier, produced: Produced, stamp: Option<u64>) {
        self.inflight.borrow_mut().remove(&(key.clone(), tier));
        let Some(cache) = self.cache.as_ref() else {
            return;
        };
        match produced {
            Produced::Failed => {
                self.failed.borrow_mut().insert((key, tier), ());
            }
            Produced::Encoded {
                bytes,
                mime,
                px,
                scale,
            } => {
                let bytes_len = bytes.len();
                let img = cache.load_mime(bytes, &mime, px, scale);
                self.mem
                    .borrow_mut()
                    .insert((key, tier), img, bytes_len.max(4));
            }
            Produced::Rgba { w, h, rgba } => {
                let size_bytes = (w as usize) * (h as usize) * 4;
                // Decode-once-ever: persist the downscaled Thumb plus a ThumbHash sidecar so the
                // next view (and every later launch) is a sub-ms disk read. The hash is computed
                // from a <=100px copy because the crate refuses anything larger. Encoded results
                // (generated covers) take the `Encoded` arm above and are never disk-cached.
                if tier == Tier::Thumb
                    && let (Some(disk), Some(stamp)) = (self.disk.as_ref(), stamp)
                {
                    let hash = if w.max(h) <= 100 {
                        disk::thumbhash_of(&rgba, w, h)
                    } else {
                        let (tw, th, trgba) = decode::downscale_rgba(w, h, rgba.clone(), 100);
                        disk::thumbhash_of(&trgba, tw, th)
                    };
                    disk.put(stamp, w, h, &rgba, &hash);
                    self.build_placeholder(&key, cache, &hash);
                }
                let img = cache.rgba(w, h, rgba);
                self.mem
                    .borrow_mut()
                    .insert((key, tier), img, size_bytes.max(4));
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn cached(&self, key: MediaKey, tier: Tier) -> Option<Image> {
        self.mem.borrow_mut().get(&(key, tier))
    }

    /// Test-only: point the disk cache at a tempdir (production wires the app cache dir).
    #[cfg(test)]
    pub(crate) fn set_disk_root_for_test(&mut self, root: std::path::PathBuf) {
        self.disk = Some(disk::DiskThumbCache::open(root));
    }

    #[cfg(test)]
    pub(crate) fn disk(&self) -> Option<&disk::DiskThumbCache> {
        self.disk.as_ref()
    }

    /// Test-only: drive the disk + placeholder path with a known stamp and no real byte source.
    #[cfg(test)]
    pub(crate) fn image_with_stamp_for_test(
        &self,
        key: MediaKey,
        tier: Tier,
        stamp: u64,
    ) -> MediaFrame {
        self.resolve(
            key,
            tier,
            &PlayerHandle::offline(),
            None,
            DisplaySize {
                px: 160.0,
                scale: 2.0,
            },
            Some(stamp),
        )
    }

    /// Test-only: drop all decoded thumbs from memory (the placeholder cache is untouched),
    /// emulating LRU eviction so a cached placeholder can be observed without the full thumb.
    #[cfg(test)]
    pub(crate) fn evict_mem_for_test(&self) {
        self.mem.borrow_mut().clear();
    }

    /// Test-only: block until every scheduled decode has landed on the pool and been pumped into
    /// the cache, so a headless test can observe the result deterministically.
    #[cfg(test)]
    pub(crate) fn settle(&self) {
        loop {
            self.pump();
            let idle = self.inflight.borrow().is_empty() && lock_mailbox(&self.done).is_empty();
            if idle {
                return;
            }
            std::thread::yield_now();
        }
    }

    #[cfg(test)]
    pub(crate) fn set_decode_hook(&mut self, hook: Arc<dyn Fn() -> Produced + Send + Sync>) {
        self.decode_hook = Some(hook);
    }

    #[cfg(test)]
    pub(crate) fn clear_decode_hook(&mut self) {
        self.decode_hook = None;
    }
}

/// Off-UI-thread byte fetch + decode per key variant.
fn produce(host: &PlayerHandle, key: &MediaKey, max_px: u32, want: DisplaySize) -> Produced {
    match key {
        MediaKey::TrackEmbedded(id) => match host.art(*id) {
            Some(cover) => decode_any_rgba(&cover.bytes, &cover.mime, max_px),
            None => Produced::Failed,
        },
        MediaKey::Artist { cover_id, seed } => {
            if let Some(cover) = host.art(*cover_id) {
                decode_any_rgba(&cover.bytes, &cover.mime, max_px)
            } else if let Some(seed) = seed {
                Produced::Encoded {
                    bytes: generated_cover::render_png(*seed, max_px),
                    mime: "image/png".into(),
                    px: want.px,
                    scale: want.scale,
                }
            } else {
                Produced::Failed
            }
        }
        MediaKey::CustomCover(path) => match std::fs::read(path) {
            Ok(bytes) => {
                let mime = mime_from_ext(path);
                decode_any_rgba(&bytes, mime, max_px)
            }
            Err(_) => Produced::Failed,
        },
        MediaKey::Generated(seed) => Produced::Encoded {
            bytes: generated_cover::render_png(*seed, max_px),
            mime: "image/png".into(),
            px: want.px,
            scale: want.scale,
        },
        MediaKey::Scan { .. } | MediaKey::AlbumCover { .. } => {
            produce_remote(host, key, max_px, want)
        }
    }
}

fn produce_remote(
    _host: &PlayerHandle,
    _key: &MediaKey,
    _max_px: u32,
    _want: DisplaySize,
) -> Produced {
    // Scan + remote cover byte-fetch lands in Task 5 / Task 7.
    Produced::Failed
}

fn mime_from_ext(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => "image/jpeg",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn want() -> DisplaySize {
        DisplaySize {
            px: 160.0,
            scale: 2.0,
        }
    }

    #[test]
    fn generated_key_decodes_on_the_pool_and_memoizes() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let host = PlayerHandle::offline();
        // First call schedules the decode on the pool; `settle` lands it in the cache.
        let _ = media.image(MediaKey::Generated(42), &host, None, want());
        media.settle();
        let hit = media
            .cached(MediaKey::Generated(42), Tier::Thumb)
            .expect("decoded on the pool");
        assert!(hit.wait().is_ok(), "generated cover produces real pixels");
        // Second call is a pure memory hit (same handle id).
        let frame = media.image(MediaKey::Generated(42), &host, None, want());
        assert_eq!(
            frame.full.unwrap().id(),
            hit.id(),
            "memory hit shares the handle"
        );
    }

    #[test]
    fn a_failed_source_is_remembered_not_retried() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let host = PlayerHandle::offline();
        // An art-less track id on an offline host -> host.art is None -> Failed.
        let _ = media.image(MediaKey::TrackEmbedded(999), &host, None, want());
        media.settle();
        assert!(
            media
                .cached(MediaKey::TrackEmbedded(999), Tier::Thumb)
                .is_none()
        );
        assert!(
            media.inflight.borrow().is_empty(),
            "a resolved decode leaves nothing in-flight"
        );
        assert!(
            media
                .failed
                .borrow()
                .get(&(MediaKey::TrackEmbedded(999), Tier::Thumb))
                .is_some(),
            "the failure is negatively cached"
        );
        // A second call neither reschedules nor re-marks the key in-flight.
        let _ = media.image(MediaKey::TrackEmbedded(999), &host, None, want());
        assert!(
            media.inflight.borrow().is_empty(),
            "the negative cache prevents a retry"
        );
    }

    #[test]
    fn concurrent_requests_dedup_to_one_decode_on_the_pool() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        media.set_decode_hook(Arc::new(move || {
            c.fetch_add(1, Ordering::Relaxed);
            Produced::Rgba {
                w: 2,
                h: 2,
                rgba: vec![9u8; 16],
            }
        }));
        let host = PlayerHandle::offline();
        let key = MediaKey::Generated(7);
        // Two requests for the same (key,tier) before the first lands: exactly ONE decode.
        let f1 = media.image(key.clone(), &host, None, want());
        let f2 = media.image(key.clone(), &host, None, want());
        assert!(
            f1.full.is_none() && f2.full.is_none(),
            "neither tier is ready synchronously"
        );
        media.settle();
        assert_eq!(
            count.load(Ordering::Relaxed),
            1,
            "one decode served two concurrent requests"
        );
        assert!(
            media.cached(key, Tier::Thumb).is_some(),
            "both requests observe the decoded texture"
        );
    }

    #[test]
    fn a_panicking_decode_recovers_without_zombying_the_key_or_killing_the_pool() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let host = PlayerHandle::offline();
        let key = MediaKey::Generated(1);
        media.set_decode_hook(Arc::new(|| panic!("decode boom")));
        let _ = media.image(key.clone(), &host, None, want());
        media.settle();
        assert!(
            media.inflight.borrow().is_empty(),
            "a panicking decode is not left in-flight (zombied)"
        );
        assert!(
            media
                .failed
                .borrow()
                .get(&(key.clone(), Tier::Thumb))
                .is_some(),
            "a panicking decode is negatively cached, so it is recoverable not wedged"
        );
        // The worker survived the panic: a later real decode still lands.
        media.clear_decode_hook();
        let key2 = MediaKey::Generated(2);
        let _ = media.image(key2.clone(), &host, None, want());
        media.settle();
        assert!(
            media.cached(key2, Tier::Thumb).is_some(),
            "the pool still decodes after a panic"
        );
    }

    #[test]
    fn a_disk_hit_skips_decode_and_serves_a_placeholder() {
        let tmp = tempfile::tempdir().unwrap();
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        media.set_disk_root_for_test(tmp.path().to_path_buf());
        // Seed the disk cache directly: an 8x8 thumb + its thumbhash under a known stamp.
        let (w, h) = (8u32, 8u32);
        let rgba: Vec<u8> = (0..w * h * 4).map(|i| (i % 255) as u8).collect();
        let hash = disk::thumbhash_of(&rgba, w, h);
        let stamp = key::bytes_stamp(b"seed-bytes");
        media.disk().unwrap().put(stamp, w, h, &rgba, &hash);
        // A key resolved to that stamp comes back from disk with a placeholder, no decode.
        let frame = media.image_with_stamp_for_test(MediaKey::Generated(7), Tier::Thumb, stamp);
        assert!(frame.full.is_some(), "served from disk, not decoded");
        assert!(
            frame.placeholder.is_some(),
            "thumbhash placeholder available"
        );
    }

    #[test]
    fn disk_cache_survives_a_fresh_media_cache_and_skips_the_second_decode() {
        let tmp = tempfile::tempdir().unwrap();
        let disk_root = tmp.path().join("thumbs");
        // A real file so `stamp_for(CustomCover)` has a (size, mtime) to hash; its bytes are
        // never actually decoded because the decode is hooked.
        let cover = tmp.path().join("cover.bin");
        std::fs::write(&cover, b"not-actually-decoded").unwrap();
        let key = MediaKey::CustomCover(cover.clone());
        let decodes = Arc::new(AtomicUsize::new(0));

        let rgba_hook = {
            let decodes = decodes.clone();
            move || {
                decodes.fetch_add(1, Ordering::Relaxed);
                Produced::Rgba {
                    w: 8,
                    h: 8,
                    rgba: vec![5u8; 8 * 8 * 4],
                }
            }
        };

        // First cache: cold. The decode runs once and writes the disk entry + sidecar.
        {
            let mut media = MediaCache::new();
            media.wire(std::sync::Arc::new(|| {}));
            media.set_disk_root_for_test(disk_root.clone());
            media.set_decode_hook(Arc::new(rgba_hook.clone()));
            let _ = media.image(key.clone(), &PlayerHandle::offline(), None, want());
            media.settle();
            assert!(
                media.cached(key.clone(), Tier::Thumb).is_some(),
                "decoded and cached in memory"
            );
        }
        assert_eq!(
            decodes.load(Ordering::Relaxed),
            1,
            "exactly one cold decode"
        );

        // Second cache (simulated restart): same disk root. The disk hit serves the thumb and
        // placeholder WITHOUT invoking the decoder again.
        {
            let mut media = MediaCache::new();
            media.wire(std::sync::Arc::new(|| {}));
            media.set_disk_root_for_test(disk_root.clone());
            media.set_decode_hook(Arc::new(rgba_hook.clone()));
            let frame = media.image(key.clone(), &PlayerHandle::offline(), None, want());
            assert!(frame.full.is_some(), "served from disk on a fresh cache");
            assert!(
                frame.placeholder.is_some(),
                "placeholder from the disk sidecar"
            );
        }
        assert_eq!(
            decodes.load(Ordering::Relaxed),
            1,
            "the second request read disk and never re-decoded the source"
        );
    }

    #[test]
    fn image_serves_a_cached_placeholder_before_the_full_thumb() {
        let tmp = tempfile::tempdir().unwrap();
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        media.set_disk_root_for_test(tmp.path().to_path_buf());
        // Seed a disk entry and take one disk hit, which caches the placeholder texture.
        let (w, h) = (8u32, 8u32);
        let rgba: Vec<u8> = (0..w * h * 4).map(|i| (i % 255) as u8).collect();
        let hash = disk::thumbhash_of(&rgba, w, h);
        let stamp = key::bytes_stamp(b"ph-seed");
        media.disk().unwrap().put(stamp, w, h, &rgba, &hash);
        let key = MediaKey::Generated(7);
        let seeded = media.image_with_stamp_for_test(key.clone(), Tier::Thumb, stamp);
        assert!(
            seeded.placeholder.is_some(),
            "disk hit caches the placeholder"
        );
        // Evict the uploaded thumb, emulating memory pressure while the placeholder persists.
        media.evict_mem_for_test();
        // A plain request: the full thumb is gone and a decode is scheduled, but the cached
        // placeholder is returned immediately so the UI shows it before the thumb re-arrives.
        let frame = media.image(key, &PlayerHandle::offline(), None, want());
        assert!(frame.full.is_none(), "the thumb is not ready yet");
        assert!(
            frame.placeholder.is_some(),
            "the placeholder is shown before the thumb"
        );
    }
}
