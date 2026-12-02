//! The thin app-side wrapper over core's `soul-audio-media::MediaStore`. Core is GPU-free
//! and returns raw RGBA `Image`; this wrapper owns the single piece core deliberately does
//! NOT: the GPU texture upload + a byte-budgeted LRU of `rune::Image` handles, so a warm
//! tile is served without re-uploading (and without paying core's per-get RGBA clone).
#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

use rune::Image;
use soul_player_host::media::{DisplaySize, Tier};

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
    fn touch(&mut self, k: &K) {
        self.order.retain(|x| x != k);
        self.order.push_back(k.clone());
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

    // A cheap, non-GPU `rune::Image`: `ImageCache::new` + `.rgba` build decoded mip pixel
    // buffers purely in CPU memory (no live GPU/window needed); this is the exact pattern the
    // old `media/cache.rs`'s own non-GPU unit tests already use.
    fn mk_img() -> rune::Image {
        let cache = rune::ImageCache::new(std::sync::Arc::new(|| {}));
        cache.rgba(1, 1, vec![1, 2, 3, 255])
    }
}
