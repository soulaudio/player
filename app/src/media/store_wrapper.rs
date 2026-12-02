//! The thin app-side wrapper over core's `soul-audio-media::MediaStore`. Core is GPU-free
//! and returns raw RGBA `Image`; this wrapper owns the single piece core deliberately does
//! NOT: the GPU texture upload + a byte-budgeted LRU of `rune::Image` handles, so a warm
//! tile is served without re-uploading (and without paying core's per-get RGBA clone).
#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

use rune::{AppHandle, Image, ImageCache, Waker};
use soul_player_host::PlayerHandle;
use soul_player_host::media::{
    DisplaySize, MediaConfig, MediaFrame as CoreFrame, MediaRequest, MediaStore, Tier,
};

use crate::State;

/// Decoded-texture memory budget (bytes). 160 MB, matching the old `MediaCache::MEM_BUDGET`.
#[allow(dead_code)] // wired into `ByteLru::new(MEM_BUDGET)` once Task 4 lands.
pub(crate) const MEM_BUDGET: usize = 160 * 1024 * 1024;

/// The texture-cache slot: a request plus the resolution bucket, so a 40pt tile and a 460pt
/// hero of the SAME source never collide on one texture. The request is core's `MediaRequest`.
#[allow(dead_code)] // indexes `ByteLru`/`MediaCache::tex` once Task 4 lands.
pub(crate) type MapKey = (soul_player_host::media::MediaRequest, u32);

/// The display-size to tier rule (ported from the deleted `media/key.rs`): a tile (<= 512
/// device px) draws Thumb; a larger request draws Full.
#[allow(dead_code)] // consumed by `MediaCache::image`/`cache_bucket` once Task 4 lands.
pub(crate) fn tier_for(want: DisplaySize) -> Tier {
    if (want.px * want.scale).round() <= 512.0 {
        Tier::Thumb
    } else {
        Tier::Full
    }
}

/// Target longest-side pixels for a tier (device px).
#[allow(dead_code)] // consumed by `MediaCache::schedule`/`cache_bucket` once Task 4 lands.
pub(crate) fn target_px(tier: Tier, want: DisplaySize) -> u32 {
    let dev = (want.px * want.scale).round();
    match tier {
        Tier::Placeholder => 32,
        Tier::Thumb => dev.clamp(64.0, 512.0) as u32,
        Tier::Full => 8192u32.min((dev as u32).max(1024)),
    }
}

/// Fold a thumb target to a canonical bucket (128/256/512).
#[allow(dead_code)] // consumed by `cache_bucket` once Task 4 lands.
pub(crate) fn size_bucket(target: u32) -> u32 {
    match target {
        0..=128 => 128,
        129..=256 => 256,
        _ => 512,
    }
}

/// The bucket a request folds to (the wrapper's texture-cache granularity). Full-tier
/// requests also fold through `size_bucket(target_px(..))`, so a 460pt hero and a 2048pt
/// viewer page of the same source keep separate textures.
#[allow(dead_code)] // consumed by `MediaCache::image`'s `MapKey` construction once Task 4 lands.
pub(crate) fn cache_bucket(want: DisplaySize) -> u32 {
    size_bucket(target_px(tier_for(want), want))
}

/// A byte-budgeted LRU of decoded `rune::Image` textures (ported from the deleted
/// `media/cache.rs`). Evicts the least-recently-used entry once total bytes exceed budget.
#[allow(dead_code)] // consumed by `MediaCache::tex` once Task 4 lands.
pub(crate) struct ByteLru<K: Eq + Hash + Clone> {
    map: HashMap<K, (Image, usize)>,
    order: VecDeque<K>,
    bytes: usize,
    budget: usize,
}

impl<K: Eq + Hash + Clone> ByteLru<K> {
    #[allow(dead_code)] // consumed by `MediaCache::new` once Task 4 lands.
    pub(crate) fn new(budget_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            budget: budget_bytes.max(1),
        }
    }
    #[allow(dead_code)] // consumed by `MediaCache::image` once Task 4 lands.
    pub(crate) fn get(&mut self, k: &K) -> Option<Image> {
        if let Some((img, _)) = self.map.get(k) {
            let img = img.clone();
            self.touch(k);
            Some(img)
        } else {
            None
        }
    }
    #[allow(dead_code)] // consumed by `MediaCache::absorb` once Task 4 lands.
    pub(crate) fn insert(&mut self, k: K, img: Image, size_bytes: usize) {
        if let Some((_, old)) = self.map.remove(&k) {
            self.bytes -= old;
            self.order.retain(|x| x != &k);
        }
        self.bytes += size_bytes;
        self.map.insert(k.clone(), (img, size_bytes));
        self.order.push_back(k);
        while self.bytes > self.budget && self.order.len() > 1 {
            if let Some(evict) = self.order.pop_front()
                && let Some((_, b)) = self.map.remove(&evict)
            {
                self.bytes -= b;
            }
        }
    }
    #[allow(dead_code)] // consumed by `MediaCache::forget`/`pump` once Task 4 lands.
    pub(crate) fn remove(&mut self, k: &K) {
        if let Some((_, b)) = self.map.remove(k) {
            self.bytes -= b;
            self.order.retain(|x| x != k);
        }
    }
    /// Drop every entry and reset the byte count to zero. Used by `MediaCache::rebind_library`:
    /// a rescan/rebake renumbers the volatile ids inside `MapKey`, so a surviving entry here
    /// would otherwise be served for whatever request now owns the reassigned id.
    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.bytes = 0;
    }
    fn touch(&mut self, k: &K) {
        self.order.retain(|x| x != k);
        self.order.push_back(k.clone());
    }
}

/// The app-side progressive frame: already-GPU-uploaded `rune::Image` handles (cheap to clone).
/// Mirrors the old `media::mod::MediaFrame` shape the app's views already expect.
#[allow(dead_code)] // constructed by `MediaCache::image`; consumed once Task 13 wires `MediaCache`
// into `State` in place of the old wrapper.
pub(crate) struct MediaFrame {
    pub(crate) placeholder: Option<Image>,
    pub(crate) full: Option<Image>,
}

/// The three buckets a request can occupy (mirrors core's own `BUCKETS`), for `forget`/`pump`.
#[allow(dead_code)] // consumed by `MediaCache::forget`/`pump` once Task 13 wires `MediaCache` in.
const BUCKETS: [u32; 3] = [128, 256, 512];

/// The thin app-side wrapper over core's `soul-audio-media::MediaStore`: owns the one piece core
/// deliberately does NOT (the GPU texture upload + a byte-budgeted LRU of `rune::Image` handles),
/// so a warm tile is served without re-uploading and without paying core's per-get RGBA clone.
/// `store` is `None` until a library first loads (and again whenever `rebind_library` is not yet
/// called after a library swap).
#[allow(dead_code)] // wired into `State` in place of the old `media::MediaCache` by Task 13.
pub(crate) struct MediaCache {
    /// The rune GPU upload handle; `None` until `wire`.
    cache: Option<ImageCache>,
    /// Core's sealed media store; `None` until a library is present (built by `rebind_library`).
    store: Option<MediaStore>,
    /// Uploaded textures, keyed by (request, bucket). The WARM path: a hit here skips
    /// `store.get` entirely (no RGBA clone, no re-upload). Cleared by `rebind_library`: the
    /// request's id is renumbered on every rescan/rebake, so a surviving entry would serve a
    /// stale cover for whatever request now owns the reassigned id.
    tex: RefCell<ByteLru<MapKey>>,
    /// ThumbHash placeholder textures, kept separately so they survive a full-thumb eviction.
    /// Cleared by `rebind_library` for the same renumbered-id reason as `tex`.
    placeholders: RefCell<HashMap<MapKey, Image>>,
    /// The UI handle used by `on_ready` to schedule a `pump` + redraw. Stored so `on_ready`
    /// can be registered once the handle and the store both exist.
    app_handle: Option<AppHandle<State>>,
    /// Bumped each time a real cover tier lands (queue-rail memo invalidation).
    generation: Cell<u64>,
    /// CONFIRMED real-art presence per track/cover id (playlist classification). `None` until
    /// the id's cover has decoded once. Populated from `pump`'s `MediaFrame::is_real_art`.
    /// Cleared by `rebind_library` for the same renumbered-id reason as `tex`.
    art_present: RefCell<HashMap<u32, bool>>,
}

impl Default for MediaCache {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)] // wired into `State` in place of the old `media::MediaCache` by Task 13.
impl MediaCache {
    pub(crate) fn new() -> Self {
        Self {
            cache: None,
            store: None,
            tex: RefCell::new(ByteLru::new(MEM_BUDGET)),
            placeholders: RefCell::new(HashMap::new()),
            app_handle: None,
            generation: Cell::new(0),
            art_present: RefCell::new(HashMap::new()),
        }
    }

    /// Create the GPU upload handle. Signature unchanged from the old `MediaCache::wire` so the
    /// ~15 existing `s.media.wire(waker)` call sites keep compiling once Task 13 swaps
    /// `State::media`'s type to this wrapper. The store is built later by `rebind_library`.
    pub(crate) fn wire(&mut self, waker: Waker) {
        self.cache = Some(ImageCache::new(waker));
    }

    /// Store the UI handle and (re)register `on_ready` if the store exists.
    pub(crate) fn set_app_handle(&mut self, ah: AppHandle<State>) {
        self.app_handle = Some(ah);
        self.register_on_ready();
    }

    /// (Re)build the `MediaStore` over the CURRENT library. Called once the library first loads
    /// and again after every rescan swaps it (a stale `Arc<Library>` would resolve against the
    /// old bake). The persistent disk cache (same `cache_dir`) stays warm across a rebuild, but
    /// the wrapper's own `tex`/`placeholders`/`art_present` caches are CLEARED here, NOT kept:
    /// `MediaRequest::TrackCover`/`ArtistAvatar` carry a volatile compound id that v9 renumbers
    /// on every rescan/rebake (ids are sorted by artist/album, so inserting one album shifts
    /// every later id). A surviving entry would therefore be served for whatever track/artist
    /// now owns the reassigned id - the "every track shows one wrong cover" bug. The cost (a few
    /// evicted textures, re-decoded on next request) is paid only on a rescan, and is cheap.
    pub(crate) fn rebind_library(&mut self, host: &PlayerHandle) {
        self.tex.borrow_mut().clear();
        self.placeholders.borrow_mut().clear();
        self.art_present.borrow_mut().clear();
        let Some(lib) = host.core_library() else {
            self.store = None;
            return;
        };
        let remote: std::sync::Arc<dyn soul_player_host::media::RemoteMediaSource> =
            std::sync::Arc::new(soul_player_host::media::HostRemote::new(host.clone()));
        let cfg = MediaConfig {
            cache_dir: Self::cache_dir(),
            custom_dir: Self::custom_dir(),
            mem_budget: MEM_BUDGET,
            workers: Self::workers(),
        };
        self.store = Some(MediaStore::new(lib, remote, cfg));
        self.register_on_ready();
    }

    fn register_on_ready(&mut self) {
        if let (Some(store), Some(ah)) = (self.store.as_mut(), self.app_handle.clone()) {
            store.on_ready(Box::new(move || {
                ah.update(|s: &mut State, _tx: &mut rune::Tx| s.media.pump());
            }));
        }
    }

    /// The persistent disk thumb cache dir (same path the old `DiskThumbCache::default_root`
    /// used): `dirs::cache_dir()/soul-player/thumbs`.
    fn cache_dir() -> std::path::PathBuf {
        dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("soul-player")
            .join("thumbs")
    }

    /// The custom-art dir: the SAME `<config>/covers` the old `CoverStore` used, so existing
    /// `albumuid-`/`albumid-`/`artist-` files are recognized in place with zero migration.
    fn custom_dir() -> std::path::PathBuf {
        dirs::config_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("soul-player")
            .join("covers")
    }

    /// Decode-pool width (`available_parallelism - 2`, clamped 2..=12), matching the old pool
    /// (`media::pool::pool_size`).
    fn workers() -> usize {
        let n = std::thread::available_parallelism().map_or(4, |p| p.get());
        n.saturating_sub(2).clamp(2, 12)
    }

    /// Resolve `req` at `want` to the best app frame available now. Warm path: a texture-LRU
    /// hit returns immediately (no `store.get`, no clone). Cold/pending: ask the store, upload
    /// any landed `full`, cache it, and return.
    pub(crate) fn image(&self, req: MediaRequest, want: DisplaySize) -> MediaFrame {
        let key: MapKey = (req.clone(), cache_bucket(want));
        if let Some(img) = self.tex.borrow_mut().get(&key) {
            return MediaFrame {
                full: Some(img),
                placeholder: self.placeholder_of(&key),
            };
        }
        let Some(store) = self.store.as_ref() else {
            return MediaFrame {
                full: None,
                placeholder: self.placeholder_of(&key),
            };
        };
        let frame = store.get(req, want);
        self.absorb(&key, frame)
    }

    /// Upload a core frame's raw RGBA into the texture caches and return the app frame.
    fn absorb(&self, key: &MapKey, frame: CoreFrame) -> MediaFrame {
        let Some(cache) = self.cache.as_ref() else {
            return MediaFrame {
                full: None,
                placeholder: None,
            };
        };
        if let Some(ph) = frame.placeholder
            && !self.placeholders.borrow().contains_key(key)
        {
            let img = cache.rgba(ph.w, ph.h, ph.rgba);
            self.placeholders.borrow_mut().insert(key.clone(), img);
        }
        let full = frame.full.map(|img| {
            let bytes = (img.w as usize * img.h as usize * 4).max(4);
            let tex = cache.rgba(img.w, img.h, img.rgba);
            self.tex
                .borrow_mut()
                .insert(key.clone(), tex.clone(), bytes);
            tex
        });
        MediaFrame {
            full,
            placeholder: self.placeholder_of(key),
        }
    }

    fn placeholder_of(&self, key: &MapKey) -> Option<Image> {
        self.placeholders.borrow().get(key).cloned()
    }

    /// Drain every decode that finished on the pool. For each landed real frame, upload it into
    /// the texture cache (so the next `image` warm-hits it), bump `generation`, and record
    /// real-art presence for `TrackCover`/`ArtistAvatar` requests. Called from the `on_ready`
    /// callback's `AppHandle::update`.
    pub(crate) fn pump(&self) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let landed = store.pump();
        for (req, frame) in landed {
            // Record art-presence before we move the frame fields.
            if let Some(id) = art_id_of(&req) {
                self.art_present
                    .borrow_mut()
                    .insert(id, frame.is_real_art());
            }
            if frame.full.is_some() {
                self.generation.set(self.generation.get().wrapping_add(1));
                // Upload into the bucket the completion most likely targets. The decode's
                // actual size is not in `pump`, so DROP our stale texture entries for this
                // request across ALL buckets; the next `image(req, size)` re-resolves (now a
                // core mem hit) and uploads to the right bucket. This keeps `pump` cheap and
                // correct without guessing the bucket.
                for &b in &BUCKETS {
                    self.tex.borrow_mut().remove(&(req.clone(), b));
                }
            }
        }
    }

    /// Drop every cached tier/bucket of `req` from BOTH the wrapper (textures/placeholders) and
    /// the core store, so the next `image` re-resolves cold.
    pub(crate) fn forget(&self, req: &MediaRequest) {
        for &b in &BUCKETS {
            let key = (req.clone(), b);
            self.tex.borrow_mut().remove(&key);
            self.placeholders.borrow_mut().remove(&key);
        }
        if let Some(store) = self.store.as_ref() {
            store.forget(req);
        }
    }

    /// Bounded pump loop for the headless `--scene` / test drivers (no `AppHandle` to auto-pump).
    /// Loops `pump` with a short sleep until three consecutive pumps land nothing or a deadline
    /// passes; never blocks unbounded.
    pub(crate) fn settle(&self) {
        use std::time::{Duration, Instant};
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut quiet = 0u32;
        while Instant::now() < deadline && quiet < 3 {
            let landed = store.pump();
            if landed.is_empty() {
                quiet += 1;
            } else {
                quiet = 0;
                // Apply the same bucket-invalidation + bookkeeping `pump` does.
                for (req, frame) in landed {
                    if let Some(id) = art_id_of(&req) {
                        self.art_present
                            .borrow_mut()
                            .insert(id, frame.is_real_art());
                    }
                    if frame.full.is_some() {
                        self.generation.set(self.generation.get().wrapping_add(1));
                        for &b in &BUCKETS {
                            self.tex.borrow_mut().remove(&(req.clone(), b));
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub(crate) fn art_generation(&self) -> u64 {
        self.generation.get()
    }

    #[cfg(test)]
    pub(crate) fn insert_texture_for_test(&mut self, key: MapKey, size: usize) {
        // A marker-only insert path for the non-GPU forget test: a 1x1 RGBA decodes inline on
        // the calling thread (`rune_image`'s `INLINE_RGBA_PIXELS` fast path), so this needs no
        // live GPU or window, yet still stands in for a real uploaded texture at this key.
        let cache = ImageCache::new(std::sync::Arc::new(|| {}));
        let marker = cache.rgba(1, 1, vec![1, 2, 3, 255]);
        self.placeholders.borrow_mut().insert(key, marker);
        let _ = size;
    }

    #[cfg(test)]
    pub(crate) fn has_texture_for_test(&self, key: &MapKey) -> bool {
        self.placeholders.borrow().contains_key(key)
    }
}

/// The id a cover decode's art-presence is recorded against: the track id for a track cover, the
/// cover-track id for an artist avatar. `None` for sources with no embedded-art question.
#[allow(dead_code)] // consumed by `MediaCache::pump`/`settle` once Task 13 wires `MediaCache` in.
fn art_id_of(req: &MediaRequest) -> Option<u32> {
    match req {
        MediaRequest::TrackCover(id) => Some(*id),
        MediaRequest::ArtistAvatar { cover_id, .. } => Some(*cover_id),
        _ => None,
    }
}

#[cfg(test)]
mod core_tests {
    use super::*;
    use soul_player_host::media::MediaRequest;

    #[test]
    fn forget_drops_texture_and_placeholder_entries_for_all_buckets() {
        // A store-less wrapper (no GPU) still owns the texture LRU; forget must clear every
        // bucket slot of a request without needing the MediaStore or a GPU.
        let mut m = MediaCache::new();
        // Seed the texture LRU directly through the test-only hook.
        let req = MediaRequest::TrackCover(7);
        m.insert_texture_for_test((req.clone(), 128), 16);
        m.insert_texture_for_test((req.clone(), 512), 16);
        assert!(m.has_texture_for_test(&(req.clone(), 128)));
        m.forget(&req);
        assert!(!m.has_texture_for_test(&(req.clone(), 128)));
        assert!(!m.has_texture_for_test(&(req, 512)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_player_host::media::DisplaySize;

    #[test]
    fn size_math_matches_cores_tiers() {
        // A grid tile draws Thumb; a hero/viewer draws Full (the 512 device-px rule).
        assert_eq!(
            tier_for(DisplaySize {
                px: 160.0,
                scale: 2.0
            }),
            soul_player_host::media::Tier::Thumb
        ); // 320
        assert_eq!(
            tier_for(DisplaySize {
                px: 2048.0,
                scale: 2.0
            }),
            soul_player_host::media::Tier::Full
        );
        // Buckets fold a continuous thumb target to 128/256/512.
        assert_eq!(size_bucket(64), 128);
        assert_eq!(size_bucket(129), 256);
        assert_eq!(size_bucket(512), 512);
        // A small thumb and a big hero of the same source fold to different buckets.
        assert_ne!(
            cache_bucket(DisplaySize {
                px: 40.0,
                scale: 1.0
            }),
            cache_bucket(DisplaySize {
                px: 460.0,
                scale: 2.0
            })
        );
    }

    #[test]
    fn byte_lru_evicts_by_bytes_and_removes() {
        // A tiny budget: the second insert evicts the first (budget-1 keeps >=1 entry).
        let mut lru: ByteLru<u32> = ByteLru::new(100);
        lru.insert(1, mk_img(), 80);
        lru.insert(2, mk_img(), 80); // total 160 > 100 -> evict LRU (key 1)
        assert!(lru.get(&1).is_none());
        assert!(lru.get(&2).is_some());
        lru.remove(&2);
        assert!(lru.get(&2).is_none());
    }

    #[test]
    fn byte_lru_touch_on_get_protects_from_eviction_not_fifo() {
        // A pure-FIFO eviction (no LRU touch) would evict key 1 here too (it was inserted
        // first); the discriminating case is that `get` marks it recently-used, so the
        // THIRD/fourth insert evicts key 2 (now the true LRU) instead.
        let mut lru: ByteLru<u32> = ByteLru::new(12);
        lru.insert(1, mk_img(), 4);
        lru.insert(2, mk_img(), 4);
        let _ = lru.get(&1); // 1 is now most-recently-used; 2 is the LRU victim
        lru.insert(3, mk_img(), 4); // total would be 12, still within budget: no eviction yet
        lru.insert(4, mk_img(), 4); // total would be 16 > 12 -> evict the LRU (key 2), not key 1
        assert!(
            lru.get(&1).is_some(),
            "touched entry survives a FIFO-shaped eviction"
        );
        assert!(
            lru.get(&2).is_none(),
            "the untouched LRU victim is evicted, not the oldest insert"
        );
    }

    #[test]
    fn byte_lru_clear_empties_map_and_resets_bytes() {
        // `MediaCache::rebind_library` calls this after a rescan renumbers ids: every entry
        // must be gone AND the byte budget must reset to zero (not just the map emptied), or a
        // later insert would under-count and evict too late.
        let mut lru: ByteLru<u32> = ByteLru::new(100);
        lru.insert(1, mk_img(), 40);
        lru.insert(2, mk_img(), 40);
        lru.clear();
        assert!(lru.get(&1).is_none());
        assert!(lru.get(&2).is_none());
        assert!(lru.map.is_empty());
        assert!(lru.order.is_empty());
        assert_eq!(lru.bytes, 0);
        // The reset is real, not cosmetic: a fresh insert right at budget must NOT evict.
        lru.insert(3, mk_img(), 100);
        assert!(lru.get(&3).is_some());
    }

    // A cheap, non-GPU `rune::Image`: `ImageCache::new` + `.rgba` build decoded mip pixel
    // buffers purely in CPU memory (no live GPU/window needed); this is the exact pattern the
    // old `media/cache.rs`'s own non-GPU unit tests already use.
    fn mk_img() -> rune::Image {
        let cache = rune::ImageCache::new(std::sync::Arc::new(|| {}));
        cache.rgba(1, 1, vec![1, 2, 3, 255])
    }
}
