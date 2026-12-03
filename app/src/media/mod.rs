//! The unified media-loading slice: every image the app shows flows through `MediaCache`.
//! Decoding happens in-app (image crate + the `jxl` crate) on a priority pool, sized to the
//! display tier, cached to byte-budgeted memory + a disk thumb cache, with a ThumbHash
//! placeholder and a blur-up crossfade. Enforced by `crate::arch_tests` (Task 4).
#![forbid(unsafe_code)]

pub(crate) mod cache;
pub(crate) mod decode;
pub(crate) mod disk;
pub(crate) mod key;
pub(crate) mod pool;

pub(crate) use key::{DisplaySize, MediaKey, Tier};

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, Mutex};

use rune::{AppHandle, Image, ImageCache, Waker};
use soul_player_host::{AlbumUidRef, ImageFormat, PlayerHandle, generated_cover};

use crate::scans::ScanItem;
use crate::views::player::BoundedCache;
use cache::ByteLru;
use decode::{Produced, decode_any_rgba};
use key::{disk_stamp, mix_stamp, size_bucket, target_px, tier_for};
use pool::{PoolHandle, Priority, pool_size};

/// Memory budget for decoded textures (bytes). 160 MB generously covers a scroll window of
/// downscaled thumbs plus a few viewer-size pages. `pub(crate)` so the perf suite's churn bench
/// (`perf::load::bench_nightly_load_decode_churn`) can derive its budget-cap assertion from the
/// real constant instead of duplicating its value by hand.
pub(crate) const MEM_BUDGET: usize = 160 * 1024 * 1024;
const FAILED_CAP: usize = 2048;
/// Decoded ThumbHash placeholder textures, one per source key. Tiny (~32px), so a generous
/// count bound is cheap; separate from `mem` so a placeholder outlives the thumb's eviction.
const PLACEHOLDER_CAP: usize = 8192;
/// Memoized content stamps per source key, so `image` does not re-read tags / re-stat a file
/// every frame while a cover is pending (the disk key then folds the size bucket in per call).
const STAMP_CAP: usize = 16_384;
/// Bound for the scan-format side table, matching the other per-key caches so it cannot grow
/// without end across a long browse of many distinct scans.
const SCAN_FORMAT_CAP: usize = 16_384;
/// Bound for the confirmed-art-presence table (`id -> has embedded art`), matching the other
/// per-id caches so a long browse of a huge library cannot grow it without end.
const ART_PRESENT_CAP: usize = 16_384;

/// A size-aware cache slot: the source key, its tier, and the resolution bucket (128/256/512,
/// the same buckets as the disk key, `key::size_bucket`). Folding the bucket in means a 32px
/// tile and a 176px hero of the SAME source no longer collide on one slot (the first decode
/// would otherwise pin the resolution and serve the small thumb for the large request).
type CacheKey = (MediaKey, Tier, u32);

/// Three dominant cover colours (sRGB, 0..=255), darkest to lightest. Extracted from a cover's
/// ThumbHash; drives the Now Playing page's ambient gradient.
pub(crate) type CoverPalette = [[u8; 3]; 3];

/// The grain tile is sized to the backdrop's DEVICE pixels so it draws ~1:1 (see [`make_grain`]):
/// its side is the backdrop's larger device dimension, bucketed to `GRAIN_BUCKET` (so routine
/// resizes reuse the tile), and clamped to `[GRAIN_MIN, GRAIN_MAX]`. The max bounds memory (a
/// `GRAIN_MAX`² RGBA tile) and keeps it above the 1024 pixel atlas so it gets its own standalone
/// GPU page (never evicting cover thumbs); beyond it the tile mildly magnifies on huge HiDPI panes.
const GRAIN_MIN: u32 = 512;
const GRAIN_MAX: u32 = 2048;
const GRAIN_BUCKET: u32 = 256;

/// Spreads the (small) high-pass residual across the alpha range so the grain is visible before the
/// backdrop's overlay opacity scales it. Clamped to [0, 1] after.
const GRAIN_SPREAD: f32 = 1.5;

/// Integer hash -> [0, 1): cheap deterministic per-pixel white noise.
fn grain_hash(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32)
        .wrapping_mul(0x1657_4b0d)
        .wrapping_add((y as u32).wrapping_mul(0x2a9d_2b57))
        .wrapping_add(seed.wrapping_mul(0x68e3_1da4));
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297a_2d39);
    h ^= h >> 15;
    (h & 0x00ff_ffff) as f32 / 16_777_216.0
}

/// Build the film-grain tile at `dim`² texels, sized by the caller to the backdrop's DEVICE pixels
/// so it draws ~1:1 (stretching is what made earlier grain soft and oversized on HiDPI). The look
/// is BLUE NOISE, the modern grainy-gradient fix for "clumpy": start from white noise, then HIGH-PASS
/// it (subtract each pixel's 8-neighbour mean). Removing the local mean strips the low frequencies
/// that make white noise clump into random dense/sparse patches, leaving an even, fine stipple whose
/// amplitude is bell-shaped (most pixels near zero, a few strong) -> subtle, not chunky. `dark` picks
/// a THEME-ADAPTIVE single polarity: light specks over a dark backdrop, dark specks over a light one
/// (cleaner than black specks muddying a dark wash); `|residual|` -> alpha, so plain src-over alpha
/// (rune has no blend modes) textures without greying. The overlay opacity sets the final strength.
fn make_grain(dim: u32, dark: bool) -> rune::Pixels {
    let d = dim as usize;
    let n = d * d;
    // White-noise field in [0, 1], then high-pass it below.
    let mut w = vec![0f32; n];
    for (i, v) in w.iter_mut().enumerate() {
        *v = grain_hash((i % d) as i32, (i / d) as i32, 0x9e37_79b9);
    }
    let di = d as i32;
    // Toroidal fetch, so the tile has no edge seam.
    let at = |x: i32, y: i32| w[(y.rem_euclid(di) as usize) * d + x.rem_euclid(di) as usize];
    let rgb = if dark { 255u8 } else { 0u8 };
    let mut rgba = vec![0u8; n * 4];
    let (chunks, _) = rgba.as_chunks_mut::<4>();
    for (i, px) in chunks.iter_mut().enumerate() {
        let (x, y) = ((i % d) as i32, (i / d) as i32);
        // High-pass = centre minus the mean of its 8 neighbours (a 3x3 Laplacian-of-mean).
        let neigh = at(x - 1, y - 1)
            + at(x, y - 1)
            + at(x + 1, y - 1)
            + at(x - 1, y)
            + at(x + 1, y)
            + at(x - 1, y + 1)
            + at(x, y + 1)
            + at(x + 1, y + 1);
        let hp = w[i] - neigh / 8.0;
        let a = ((hp * GRAIN_SPREAD).abs().min(1.0) * 255.0) as u8;
        *px = [rgb, rgb, rgb, a];
    }
    let pixels = rune::Pixels::new();
    pixels.set(dim, dim, rgba);
    pixels
}

/// Extract three dominant colours from a small sRGB RGBA buffer (a decoded ThumbHash) by k-means.
/// Deterministic (luminance-spread init, fixed iterations), returned darkest-first.
fn palette_from_rgba(rgba: &[u8]) -> CoverPalette {
    let (pixels, _) = rgba.as_chunks::<4>();
    let px: Vec<[f32; 3]> = pixels
        .iter()
        .filter(|c| c[3] > 24)
        .map(|c| [f32::from(c[0]), f32::from(c[1]), f32::from(c[2])])
        .collect();
    let lum = |p: &[f32; 3]| 0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2];
    if px.is_empty() {
        return [[32, 32, 40], [56, 56, 68], [92, 92, 108]];
    }
    let mut order: Vec<usize> = (0..px.len()).collect();
    order.sort_by(|&a, &b| lum(&px[a]).total_cmp(&lum(&px[b])));
    let mut cen = [
        px[order[order.len() / 6]],
        px[order[order.len() / 2]],
        px[order[order.len() * 5 / 6]],
    ];
    for _ in 0..8 {
        let mut sum = [[0.0f32; 3]; 3];
        let mut cnt = [0u32; 3];
        for p in &px {
            let best = cen
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    let da: f32 = a.iter().zip(p).map(|(x, y)| (x - y).powi(2)).sum();
                    let db: f32 = b.iter().zip(p).map(|(x, y)| (x - y).powi(2)).sum();
                    da.total_cmp(&db)
                })
                .map_or(0, |(k, _)| k);
            for (s, &v) in sum[best].iter_mut().zip(p) {
                *s += v;
            }
            cnt[best] += 1;
        }
        for (k, c) in cen.iter_mut().enumerate() {
            if cnt[k] > 0 {
                for (cc, &s) in c.iter_mut().zip(&sum[k]) {
                    *cc = s / cnt[k] as f32;
                }
            }
        }
    }
    cen.sort_by(|a, b| lum(a).total_cmp(&lum(b)));
    cen.map(|c| c.map(|v| v.clamp(0.0, 255.0) as u8))
}

/// The canonical set of resolution buckets, for enumerating a key's slots in `forget_path`.
const BUCKETS: [u32; 3] = [128, 256, 512];

/// The bucket a request folds to (shared by the memory key and the disk key, so a memory entry
/// and its disk entry agree on size granularity).
fn cache_bucket(tier: Tier, want: DisplaySize) -> u32 {
    size_bucket(target_px(tier, want))
}

/// A decode finished on the pool, waiting to be pumped into the cache on the UI thread. The
/// disk write already happened off the UI thread in the worker; `Option<Vec<u8>>` is the
/// ThumbHash sidecar it produced (so `finish` builds the placeholder without re-hashing or
/// touching disk), and the trailing `Option<u64>` is the CONTENT stamp the decode was scheduled
/// for, so `finish` can DROP a completion whose source was replaced under it (see the guard).
type Completion = (CacheKey, Produced, Option<Vec<u8>>, Option<u64>);

pub(crate) struct MediaFrame {
    /// The ThumbHash placeholder texture (a disk entry's sidecar), shown instantly while the
    /// real tier decodes; `None` when no placeholder is cached yet.
    pub placeholder: Option<Image>,
    /// The best ready tier (a disk- or memory-served Thumb, or a Full), or `None` while it
    /// decodes (the view draws its neutral skeleton).
    pub full: Option<Image>,
}

impl MediaFrame {
    fn new(full: Option<Image>, placeholder: Option<Image>) -> Self {
        Self { placeholder, full }
    }
}

pub(crate) struct MediaCache {
    cache: Option<ImageCache>,
    mem: RefCell<ByteLru<CacheKey>>,
    inflight: RefCell<HashSet<CacheKey>>,
    failed: RefCell<BoundedCache<CacheKey, ()>>,
    /// Persistent content-addressed thumb cache (decode-once-ever). `None` until `wire`
    /// (production) or `set_disk_root_for_test`; when `None` the module behaves exactly as
    /// the Task-2 skeleton (memory + pool only). `Arc` so a decode worker can write + prune it
    /// off the UI thread (it has no interior-mutable state beyond atomics).
    disk: Option<Arc<disk::DiskThumbCache>>,
    /// ThumbHash placeholder textures, keyed per size slot (each disk entry's sidecar is its own
    /// hash), so a placeholder survives the full thumb's eviction and re-decode.
    placeholders: RefCell<BoundedCache<CacheKey, Image>>,
    /// Three dominant colours (sRGB) extracted from each cover's ThumbHash, keyed by `MediaKey`
    /// (size-independent). Drives the Now Playing page's ambient gradient. Filled lazily when a
    /// placeholder is built (so it rides the decode the cover already does).
    palettes: RefCell<BoundedCache<MediaKey, CoverPalette>>,
    /// Film-grain tile for the Now Playing backdrop, built on demand sized to the backdrop's
    /// DEVICE pixels (so it draws ~1:1 and stays crisp, see [`make_grain`]) and cached by that
    /// side length: `(dim, tile)`. Regenerated only when the bucketed device size changes (a
    /// resize crossing a `GRAIN_BUCKET` boundary), reused as a cheap `Pixels` clone otherwise;
    /// `None` until the backdrop first paints, so tests that never open Now Playing pay nothing.
    /// Keyed `(dim, dark)` since the tile's speck colour is theme-adaptive (light on dark bg, dark
    /// on light).
    grain: RefCell<Option<(u32, bool, rune::Pixels)>>,
    /// Memoized content stamp per source key (size-INDEPENDENT, so keyed by `MediaKey` alone, not
    /// bucketed: folding size in here would re-read tags per display size and defeat the
    /// no-per-frame-tag-read goal). Keeps `image` off the tag parser / filesystem on every frame a
    /// cover is pending (`None` is cached too) and is the staleness reference `finish` compares to.
    stamps: RefCell<BoundedCache<MediaKey, Option<u64>>>,
    /// The catalog `ImageFormat` of each scan side, remembered by `scan_image` so the off-thread
    /// `produce_scan` can route a LOCAL original to the right decoder (the `jxl` crate vs the image
    /// crate) without threading the format into the hashed `MediaKey::Scan`. Keyed by the scan's
    /// identity `(source_uid, album_uid, index)`. Bounded like its sibling caches: `schedule` reads
    /// the format synchronously and captures it BY VALUE into the decode closure BEFORE the job
    /// reaches the pool, so an eviction can never strand a scheduled decode; a re-requested visible
    /// cell simply re-inserts its format.
    scan_formats: RefCell<BoundedCache<(u64, u32, u32), Option<ImageFormat>>>,
    /// CONFIRMED embedded-art presence per track / cover id, learned as a byproduct of a cover
    /// decode on the worker (`produce` already reads `host.art(id)`; it records whether it found a
    /// real embedded picture or fell back to the generated cover). Thread-shared (`Arc<Mutex>`) so
    /// the decode WORKER writes it off the UI thread; the UI thread only ever READS it, non-
    /// blocking, via `art_present_cached` (used by playlist-cover classification). `None` (absent)
    /// until the id's cover has decoded once. Bounded like its sibling caches.
    art_present: Arc<Mutex<BoundedCache<u32, bool>>>,
    pool: Option<PoolHandle>,
    /// Decodes finished on the pool land here (thread-safe), then `pump` moves them into
    /// `mem`/`failed` on the UI thread. A panicking decode is recovered to `Produced::Failed`
    /// before it reaches the mailbox, so `finish` always runs and a key is never left zombied.
    done: Arc<Mutex<VecDeque<Completion>>>,
    /// Bumped on the UI thread each time `finish` lands a new cover tier (a Thumb / Full / its
    /// ThumbHash placeholder). A MEMOIZED view that paints covers (the sidebar queue rail, which
    /// reuses each row's built subtree while the queue is unchanged) folds this into its row
    /// version, so a cover that decodes AFTER the row was first built still streams in: the bump
    /// invalidates the memo once and the row rebuilds to the sharper tier. A `MediaFrame` is a
    /// snapshot (`full`/`placeholder` are the tiers ready when `image` was called), so without
    /// this a memoized row would freeze at its build-time tier. UI-thread only (`finish` runs via
    /// `pump`), so a plain `Cell`.
    generation: Cell<u64>,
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

fn token(key: &CacheKey) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

fn lock_mailbox(
    done: &Mutex<VecDeque<Completion>>,
) -> std::sync::MutexGuard<'_, VecDeque<Completion>> {
    done.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_art(
    art: &Mutex<BoundedCache<u32, bool>>,
) -> std::sync::MutexGuard<'_, BoundedCache<u32, bool>> {
    art.lock().unwrap_or_else(|e| e.into_inner())
}

/// The id a cover decode's art-presence is recorded against: the track id for an embedded cover,
/// the cover-track id for an artist avatar. `None` for the sources that carry no embedded-picture
/// question (scans, remote album covers, custom-cover files, generated covers).
fn art_id_of(key: &MediaKey) -> Option<u32> {
    match key {
        MediaKey::TrackEmbedded { id, .. } => Some(*id),
        MediaKey::Artist { cover_id, .. } => Some(*cover_id),
        _ => None,
    }
}

impl MediaCache {
    pub(crate) fn new() -> Self {
        Self {
            cache: None,
            mem: RefCell::new(ByteLru::new(MEM_BUDGET)),
            inflight: RefCell::new(HashSet::new()),
            failed: RefCell::new(BoundedCache::new(FAILED_CAP)),
            disk: None,
            placeholders: RefCell::new(BoundedCache::new(PLACEHOLDER_CAP)),
            palettes: RefCell::new(BoundedCache::new(PLACEHOLDER_CAP)),
            grain: RefCell::new(None),
            stamps: RefCell::new(BoundedCache::new(STAMP_CAP)),
            scan_formats: RefCell::new(BoundedCache::new(SCAN_FORMAT_CAP)),
            art_present: Arc::new(Mutex::new(BoundedCache::new(ART_PRESENT_CAP))),
            pool: None,
            done: Arc::new(Mutex::new(VecDeque::new())),
            generation: Cell::new(0),
            #[cfg(test)]
            decode_hook: None,
        }
    }

    /// A counter bumped whenever a cover tier lands in the cache ([`generation`](Self::generation)).
    /// A memoized cover-painting view folds this into its row version so a cover that decodes after
    /// a row was built still streams in (the row rebuilds once on the bump). Stable while nothing
    /// decodes, so a steady playback tick over an unchanged queue does no row rebuilding.
    pub(crate) fn art_generation(&self) -> u64 {
        self.generation.get()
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
            self.disk = Some(Arc::new(disk::DiskThumbCache::open(
                disk::DiskThumbCache::default_root(),
            )));
            // Enforce the budget once at startup (e.g. a previous run grew it over budget and
            // this run is all hits), off the UI thread on the decode pool.
            if let (Some(pool), Some(disk)) = (self.pool.as_ref(), self.disk.clone()) {
                pool.submit(0, Priority::Idle, Box::new(move || disk.prune()));
            }
        }
    }

    /// The CONFIRMED embedded-art presence for a track / cover id, or `None` until that id's cover
    /// has decoded once. A pure, NON-BLOCKING cache read on the UI thread (a mutex lock over a tiny
    /// map, no file or tag I/O). The worker records it during the cover decode (`produce` already
    /// reads `host.art(id)`), so the answer becomes available a frame or two after a cover is first
    /// requested.
    pub(crate) fn art_present_cached(&self, id: u32) -> Option<bool> {
        lock_art(&self.art_present).get(&id).copied()
    }

    /// Non-blocking art-presence for playlist-cover classification (replaces the old blocking
    /// `has_art` probe): the CONFIRMED answer if this id's cover has decoded, else `false` AFTER
    /// scheduling that decode (the same tile the playlist will show, at `want`) so the real answer
    /// arrives on a later frame. The contract the caller relies on: an art-less playlist classifies
    /// as `Placeholder` and stays there (every candidate is confirmed art-less); an arted playlist
    /// shows the placeholder for a frame or two, then refines to its real Single / Mosaic once the
    /// covers confirm art. A wrong cover is NEVER shown on the strength of a guess, and the UI
    /// thread never blocks on a tag read.
    pub(crate) fn art_confirmed(
        &self,
        host: &PlayerHandle,
        app_handle: Option<AppHandle<crate::State>>,
        id: u32,
        seed: Option<u64>,
        want: DisplaySize,
    ) -> bool {
        if let Some(known) = self.art_present_cached(id) {
            return known;
        }
        // Not yet known: ensure the cover decode is scheduled (so the worker learns + records the
        // answer), and classify as "no art yet" for now.
        let _ = self.image(MediaKey::TrackEmbedded { id, seed }, host, app_handle, want);
        false
    }

    /// Drop every cached tier of a custom-cover file so the next request re-reads and
    /// re-decodes it. A playlist's custom cover is overwritten in place at the SAME path
    /// (`PlaylistStore::set_custom_cover`), so the in-memory entry (keyed by path, not
    /// content) would otherwise keep serving the stale decode after a same-extension
    /// replace. Mirrors the old `ArtCache::forget_path`. The disk entry (keyed by the new
    /// file's size+mtime) differs from the stale one, so it is not re-read.
    pub(crate) fn forget_path(&self, path: &Path) {
        let key = MediaKey::CustomCover(path.to_path_buf());
        self.stamps.borrow_mut().remove(&key);
        // Cancel any still-queued decode for this key (the pool skips a cancelled job before it
        // runs). A decode already RUNNING cannot be cancelled, so the staleness guard in `finish`
        // is the backstop: it drops a completion whose content stamp no longer matches.
        let in_flight: Vec<CacheKey> = self
            .inflight
            .borrow()
            .iter()
            .filter(|(k, _, _)| *k == key)
            .cloned()
            .collect();
        {
            let mut inflight = self.inflight.borrow_mut();
            for ck in &in_flight {
                if let Some(pool) = self.pool.as_ref() {
                    pool.cancel(token(ck));
                }
                inflight.remove(ck);
            }
        }
        for tier in [Tier::Placeholder, Tier::Thumb, Tier::Full] {
            for &bucket in &BUCKETS {
                let ck = (key.clone(), tier, bucket);
                self.mem.borrow_mut().remove(&ck);
                self.failed.borrow_mut().remove(&ck);
                self.placeholders.borrow_mut().remove(&ck);
            }
        }
    }

    pub(crate) fn image(
        &self,
        key: MediaKey,
        host: &PlayerHandle,
        app_handle: Option<AppHandle<crate::State>>,
        want: DisplaySize,
    ) -> MediaFrame {
        let tier = tier_for(want);
        let bucket = cache_bucket(tier, want);
        let ck = (key.clone(), tier, bucket);
        if let Some(img) = self.mem.borrow_mut().get(&ck) {
            return MediaFrame::new(Some(img), self.cached_placeholder(&ck));
        }
        // The content stamp (size-INDEPENDENT, memoized) does double duty: the disk key folds it
        // with the thumb-size bucket (so the disk entry is size-aware), and `finish` compares it
        // to detect a stale completion. It is derived from in-memory ids / a cheap stat, never a
        // blocking cover read on the UI thread (F1), and is memoized per key regardless.
        let content = self.content_stamp(&key, host);
        // Only the Thumb tier is disk-cached.
        let disk_key = if tier == Tier::Thumb {
            content.map(|s| disk_stamp(s, target_px(tier, want)))
        } else {
            None
        };
        self.resolve(key, tier, bucket, host, app_handle, want, content, disk_key)
    }

    /// The scans gallery's entry point: resolve a grid thumb (Thumb tier) or the viewer's full
    /// page (Full tier) for one album scan side, decoded through the same pool + disk + placeholder
    /// pipeline as every other image (the big JPEG XL win: a scan thumb decodes once, then is a
    /// disk read on every later view and across restart). Builds the `MediaKey::Scan` (stamped by
    /// the side's content hash / size+mtime), remembers the side's catalog format so the off-thread
    /// producer can pick the decoder (the `jxl` crate vs the image crate) without threading the
    /// format into the hashed key, and delegates to `image`. The tier follows the display size: a
    /// 176pt grid cell draws a Thumb, the 2048pt viewer a Full. An undecodable side (AVIF/HEIC, or a
    /// known decompression bomb) is negatively cached WITHOUT any byte fetch, and the view draws the
    /// broken-image icon for it (its `MediaFrame.full` is `None`). This is the scans gallery's one
    /// entry point into the cache (the former standalone scan-art cache's `request`).
    pub(crate) fn scan_image(
        &self,
        item: &ScanItem,
        album: AlbumUidRef,
        host: &PlayerHandle,
        app_handle: Option<AppHandle<crate::State>>,
        want: DisplaySize,
    ) -> MediaFrame {
        let key = MediaKey::Scan {
            source_uid: album.source_uid,
            album_uid: album.album_uid,
            index: item.index,
            stamp: mix_stamp(item.content_key, item.size, item.mtime_s),
        };
        let tier = tier_for(want);
        let bucket = cache_bucket(tier, want);
        let ck = (key.clone(), tier, bucket);
        // A remembered permanent failure (unsupported format / bomb / decode error) is neither
        // re-gated nor re-fetched every frame; show any cached placeholder.
        if self.failed.borrow().get(&ck).is_some() {
            return MediaFrame::new(None, self.cached_placeholder(&ck));
        }
        // An un-decodable side is routed to the broken placeholder WITHOUT a byte fetch (the
        // pre-fetch decodability gate): no server round trip or local read for an AVIF/HEIC side or
        // a header-declared decompression bomb.
        if !decode::is_decodable(item.format, item.dims) {
            self.failed.borrow_mut().insert(ck, ());
            return MediaFrame::new(None, None);
        }
        // Remember the side's format for the off-thread producer, then resolve through the shared
        // path (memory hit -> disk hit -> schedule a decode); `schedule` reads the format back.
        self.scan_formats
            .borrow_mut()
            .insert((album.source_uid, album.album_uid, item.index), item.format);
        self.image(key, host, app_handle, want)
    }

    /// Resolve a request whose Thumb is not already in memory: try the disk cache, else schedule
    /// a decode. Returns the best frame available now (a disk-served thumb, or a cached
    /// placeholder while the decode runs). Split out so `image_with_stamp_for_test` can drive
    /// the disk + placeholder path with a known stamp and no real byte source.
    #[allow(clippy::too_many_arguments)]
    fn resolve(
        &self,
        key: MediaKey,
        tier: Tier,
        bucket: u32,
        host: &PlayerHandle,
        app_handle: Option<AppHandle<crate::State>>,
        want: DisplaySize,
        content: Option<u64>,
        disk_key: Option<u64>,
    ) -> MediaFrame {
        let ck = (key, tier, bucket);
        // Already scheduled: the disk was checked the frame it was first scheduled; don't
        // re-read it every frame while the decode runs. Just show the placeholder.
        if self.inflight.borrow().contains(&ck) {
            return MediaFrame::new(None, self.cached_placeholder(&ck));
        }
        if tier == Tier::Thumb
            && let Some(disk_key) = disk_key
            && let Some(frame) = self.try_disk(&ck, disk_key)
        {
            return frame;
        }
        if self.failed.borrow().get(&ck).is_none() && self.inflight.borrow_mut().insert(ck.clone())
        {
            self.schedule(ck.clone(), host, app_handle, want, content, disk_key);
        }
        MediaFrame::new(None, self.cached_placeholder(&ck))
    }

    /// A disk hit (Thumb only): upload the stored thumb and decode its ThumbHash sidecar to a
    /// placeholder, both without touching the source. The expensive decode happened once, long
    /// ago, possibly in a previous run. NOTE: this is the ONE bit of UI-thread disk work: a
    /// `std::fs::read` of the small stored thumb + a texture upload, done once per key+size on a
    /// hit (then memory-served); the source decode, disk write and fsync are all on the worker.
    fn try_disk(&self, ck: &CacheKey, disk_key: u64) -> Option<MediaFrame> {
        let disk = self.disk.as_ref()?;
        let cache = self.cache.as_ref()?;
        let (w, h, rgba, hash) = disk.get(disk_key)?;
        let size_bytes = (w as usize) * (h as usize) * 4;
        let img = cache.rgba(w, h, rgba);
        self.mem
            .borrow_mut()
            .insert(ck.clone(), img.clone(), size_bytes.max(4));
        let placeholder = self.build_placeholder(ck, cache, &hash);
        Some(MediaFrame::new(Some(img), placeholder))
    }

    /// Return the cached placeholder texture for a slot, building and caching it from `hash` on
    /// the first request. `None` only if the hash cannot be decoded.
    fn build_placeholder(&self, ck: &CacheKey, cache: &ImageCache, hash: &[u8]) -> Option<Image> {
        if let Some(img) = self.placeholders.borrow().get(ck).cloned() {
            return Some(img);
        }
        let (pw, ph, prgba) = disk::placeholder_rgba(hash)?;
        self.palettes
            .borrow_mut()
            .insert(ck.0.clone(), palette_from_rgba(&prgba));
        let img = cache.rgba(pw, ph, prgba);
        self.placeholders
            .borrow_mut()
            .insert(ck.clone(), img.clone());
        Some(img)
    }

    fn cached_placeholder(&self, ck: &CacheKey) -> Option<Image> {
        self.placeholders.borrow().get(ck).cloned()
    }

    /// The three dominant colours for `key`'s cover, once its ThumbHash placeholder has decoded
    /// (which the normal cover request triggers). `None` until then; the Now Playing backdrop treats
    /// that as the flat theme wash and lerps into the real colours once they land.
    pub(crate) fn cover_palette(&self, key: &MediaKey) -> Option<CoverPalette> {
        self.palettes.borrow().get(key).copied()
    }

    /// The film-grain tile sized for a backdrop of `device_px` (its larger device-pixel side), so
    /// it draws ~1:1 and stays crisp. `dark` picks the speck polarity for the theme. Bucketed +
    /// clamped, cached, and rebuilt only when the bucket or polarity changes. Returns a cheap
    /// `Pixels` clone (shared `Arc` inside).
    pub(crate) fn grain(&self, device_px: u32, dark: bool) -> rune::Pixels {
        let dim = (device_px / GRAIN_BUCKET * GRAIN_BUCKET).clamp(GRAIN_MIN, GRAIN_MAX);
        if let Some((d, dk, px)) = self.grain.borrow().as_ref()
            && *d == dim
            && *dk == dark
        {
            return px.clone();
        }
        let px = make_grain(dim, dark);
        *self.grain.borrow_mut() = Some((dim, dark, px.clone()));
        px
    }

    /// Memoized `stamp_for`: compute the content stamp once per key and cache it (`None`
    /// included), so a pending cover doesn't re-stat its file every frame.
    fn content_stamp(&self, key: &MediaKey, host: &PlayerHandle) -> Option<u64> {
        if let Some(s) = self.stamps.borrow().get(key).copied() {
            return s;
        }
        let s = self.stamp_for(key, host);
        self.stamps.borrow_mut().insert(key.clone(), s);
        s
    }

    /// The content stamp that keys the disk cache per source variant. The rule is cheap and
    /// in-memory ON THE UI THREAD: core's content hash where it already rides in the key (scans /
    /// remote covers), a cheap (size, mtime) stat for a custom-cover FILE path, or the track's
    /// stable AUDIO KEY for an embedded cover. `None` for sources that decode to encoded PNGs
    /// (generated covers), which are not disk-cached.
    ///
    /// Why the audio key and not the track id: the track `id` is a VOLATILE per-bake index, so a
    /// rescan or a different library can hand the same id to a DIFFERENT track, and the disk cache
    /// (keyed by the stamp) would then serve that other track's cached thumb for it (the "every
    /// track shows one wrong cover" bug). The audio key is core's stable CONTENT hash: the same
    /// audio always keys the same thumb, across rescans and libraries, and two different tracks
    /// never collide. `host.audio_key` is an in-memory index lookup, NOT a `host.art` file read (so
    /// no blocking cover read on the UI thread, F1), and the result is memoized per key. Falls back
    /// to the id only when there is no audio key (a pre-v9 index, or a remote track).
    fn stamp_for(&self, key: &MediaKey, host: &PlayerHandle) -> Option<u64> {
        let stable = |id: u32| {
            host.audio_key(id)
                .filter(|k| *k != 0)
                .unwrap_or(u64::from(id))
        };
        match key {
            MediaKey::Scan { stamp, .. } | MediaKey::AlbumCover { stamp, .. } => Some(*stamp),
            MediaKey::CustomCover(path) => {
                let m = std::fs::metadata(path).ok()?;
                let mtime = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs() as u32);
                Some(key::mix_stamp(0, m.len(), mtime))
            }
            MediaKey::TrackEmbedded { id, .. } => Some(stable(*id)),
            MediaKey::Artist { cover_id, .. } => Some(stable(*cover_id)),
            // A generated cover decodes to an encoded PNG and is not disk-cached.
            MediaKey::Generated(_) => None,
        }
    }

    fn schedule(
        &self,
        ck: CacheKey,
        host: &PlayerHandle,
        app_handle: Option<AppHandle<crate::State>>,
        want: DisplaySize,
        content: Option<u64>,
        disk_key: Option<u64>,
    ) {
        let tier = ck.1;
        let max_px = target_px(tier, want);
        // A scan routes a LOCAL original to the `jxl` crate or the image crate by its catalog format,
        // which `scan_image` stashed by scan identity (the hashed `MediaKey::Scan` can't carry it).
        let scan_format = match &ck.0 {
            MediaKey::Scan {
                source_uid,
                album_uid,
                index,
                ..
            } => self
                .scan_formats
                .borrow()
                .get(&(*source_uid, *album_uid, *index))
                .copied()
                .flatten(),
            _ => None,
        };
        let produce_fn = {
            let key = ck.0.clone();
            let host = host.clone();
            move || produce(&host, &key, max_px, want, scan_format)
        };
        let disk = self.disk.clone();
        let art_id = art_id_of(&ck.0);
        let Some(pool) = self.pool.as_ref() else {
            // No pool wired (an unwired cache): decode inline, recovering a panic to `Failed`.
            let (p, present) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(produce_fn))
                .unwrap_or((Produced::Failed, None));
            if let (Some(b), Some(id)) = (present, art_id) {
                lock_art(&self.art_present).insert(id, b);
            }
            let hash = persist_thumb(disk.as_deref(), tier, &p, disk_key);
            self.finish(ck, p, hash, content);
            return;
        };
        let tok = token(&ck);
        let done = self.done.clone();
        let art_present = self.art_present.clone();
        #[cfg(test)]
        let hook = self.decode_hook.clone();
        pool.submit(
            tok,
            Priority::Visible,
            Box::new(move || {
                // Recover a panicking decode to `Failed` so the key is negatively cached
                // (recoverable), never left in-flight (zombied). The worker also catch_unwinds,
                // as a backstop for a panic outside the decode itself.
                let (p, present) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                        #[cfg(test)]
                        if let Some(hook) = &hook {
                            return ((**hook)(), None);
                        }
                        produce_fn()
                    }))
                    .unwrap_or((Produced::Failed, None));
                // Record the confirmed art-presence off the UI thread (the one `host.art` read is
                // in `produce`), so playlist-cover classification can read it non-blocking.
                if let (Some(b), Some(id)) = (present, art_id) {
                    lock_art(&art_present).insert(id, b);
                }
                // Persist the thumb + ThumbHash sidecar HERE, on the worker, so the UI thread
                // (`finish`) does no file I/O. The sidecar rides the mailbox so `finish` builds
                // the placeholder texture without re-hashing or re-reading disk.
                let hash = persist_thumb(disk.as_deref(), ck.1, &p, disk_key);
                lock_mailbox(&done).push_back((ck, p, hash, content));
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
                Some((ck, produced, hash, content)) => self.finish(ck, produced, hash, content),
                None => break,
            }
        }
    }

    /// Land a finished decode on the UI thread: upload the texture and (for a disk-persisted
    /// Thumb) build its ThumbHash placeholder from the sidecar carried in `hash`. Does NO file
    /// I/O: the disk write + hash already happened on the worker (see `persist_thumb`).
    ///
    /// Staleness guard: a `forget_path` (a custom cover replaced in place) may have run while
    /// this decode was on the pool. The result is inserted ONLY if the key's CURRENT content
    /// stamp still equals the one the decode was scheduled for (`content`); otherwise the
    /// completion is stale and is dropped, never reaching `mem`, where `image` would serve it
    /// indefinitely. A key with no content stamp (generated covers: `None`) always matches.
    pub(crate) fn finish(
        &self,
        ck: CacheKey,
        produced: Produced,
        hash: Option<Vec<u8>>,
        content: Option<u64>,
    ) {
        self.inflight.borrow_mut().remove(&ck);
        let Some(cache) = self.cache.as_ref() else {
            return;
        };
        // Is this completion still fresh? Compare against the memoized content stamp; a stale
        // decode (source replaced under it) is dropped so it is never cached or negatively cached.
        let fresh = self.stamps.borrow().get(&ck.0).copied() == Some(content);
        if !fresh {
            return;
        }
        match produced {
            Produced::Failed => {
                self.failed.borrow_mut().insert(ck, ());
            }
            Produced::Encoded {
                bytes,
                mime,
                px,
                scale,
            } => {
                let bytes_len = bytes.len();
                let img = cache.load_mime(bytes, &mime, px, scale);
                self.mem.borrow_mut().insert(ck, img, bytes_len.max(4));
                self.generation.set(self.generation.get().wrapping_add(1));
            }
            Produced::Rgba { w, h, rgba } => {
                let size_bytes = (w as usize) * (h as usize) * 4;
                // The worker already wrote the disk entry; `hash` is its ThumbHash sidecar (only
                // for a disk-persisted Thumb). Build the instant placeholder texture from it.
                if let Some(hash) = &hash {
                    self.build_placeholder(&ck, cache, hash);
                }
                let img = cache.rgba(w, h, rgba);
                self.mem.borrow_mut().insert(ck, img, size_bytes.max(4));
                self.generation.set(self.generation.get().wrapping_add(1));
            }
        }
    }

    /// Test-only: a memory hit for `(key, tier)` at ANY size bucket (the first found).
    #[cfg(test)]
    pub(crate) fn cached(&self, key: MediaKey, tier: Tier) -> Option<Image> {
        for &bucket in &BUCKETS {
            if let Some(img) = self.mem.borrow_mut().get(&(key.clone(), tier, bucket)) {
                return Some(img);
            }
        }
        None
    }

    /// Test-only: a memory hit for one specific size slot.
    #[cfg(test)]
    pub(crate) fn cached_at(&self, key: MediaKey, tier: Tier, bucket: u32) -> Option<Image> {
        self.mem.borrow_mut().get(&(key, tier, bucket))
    }

    /// Test-only: the live entry count of the scan-format side table (to assert it is bounded).
    #[cfg(test)]
    pub(crate) fn scan_format_table_len(&self) -> usize {
        self.scan_formats.borrow().len()
    }

    /// Test-only: seed the confirmed-art-presence table, to drive playlist-cover classification
    /// without decoding (production populates this on the worker during a cover decode).
    #[cfg(test)]
    pub(crate) fn note_art_present_for_test(&self, id: u32, present: bool) {
        lock_art(&self.art_present).insert(id, present);
    }

    /// Test-only: point the disk cache at a tempdir (production wires the app cache dir).
    #[cfg(test)]
    pub(crate) fn set_disk_root_for_test(&mut self, root: std::path::PathBuf) {
        self.disk = Some(Arc::new(disk::DiskThumbCache::open(root)));
    }

    #[cfg(test)]
    pub(crate) fn disk(&self) -> Option<&disk::DiskThumbCache> {
        self.disk.as_deref()
    }

    /// Test-only: shrink the disk-cache byte budget so a prune is observable.
    #[cfg(test)]
    pub(crate) fn set_disk_budget_for_test(&self, bytes: u64) {
        if let Some(disk) = self.disk.as_ref() {
            disk.set_budget_for_test(bytes);
        }
    }

    /// Test-only: run the opportunistic in-`put` prune every `n` writes.
    #[cfg(test)]
    pub(crate) fn set_disk_prune_every_for_test(&self, n: u64) {
        if let Some(disk) = self.disk.as_ref() {
            disk.set_prune_every_for_test(n);
        }
    }

    /// Test-only: drive the disk + placeholder path with a known stamp and no real byte source.
    #[cfg(test)]
    pub(crate) fn image_with_stamp_for_test(
        &self,
        key: MediaKey,
        tier: Tier,
        stamp: u64,
    ) -> MediaFrame {
        let want = DisplaySize {
            px: 160.0,
            scale: 2.0,
        };
        let bucket = cache_bucket(tier, want);
        // The disk LOOKUP uses `stamp` directly; `content` only matters if this misses and
        // schedules (it won't, in the disk-hit tests), so pass `stamp` for both.
        self.resolve(
            key,
            tier,
            bucket,
            &PlayerHandle::offline(),
            None,
            want,
            Some(stamp),
            Some(stamp),
        )
    }

    /// Test-only: drop all decoded thumbs from memory (the placeholder cache is untouched),
    /// emulating LRU eviction so a cached placeholder can be observed without the full thumb.
    #[cfg(test)]
    pub(crate) fn evict_mem_for_test(&self) {
        self.mem.borrow_mut().clear();
    }

    /// Block until every scheduled decode has landed on the pool and been pumped into the cache,
    /// so a headless caller can observe the result deterministically. Used by tests and by the
    /// `--scene` snapshot helpers (which run before `setup_art`, so they have no `AppHandle` to
    /// pump the pool and must drive it themselves); the interactive app never calls this (its
    /// pool pumps via `AppHandle::update`). Always terminates: every decode lands in `mem`/`failed`
    /// (a panicking one recovers to `Failed`), draining `inflight`.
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

    /// Test-only: bump the art generation as a landed cover decode would, so a test can drive the
    /// memoized-view refresh deterministically without racing the decode pool.
    #[cfg(test)]
    pub(crate) fn bump_generation_for_test(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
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

/// Worker-side (off the UI thread): for a Thumb `Rgba` with a disk key, compute the ThumbHash
/// sidecar (from a <=100px copy, which the crate requires) and write the disk entry. Returns
/// the sidecar so `finish` can build the placeholder on the UI thread without re-hashing. A
/// no-op (`None`) for a non-Thumb, a keyless source, an `Encoded`/`Failed` result, or an
/// unwired disk cache.
fn persist_thumb(
    disk: Option<&disk::DiskThumbCache>,
    tier: Tier,
    produced: &Produced,
    stamp: Option<u64>,
) -> Option<Vec<u8>> {
    let disk = disk?;
    let stamp = stamp?;
    if tier != Tier::Thumb {
        return None;
    }
    let Produced::Rgba { w, h, rgba } = produced else {
        return None;
    };
    let (w, h) = (*w, *h);
    let hash = if w.max(h) <= 100 {
        disk::thumbhash_of(rgba, w, h)
    } else {
        let (tw, th, trgba) = decode::downscale_rgba(w, h, rgba.clone(), 100);
        disk::thumbhash_of(&trgba, tw, th)
    };
    disk.put(stamp, w, h, rgba, &hash);
    Some(hash)
}

/// The resolution a generated cover is rendered at, whatever the requested tier. A generated cover
/// is a smooth gradient with no high-frequency detail (the grain rides a fixed 512-unit grid), so
/// rendering it larger buys nothing but latency: a bigger request is served this size and upscaled,
/// which reads identically. 512 matches the grain grid exactly (1:1, crispest) and renders in a
/// frame or two even for the hero, where a full 1800px PNG round-trip was visibly slow.
const GENERATED_COVER_MAX_PX: u32 = 512;

/// Off-UI-thread byte fetch + decode per key variant. `format` carries a scan side's catalog
/// format (from `scan_formats`); it is `None` for every non-scan key. Returns the decoded result
/// plus, for an embedded-cover / artist-avatar key, whether the source actually carried an embedded
/// picture (`Some(true)`) or fell back to the generated cover (`Some(false)`); `None` for every key
/// that carries no embedded-picture question. `schedule` records that bit into `art_present` so
/// playlist-cover classification can read it NON-BLOCKING on the UI thread (the single `host.art`
/// read that answers it happens HERE, on the worker, never twice).
fn produce(
    host: &PlayerHandle,
    key: &MediaKey,
    max_px: u32,
    want: DisplaySize,
    format: Option<ImageFormat>,
) -> (Produced, Option<bool>) {
    // A generated cover is a smooth gradient (low-frequency blobs + a fixed 512-grid grain), with
    // NO high-frequency detail to resolve, so it is rendered small, straight to RGBA, and upscaled
    // to fit. This skips the PNG encode+decode round-trip AND the full-resolution gradient pass the
    // hero's big (1800px) request would otherwise run, so an art-less track's cover appears near-
    // instantly even at hero size, where it reads identically to a native-resolution render.
    let generated = |seed: u64| {
        let px = max_px.clamp(1, GENERATED_COVER_MAX_PX);
        Produced::Rgba {
            w: px,
            h: px,
            rgba: generated_cover::render_rgba(seed, px),
        }
    };
    match key {
        // The embedded picture if the track carries one, else the generated cover for `seed`
        // (folds the old UI-thread `has_art` probe: the blocking `host.art` read happens HERE, on
        // the worker). The byte fetch + decode is already worker territory; the view got a
        // placeholder immediately and this result streams in via `pump`. The trailing bool is the
        // confirmed art-presence (`true` = embedded picture, `false` = generated fallback).
        MediaKey::TrackEmbedded { id, seed } => match host.art(*id) {
            Some(cover) => (
                decode_any_rgba(&cover.bytes, &cover.mime, max_px),
                Some(true),
            ),
            None => (
                match seed {
                    Some(s) => generated(*s),
                    None => Produced::Failed,
                },
                Some(false),
            ),
        },
        MediaKey::Artist { cover_id, seed } => match host.art(*cover_id) {
            Some(cover) => (
                decode_any_rgba(&cover.bytes, &cover.mime, max_px),
                Some(true),
            ),
            None => (
                match seed {
                    Some(s) => generated(*s),
                    None => Produced::Failed,
                },
                Some(false),
            ),
        },
        MediaKey::CustomCover(path) => {
            let p = match std::fs::read(path) {
                Ok(bytes) => decode_any_rgba(&bytes, mime_from_ext(path), max_px),
                Err(_) => Produced::Failed,
            };
            (p, None)
        }
        MediaKey::Generated(seed) => (generated(*seed), None),
        MediaKey::Scan { .. } | MediaKey::AlbumCover { .. } => {
            (produce_remote(host, key, max_px, want, format), None)
        }
    }
}

/// The byte-fetch producers for the two host-backed sources: a scan side's bytes, and a
/// remote album's server-rendered cover thumbnail.
fn produce_remote(
    host: &PlayerHandle,
    key: &MediaKey,
    max_px: u32,
    want: DisplaySize,
    format: Option<ImageFormat>,
) -> Produced {
    match key {
        MediaKey::Scan {
            source_uid,
            album_uid,
            index,
            ..
        } => produce_scan(
            host,
            AlbumUidRef {
                source_uid: *source_uid,
                album_uid: *album_uid,
            },
            *index,
            format,
            max_px,
            want,
        ),
        MediaKey::AlbumCover {
            source_uid,
            album_uid,
            ..
        } => produce_album_cover(
            host,
            AlbumUidRef {
                source_uid: *source_uid,
                album_uid: *album_uid,
            },
            max_px,
            want,
        ),
        _ => Produced::Failed,
    }
}

/// Fetch a REMOTE album's server-rendered COVER thumbnail (`host.cover_thumb` ->
/// `remote::fetch_thumb(ThumbSlot::Cover)`), handed to Rune's pool as encoded JPEG bytes
/// exactly like a remote scan thumbnail (far less bandwidth than downloading a track to
/// extract its embedded picture, and already a built-in format). A LOCAL album has no server
/// (`cover_thumb` is an `Err`), so this `Failed`s; the album card only requests this key for a
/// remote album, and a local album keeps the embedded / generated `TrackEmbedded` cover path.
fn produce_album_cover(
    host: &PlayerHandle,
    album: AlbumUidRef,
    max_px: u32,
    want: DisplaySize,
) -> Produced {
    match host.cover_thumb(album, max_px) {
        Ok(side) if (side.bytes.len() as u64) <= decode::MAX_DECODE_BYTES => Produced::Encoded {
            bytes: side.bytes,
            mime: side.mime,
            px: want.px,
            scale: want.scale,
        },
        _ => Produced::Failed,
    }
}

/// Fetch one album scan side's bytes and hand back either the server/built-in encoded bytes
/// (Rune's pool decodes those, with its own mips) or a `jxl`-decoded + downscaled RGBA. A
/// REMOTE source exposes a server-rendered JPEG thumbnail for the grid's Thumb tier (far less
/// bandwidth, already a built-in format); fall back to the original bytes for a LOCAL source or a
/// format the server refuses to thumbnail (JXL/AVIF -> 415), which then decode by catalog format.
/// The scans gallery's byte-fetch producer; the tier follows the display size.
fn produce_scan(
    host: &PlayerHandle,
    album: AlbumUidRef,
    index: u32,
    format: Option<ImageFormat>,
    max_px: u32,
    want: DisplaySize,
) -> Produced {
    let tier = tier_for(want);
    let (side, from_thumb) = match tier {
        Tier::Thumb => match host.side_thumb(album, index, max_px) {
            Ok(side) => (side, true),
            Err(_) => match host.side_bytes(album, index) {
                Ok(side) => (side, false),
                Err(_) => return Produced::Failed,
            },
        },
        // Full (and the never-requested Placeholder) tier: the original bytes, decoded by format.
        _ => match host.side_bytes(album, index) {
            Ok(side) => (side, false),
            Err(_) => return Produced::Failed,
        },
    };
    // Bound the input at the call site: the host caps side bytes too, but refuse an oversize
    // buffer here rather than rely on a decoder's own limits.
    if side.bytes.len() as u64 > decode::MAX_DECODE_BYTES {
        return Produced::Failed;
    }
    // A server thumbnail is always JPEG regardless of the source's catalog format, so it decodes
    // through Rune's pool even for a JXL/AVIF source; original bytes decode by their format.
    let decode = if from_thumb {
        decode::Decode::ImageCrate
    } else {
        decode::decode_kind(format)
    };
    match decode {
        decode::Decode::ImageCrate => Produced::Encoded {
            bytes: side.bytes,
            mime: side.mime,
            px: want.px,
            scale: want.scale,
        },
        // The viewer's full-size page (Full tier, px=2048, usually alone) is latency-critical, so
        // it gets the rayon parallel runner (~5-6x); a grid thumb (Thumb tier) decodes single-
        // threaded so the pool's width provides throughput without oversubscribing the cores.
        decode::Decode::Jxl => {
            let decoded = if tier == Tier::Full {
                decode::decode_jxl_rgba_parallel(&side.bytes)
            } else {
                decode::decode_jxl_rgba(&side.bytes)
            };
            match decoded {
                Ok((w, h, rgba)) => {
                    let (w, h, rgba) = decode::downscale_rgba(w, h, rgba, max_px);
                    Produced::Rgba { w, h, rgba }
                }
                Err(_) => Produced::Failed,
            }
        }
        decode::Decode::Broken => Produced::Failed,
    }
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

    /// Count `*.thumb` entries under a disk-cache root (`<root>/<shard>/<stamp>.thumb`).
    fn count_thumb_files(root: &std::path::Path) -> usize {
        std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|shard| {
                std::fs::read_dir(shard.path())
                    .into_iter()
                    .flatten()
                    .flatten()
            })
            .filter(|e| e.path().extension().is_some_and(|x| x == "thumb"))
            .count()
    }

    fn want() -> DisplaySize {
        DisplaySize {
            px: 160.0,
            scale: 2.0,
        }
    }

    /// A real, decodable `px`x`px` RGB JPEG (in `app/src/media`, so the arch test allows the
    /// `image::` encode). Used to prove each display size decodes at its OWN resolution.
    fn jpeg_fixture(px: u32) -> Vec<u8> {
        let mut img = image::RgbImage::new(px, px);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([(x % 256) as u8, (y % 256) as u8, 128]);
        }
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut buf, image::ImageFormat::Jpeg)
            .unwrap();
        buf.into_inner()
    }

    fn longest_side(img: &Image) -> u32 {
        let [w, h] = img.wait().expect("a decoded texture has known dimensions");
        w.max(h)
    }

    /// Finding #2 (size-blind mem key): a small (queue) and a large (hero) request for the SAME
    /// source must each decode at its OWN resolution. With a `(MediaKey, Tier)`-only key they
    /// collide on one slot and the first-decoded size pins the resolution, so the large request
    /// is served the small thumb. Folding the size bucket into the key gives each its own entry.
    #[test]
    fn two_display_sizes_decode_at_their_own_resolution_not_the_first_one() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("cover.jpg");
        std::fs::write(&path, jpeg_fixture(512)).unwrap();
        let key = MediaKey::CustomCover(path);
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let host = PlayerHandle::offline();
        let small = DisplaySize {
            px: 32.0,
            scale: 1.0,
        }; // target 64 -> bucket 128
        let large = DisplaySize {
            px: 256.0,
            scale: 2.0,
        }; // target 512 -> bucket 512

        let _ = media.image(key.clone(), &host, None, small);
        media.settle();
        let s = media
            .image(key.clone(), &host, None, small)
            .full
            .expect("small decoded");
        assert!(
            longest_side(&s) <= 64,
            "the small request decodes to its tile size (<=64), got {}",
            longest_side(&s)
        );

        let _ = media.image(key.clone(), &host, None, large);
        media.settle();
        let l = media
            .image(key, &host, None, large)
            .full
            .expect("large decoded");
        assert!(
            longest_side(&l) > 64 && longest_side(&l) <= 512,
            "the large request decodes at its OWN resolution, not the small thumb, got {}",
            longest_side(&l)
        );
    }

    /// Finding #1 (stale-art race): a decode scheduled for the OLD content of a custom cover must
    /// NOT be served if the source was replaced (and its stamp recomputed) while the decode was on
    /// the pool. `finish` compares the completion's content stamp against the key's current stamp
    /// and drops a mismatch, so a stale decode landing LAST never wins (`image` would otherwise hit
    /// `mem` and serve it indefinitely).
    #[test]
    fn a_stale_completion_landing_after_a_replace_is_dropped_not_served() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let key = MediaKey::CustomCover(std::path::PathBuf::from("/x/cover.png"));
        let bucket = cache_bucket(Tier::Thumb, want());
        let ck = (key.clone(), Tier::Thumb, bucket);
        // The CURRENT content stamp, after an in-place replace + re-request recomputed it.
        media.stamps.borrow_mut().insert(key.clone(), Some(0xB2));
        // A STALE decode, scheduled for the OLD content (0xA1), lands last.
        media.finish(
            ck.clone(),
            Produced::Rgba {
                w: 2,
                h: 2,
                rgba: vec![1u8; 16],
            },
            None,
            Some(0xA1),
        );
        assert!(
            media.cached_at(key.clone(), Tier::Thumb, bucket).is_none(),
            "a stale decode (source replaced under it) must not reach the cache"
        );
        // A FRESH decode, for the current content (0xB2), IS served.
        media.finish(
            ck,
            Produced::Rgba {
                w: 2,
                h: 2,
                rgba: vec![2u8; 16],
            },
            None,
            Some(0xB2),
        );
        assert!(
            media.cached_at(key, Tier::Thumb, bucket).is_some(),
            "a fresh decode for the current content is served"
        );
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

    /// An embedded cover's disk-cache stamp prefers the track's stable AUDIO KEY and falls back to
    /// its id when there is none. This test uses an OFFLINE host (no library, so no audio key), so
    /// every embedded/artist stamp falls back to the id, and `content_stamp` does NO blocking cover
    /// read on the UI thread either way (the audio-key lookup is an in-memory index read, not a
    /// `host.art` file read, F1). The audio-key preference itself (the fix for the stale-disk-cache
    /// bug where a reused id served a different track's thumb) is exercised by the e2e render.
    #[test]
    fn an_embedded_cover_stamp_falls_back_to_the_id_without_an_audio_key() {
        let media = MediaCache::new(); // unwired: no pool
        let host = PlayerHandle::offline(); // no library -> audio_key is always None
        assert_eq!(
            media.content_stamp(&MediaKey::TrackEmbedded { id: 42, seed: None }, &host),
            Some(42),
            "no audio key -> the track cover falls back to its id, with no cover read"
        );
        assert_eq!(
            media.content_stamp(
                &MediaKey::TrackEmbedded {
                    id: 42,
                    seed: Some(0xABCD)
                },
                &host
            ),
            Some(42),
            "the generated-fallback seed does not change the stamp"
        );
        assert_eq!(
            media.content_stamp(
                &MediaKey::Artist {
                    cover_id: 7,
                    seed: None
                },
                &host
            ),
            Some(7),
            "an artist avatar falls back to its cover id"
        );
        // A generated cover decodes to an encoded PNG and is not disk-cached, so it has no stamp.
        assert_eq!(media.content_stamp(&MediaKey::Generated(1), &host), None);
    }

    /// The folded generated-FALLBACK arm (`TrackEmbedded { None => seed }`, and the same for an
    /// `Artist` avatar) decodes to a REAL, non-error cover when the track carries no embedded art,
    /// and the worker records the CONFIRMED art-presence (here `false`, no embedded picture) so
    /// playlist-cover classification can read it non-blocking. A layout test could not tell a
    /// decoded fallback tile from a `Produced::Failed` one; this asserts real pixels.
    #[test]
    fn an_art_less_track_decodes_its_generated_fallback_and_records_confirmed_absence() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let host = PlayerHandle::offline(); // host.art is always None -> the seed fallback
        assert_eq!(
            media.art_present_cached(77),
            None,
            "art-presence is unknown before any decode"
        );
        let key = MediaKey::TrackEmbedded {
            id: 77,
            seed: Some(0xC0FFEE),
        };
        let _ = media.image(key.clone(), &host, None, want());
        media.settle();
        let img = media
            .cached(key, Tier::Thumb)
            .expect("the generated fallback decoded (not Produced::Failed)");
        assert!(img.wait().is_ok(), "the fallback produces real pixels");
        assert!(img.error().is_none(), "the fallback is not an error tile");
        assert_eq!(
            media.art_present_cached(77),
            Some(false),
            "the worker confirmed the track carries no embedded art"
        );

        // The artist avatar seed-fallback decodes the same way and is keyed by its cover-track id.
        let akey = MediaKey::Artist {
            cover_id: 88,
            seed: Some(0xBEEF),
        };
        let _ = media.image(akey.clone(), &host, None, want());
        media.settle();
        let aimg = media
            .cached(akey, Tier::Thumb)
            .expect("the artist seed fallback decoded");
        assert!(aimg.wait().is_ok() && aimg.error().is_none());
        assert_eq!(media.art_present_cached(88), Some(false));
    }

    /// A generated cover is a smooth gradient with no detail to resolve, so it is rendered at a
    /// capped resolution and upscaled, however large the request: a hero-sized (Full-tier) request
    /// for an art-less track still produces a small texture, straight from RGBA (no PNG round-trip),
    /// so it appears near-instantly rather than running a full 1800px render + encode + decode.
    #[test]
    fn a_generated_cover_renders_capped_resolution_however_large_the_request() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let host = PlayerHandle::offline(); // host.art is always None -> the seed fallback
        // A hero-sized request (720pt * 3x = 2160 device px -> Full tier, which would otherwise
        // decode at ~1800px).
        let want = DisplaySize {
            px: 720.0,
            scale: 3.0,
        };
        let key = MediaKey::TrackEmbedded {
            id: 5,
            seed: Some(0x00AB_CDEF),
        };
        let _ = media.image(key.clone(), &host, None, want);
        media.settle();
        let img = media
            .cached(key, Tier::Full)
            .expect("the generated cover decoded at the Full tier");
        let [w, h] = img.wait().expect("a decoded texture has known dimensions");
        assert!(
            w <= GENERATED_COVER_MAX_PX && h <= GENERATED_COVER_MAX_PX,
            "a generated cover is capped at {GENERATED_COVER_MAX_PX}px however large the request, got {w}x{h}",
        );
    }

    /// `art_confirmed` is the non-blocking playlist predicate: it returns the CONFIRMED answer when
    /// known, and `false` (never a guess) while unknown, scheduling the decode so the answer lands.
    #[test]
    fn art_confirmed_is_false_until_a_decode_confirms_it_then_reflects_the_truth() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let host = PlayerHandle::offline();
        // Unknown on the first ask: classify as no-art (but schedule the decode to learn it).
        assert!(
            !media.art_confirmed(&host, None, 5, Some(1), want()),
            "an unknown id reads false (never a wrong-cover guess)"
        );
        media.settle();
        // Now confirmed art-less (offline host) and stable across asks.
        assert!(!media.art_confirmed(&host, None, 5, Some(1), want()));
        assert_eq!(media.art_present_cached(5), Some(false));
        // A seeded "has art" id reads true without any blocking probe.
        media.note_art_present_for_test(9, true);
        assert!(media.art_confirmed(&host, None, 9, None, want()));
    }

    #[test]
    fn a_failed_source_is_remembered_not_retried() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let host = PlayerHandle::offline();
        // An art-less track id on an offline host with no generated fallback seed -> host.art is
        // None -> Failed.
        let key = MediaKey::TrackEmbedded {
            id: 999,
            seed: None,
        };
        let _ = media.image(key.clone(), &host, None, want());
        media.settle();
        assert!(media.cached(key.clone(), Tier::Thumb).is_none());
        assert!(
            media.inflight.borrow().is_empty(),
            "a resolved decode leaves nothing in-flight"
        );
        assert!(
            media
                .failed
                .borrow()
                .get(&(key.clone(), Tier::Thumb, cache_bucket(Tier::Thumb, want())))
                .is_some(),
            "the failure is negatively cached"
        );
        // A second call neither reschedules nor re-marks the key in-flight.
        let _ = media.image(key, &host, None, want());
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
                .get(&(key, Tier::Thumb, cache_bucket(Tier::Thumb, want())))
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
        let key = MediaKey::CustomCover(cover);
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
            // The thumb was persisted to disk by the WORKER (finish does no file I/O).
            assert!(
                count_thumb_files(&disk_root) >= 1,
                "the worker wrote the disk entry off the UI thread"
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
            media.set_disk_root_for_test(disk_root);
            media.set_decode_hook(Arc::new(rgba_hook));
            let frame = media.image(key, &PlayerHandle::offline(), None, want());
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

    #[test]
    fn two_thumb_sizes_key_to_separate_disk_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("thumbs");
        let cover = tmp.path().join("cover.bin");
        std::fs::write(&cover, b"same-content").unwrap();
        let key = MediaKey::CustomCover(cover);

        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        media.set_disk_root_for_test(root.clone());
        media.set_decode_hook(Arc::new(|| Produced::Rgba {
            w: 8,
            h: 8,
            rgba: vec![3u8; 8 * 8 * 4],
        }));
        let host = PlayerHandle::offline();
        // Same cover, two display sizes -> two Thumb-tier targets in two buckets (128 vs 512).
        let small = DisplaySize {
            px: 40.0,
            scale: 1.0,
        };
        let large = DisplaySize {
            px: 256.0,
            scale: 2.0,
        };
        let _ = media.image(key.clone(), &host, None, small);
        media.settle();
        // Evict memory so the second size re-resolves through the (size-aware) disk key rather
        // than hitting the tier-keyed memory entry.
        media.evict_mem_for_test();
        let _ = media.image(key, &host, None, large);
        media.settle();

        // Each size wrote its OWN disk entry: the small request can never be served the large
        // thumb or vice-versa (the pre-fix bug was a single, size-blind entry).
        assert_eq!(
            count_thumb_files(&root),
            2,
            "each thumb-size bucket keys to its own disk entry"
        );
    }

    #[test]
    fn disk_writes_opportunistically_prune_over_budget_via_the_decode_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("thumbs");
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        media.set_disk_root_for_test(root.clone());
        media.set_decode_hook(Arc::new(|| Produced::Rgba {
            w: 8,
            h: 8,
            rgba: vec![5u8; 8 * 8 * 4],
        }));
        let host = PlayerHandle::offline();

        // Distinct cover files (distinct sizes -> distinct stamps) each write a distinct entry.
        let covers: Vec<_> = (0..4)
            .map(|i| {
                let p = tmp.path().join(format!("cover{i}.bin"));
                std::fs::write(&p, vec![b'x'; i + 1]).unwrap();
                MediaKey::CustomCover(p)
            })
            .collect();

        // Warm one entry to learn its on-disk size, then set a budget that fits exactly one and
        // ask for a prune on every subsequent write (the wired, off-UI-thread put path).
        let _ = media.image(covers[0].clone(), &host, None, want());
        media.settle();
        let one = count_thumb_files(&root);
        assert_eq!(one, 1, "the first decode wrote one entry");
        let entry_size = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .flat_map(|shard| std::fs::read_dir(shard.path()).unwrap().flatten())
            .find(|e| e.path().extension().is_some_and(|x| x == "thumb"))
            .map(|e| e.metadata().unwrap().len())
            .unwrap();
        media.set_disk_budget_for_test(entry_size);
        media.set_disk_prune_every_for_test(1);

        for c in &covers[1..] {
            let _ = media.image(c.clone(), &host, None, want());
            media.settle();
        }

        // The prune fired from the write path (not the UI thread) and held the budget.
        assert_eq!(
            count_thumb_files(&root),
            1,
            "the opportunistic prune enforced the one-entry budget"
        );
    }

    /// `finish`'s `Produced::Encoded` and `Produced::Rgba` arms each call
    /// `self.generation.set(...)` when a decode lands, so a memoized cover-painting row
    /// (folding `art_generation` into its `memo` version) rebuilds once a cover streams in. The
    /// suite's other coverage of that (the queue-rail memo test in `main.rs`) drives the bump via
    /// `bump_generation_for_test`, a shortcut that BYPASSES `finish` entirely, so a regression that
    /// dropped either real `generation.set` call in `finish` would still pass it. This test instead
    /// drives a REAL decode through the ordinary schedule -> pool -> mailbox -> `pump` -> `finish`
    /// path (the same `set_decode_hook` + `settle` pattern as
    /// `concurrent_requests_dedup_to_one_decode_on_the_pool` above), landing one of each `Produced`
    /// variant, and asserts the concrete generation value after each (not merely that it changed).
    #[test]
    fn a_real_decode_landing_through_finish_bumps_art_generation() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let host = PlayerHandle::offline();
        assert_eq!(
            media.art_generation(),
            0,
            "a fresh cache starts at generation 0"
        );
        let tmp = tempfile::tempdir().unwrap();

        // The Encoded arm: hook the decode to hand back real, decodable JPEG bytes (as a remote
        // thumbnail or an original-format source would), so `finish` actually runs
        // `cache.load_mime` rather than a synthetic value.
        media.set_decode_hook(Arc::new(|| Produced::Encoded {
            bytes: jpeg_fixture(8),
            mime: "image/jpeg".into(),
            px: want().px,
            scale: want().scale,
        }));
        let cover_a = tmp.path().join("encoded-source.bin");
        std::fs::write(&cover_a, b"encoded-source").unwrap();
        let _ = media.image(MediaKey::CustomCover(cover_a), &host, None, want());
        media.settle();
        assert_eq!(
            media.art_generation(),
            1,
            "the real Encoded arm of `finish` bumped the generation exactly once"
        );

        // The Rgba arm: a different source key, so this schedules a fresh decode rather than
        // serving the first key's cached result.
        media.set_decode_hook(Arc::new(|| Produced::Rgba {
            w: 4,
            h: 4,
            rgba: vec![9u8; 4 * 4 * 4],
        }));
        let cover_b = tmp.path().join("rgba-source.bin");
        std::fs::write(&cover_b, b"rgba-source").unwrap();
        let _ = media.image(MediaKey::CustomCover(cover_b), &host, None, want());
        media.settle();
        assert_eq!(
            media.art_generation(),
            2,
            "the real Rgba arm of `finish` bumped the generation exactly once more"
        );
    }

    // ---- Scans (Task 5): scan_image keys, dedups, and gates undecodable sides ---------------

    fn scan_item(index: u32, format: ImageFormat, content_key: u64) -> ScanItem {
        ScanItem {
            index,
            role: soul_player_host::SideRole::Front,
            disc: 0,
            format: Some(format),
            dims: Some((2, 2)),
            name: format!("s{index}.img"),
            content_key,
            size: 100,
            mtime_s: 0,
        }
    }

    fn scan_album() -> AlbumUidRef {
        AlbumUidRef {
            source_uid: 7,
            album_uid: 3,
        }
    }

    /// A grid thumb for one scan side decodes ONCE on the pool (two concurrent requests dedup to
    /// a single decode) and is then served from memory: the per-view full-JXL decode is gone.
    #[test]
    fn a_scan_thumb_decodes_once_on_the_pool_and_is_memoized() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        media.set_decode_hook(Arc::new(move || {
            c.fetch_add(1, Ordering::Relaxed);
            Produced::Rgba {
                w: 2,
                h: 2,
                rgba: vec![7u8; 16],
            }
        }));
        let host = PlayerHandle::offline();
        let item = scan_item(0, ImageFormat::Jxl, 0xABCD);
        let album = scan_album();
        // Two requests for the same scan before the first lands: exactly ONE decode on the pool.
        let f1 = media.scan_image(&item, album, &host, None, want());
        let f2 = media.scan_image(&item, album, &host, None, want());
        assert!(
            f1.full.is_none() && f2.full.is_none(),
            "neither request is ready synchronously (it decodes on the pool)"
        );
        media.settle();
        assert_eq!(
            count.load(Ordering::Relaxed),
            1,
            "one decode served two concurrent scan-thumb requests"
        );
        let key = MediaKey::Scan {
            source_uid: album.source_uid,
            album_uid: album.album_uid,
            index: item.index,
            stamp: key::mix_stamp(item.content_key, item.size, item.mtime_s),
        };
        assert!(
            media.cached(key, Tier::Thumb).is_some(),
            "the scan thumb is memoized, not re-decoded every frame"
        );
    }

    /// An AVIF/HEIC side (no in-tree decoder) is routed to the broken placeholder WITHOUT any
    /// byte fetch or decode, and is negatively cached so a repeat frame does not retry it.
    #[test]
    fn an_undecodable_scan_is_broken_without_a_byte_fetch_or_decode() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        media.set_decode_hook(Arc::new(move || {
            c.fetch_add(1, Ordering::Relaxed);
            Produced::Rgba {
                w: 2,
                h: 2,
                rgba: vec![0u8; 16],
            }
        }));
        let host = PlayerHandle::offline();
        let item = scan_item(1, ImageFormat::Avif, 1);
        let album = scan_album();
        let frame = media.scan_image(&item, album, &host, None, want());
        media.settle();
        assert!(
            frame.full.is_none(),
            "an AVIF side has no in-tree decoder, so no texture comes back"
        );
        assert_eq!(
            count.load(Ordering::Relaxed),
            0,
            "an undecodable side is never fetched or decoded"
        );
        assert!(
            media.inflight.borrow().is_empty(),
            "nothing was scheduled for an undecodable side"
        );
        // A second request still does not fetch (negatively cached, not re-gated).
        let _ = media.scan_image(&item, album, &host, None, want());
        assert_eq!(
            count.load(Ordering::Relaxed),
            0,
            "a repeat request for a broken side still does not decode"
        );
    }

    fn scan_key(album: AlbumUidRef, item: &ScanItem) -> MediaKey {
        MediaKey::Scan {
            source_uid: album.source_uid,
            album_uid: album.album_uid,
            index: item.index,
            stamp: key::mix_stamp(item.content_key, item.size, item.mtime_s),
        }
    }

    /// The Task 5 headline, proven end-to-end for the SCAN path through the module: a scan thumb
    /// (`MediaKey::Scan`) decodes the JXL exactly ONCE, writes the disk thumb + ThumbHash sidecar,
    /// and a FRESH `MediaCache` on the same disk root serves it WITHOUT re-decoding (the decode
    /// counter stays at 1). The decode is the real `decode_jxl_rgba` of the checked-in fixture,
    /// counted. This is the sub-ms-on-repeat / across-restart win the scans migration buys.
    #[test]
    fn a_scan_decodes_once_then_a_fresh_cache_serves_the_thumb_from_disk_without_re_decoding() {
        let tmp = tempfile::tempdir().unwrap();
        let disk_root = tmp.path().join("thumbs");
        let album = scan_album();
        let item = scan_item(0, ImageFormat::Jxl, 0xABCD);
        let decodes = Arc::new(AtomicUsize::new(0));
        // The decode hook runs the REAL jxl-oxide decode of the tiny fixture, counted, so a serve
        // that re-decodes is caught (the counter would exceed 1).
        let jxl_hook = {
            let decodes = decodes.clone();
            move || {
                decodes.fetch_add(1, Ordering::Relaxed);
                match decode::decode_jxl_rgba(include_bytes!("../perf/testdata/tiny.jxl")) {
                    Ok((w, h, rgba)) => Produced::Rgba { w, h, rgba },
                    Err(_) => Produced::Failed,
                }
            }
        };

        // Cold: the scan decodes once and the worker writes the disk entry + sidecar.
        {
            let mut media = MediaCache::new();
            media.wire(std::sync::Arc::new(|| {}));
            media.set_disk_root_for_test(disk_root.clone());
            media.set_decode_hook(Arc::new(jxl_hook.clone()));
            let _ = media.scan_image(&item, album, &PlayerHandle::offline(), None, want());
            media.settle();
            assert!(
                media.cached(scan_key(album, &item), Tier::Thumb).is_some(),
                "the scan thumb decoded and cached in memory"
            );
        }
        assert_eq!(
            decodes.load(Ordering::Relaxed),
            1,
            "exactly one cold JXL decode for the scan"
        );

        // Fresh cache (simulated restart), same disk root: the scan serves from the disk thumb and
        // its ThumbHash sidecar WITHOUT invoking the decoder again.
        {
            let mut media = MediaCache::new();
            media.wire(std::sync::Arc::new(|| {}));
            media.set_disk_root_for_test(disk_root);
            media.set_decode_hook(Arc::new(jxl_hook));
            let frame = media.scan_image(&item, album, &PlayerHandle::offline(), None, want());
            assert!(frame.full.is_some(), "the scan thumb is served from disk");
            assert!(
                frame.placeholder.is_some(),
                "the ThumbHash placeholder comes from the disk sidecar"
            );
        }
        assert_eq!(
            decodes.load(Ordering::Relaxed),
            1,
            "the fresh cache read the disk thumb and never re-decoded the scan"
        );
    }

    /// The scan-format side table is BOUNDED (like `failed`/`stamps`), so browsing many
    /// distinct scans in one session cannot grow it without end.
    #[test]
    fn scan_formats_is_bounded_and_does_not_grow_without_end() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        media.set_decode_hook(Arc::new(|| Produced::Failed));
        let host = PlayerHandle::offline();
        let album = scan_album();
        // Browse many MORE distinct scans than the table's bound.
        for i in 0..(SCAN_FORMAT_CAP as u32 + 512) {
            let item = scan_item(i, ImageFormat::Jxl, u64::from(i) + 1);
            let _ = media.scan_image(&item, album, &host, None, want());
        }
        assert_eq!(
            media.scan_format_table_len(),
            SCAN_FORMAT_CAP,
            "the scan-format side table is a bounded cache, not an unbounded HashMap"
        );
    }
}
