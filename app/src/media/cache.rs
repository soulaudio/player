// Transient: `remove` lost its last non-test caller when production moved to media_v2; this
// module is deleted in the finalize.
#![allow(dead_code)]
use std::collections::HashMap;
use std::collections::VecDeque;
use std::hash::Hash;

use rune::Image;

/// A byte-budgeted LRU of decoded textures. Unlike `BoundedCache` (count-bounded FIFO),
/// this evicts the least-recently-*used* entry once total decoded bytes exceed `budget`,
/// because a 256px thumb and a 2048px viewer page differ ~64x in bytes.
pub(crate) struct ByteLru<K: Eq + Hash + Clone> {
    map: HashMap<K, (Image, usize)>,
    order: VecDeque<K>, // front = least recently used
    bytes: usize,
    budget: usize,
}

impl<K: Eq + Hash + Clone> ByteLru<K> {
    pub(crate) fn new(budget_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            budget: budget_bytes.max(1),
        }
    }

    pub(crate) fn get(&mut self, k: &K) -> Option<Image> {
        if let Some((img, _)) = self.map.get(k) {
            let img = img.clone();
            self.touch(k);
            Some(img)
        } else {
            None
        }
    }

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

    /// Drop one entry (if present), reclaiming its bytes. Used to invalidate a custom-cover
    /// texture when its file is replaced in place (see `MediaCache::forget_path`).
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

    /// Drop every entry (used by the test-only `MediaCache::evict_mem_for_test`, which emulates
    /// LRU eviction so a cached placeholder can be observed without its full thumb).
    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.bytes = 0;
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A 1x1 decoded texture, ~4 bytes, created via a headless ImageCache.
    fn img() -> Image {
        let cache = rune::ImageCache::new(std::sync::Arc::new(|| {}));
        cache.rgba(1, 1, vec![1, 2, 3, 255])
    }

    #[test]
    fn evicts_by_bytes_not_count_and_keeps_recently_used() {
        let mut lru = ByteLru::<u32>::new(10); // budget 10 bytes
        lru.insert(1, img(), 4);
        lru.insert(2, img(), 4);
        let _ = lru.get(&1); // 1 is now most-recently-used
        lru.insert(3, img(), 4); // total would be 12 > 10 -> evict LRU (key 2)
        assert!(lru.get(&1).is_some(), "recently used survives");
        assert!(lru.get(&2).is_none(), "LRU victim evicted by bytes");
        assert!(lru.get(&3).is_some());
        assert!(lru.bytes() <= 10);
    }
}
