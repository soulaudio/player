use std::collections::HashMap;
use std::hash::Hash;

use rune::Image;

/// One cached texture plus its position in the recency list. `prev`/`next` are slot
/// indices into [`ByteLru::slots`], NOT keys, so relinking never clones a key.
struct Slot<K> {
    key: K,
    img: Image,
    size: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

/// A byte-budgeted LRU of decoded textures. Unlike `BoundedCache` (count-bounded FIFO),
/// this evicts the least-recently-*used* entry once total decoded bytes exceed `budget`,
/// because a 256px thumb and a 2048px viewer page differ ~64x in bytes.
///
/// The recency order is an intrusive doubly-linked list over an arena of [`Slot`]s, so
/// get/insert/evict/remove are all O(1): a warm hit (the per-frame hot path, run for every
/// visible card every commit) only relinks three indices and clones the texture handle, it
/// never scans the order list. Freed slots are recycled through `free`; keys are cloned
/// exactly once, at insert, not on every touch.
pub(crate) struct ByteLru<K: Eq + Hash + Clone> {
    map: HashMap<K, usize>,      // key -> live slot index
    slots: Vec<Option<Slot<K>>>, // arena; None = recyclable hole
    free: Vec<usize>,            // indices of the holes
    head: Option<usize>,         // least recently used (evict here)
    tail: Option<usize>,         // most recently used
    bytes: usize,
    budget: usize,
}

impl<K: Eq + Hash + Clone> ByteLru<K> {
    pub(crate) fn new(budget_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            slots: Vec::new(),
            free: Vec::new(),
            head: None,
            tail: None,
            bytes: 0,
            budget: budget_bytes.max(1),
        }
    }

    pub(crate) fn get(&mut self, k: &K) -> Option<Image> {
        let i = *self.map.get(k)?;
        let img = self.slot(i).img.clone();
        self.touch(i);
        Some(img)
    }

    pub(crate) fn insert(&mut self, k: K, img: Image, size_bytes: usize) {
        if let Some(&i) = self.map.get(&k) {
            // Replace in place: swap the texture, re-budget, and promote to MRU.
            let old = self.slot(i).size;
            self.bytes = self.bytes - old + size_bytes;
            let s = self.slot_mut(i);
            s.img = img;
            s.size = size_bytes;
            self.touch(i);
        } else {
            let slot = Slot {
                key: k.clone(),
                img,
                size: size_bytes,
                prev: None,
                next: None,
            };
            let i = match self.free.pop() {
                Some(idx) => {
                    self.slots[idx] = Some(slot);
                    idx
                }
                None => {
                    self.slots.push(Some(slot));
                    self.slots.len() - 1
                }
            };
            self.map.insert(k, i);
            self.bytes += size_bytes;
            self.link_back(i);
        }
        while self.bytes > self.budget && self.map.len() > 1 {
            let Some(h) = self.head else { break };
            self.evict(h);
        }
    }

    /// Drop one entry (if present), reclaiming its bytes. Used to invalidate a custom-cover
    /// texture when its file is replaced in place (see `MediaCache::forget_path`).
    pub(crate) fn remove(&mut self, k: &K) {
        if let Some(i) = self.map.remove(k) {
            self.unlink(i);
            let slot = self.slots[i].take().expect("live slot");
            self.bytes -= slot.size;
            self.free.push(i);
        }
    }

    fn slot(&self, i: usize) -> &Slot<K> {
        self.slots[i].as_ref().expect("live slot")
    }

    fn slot_mut(&mut self, i: usize) -> &mut Slot<K> {
        self.slots[i].as_mut().expect("live slot")
    }

    /// Move slot `i` to the MRU end. No-op when it is already there.
    fn touch(&mut self, i: usize) {
        if self.tail == Some(i) {
            return;
        }
        self.unlink(i);
        self.link_back(i);
    }

    /// Detach slot `i` from the list, patching its neighbours (and head/tail).
    fn unlink(&mut self, i: usize) {
        let (prev, next) = {
            let s = self.slot(i);
            (s.prev, s.next)
        };
        match prev {
            Some(p) => self.slot_mut(p).next = next,
            None => self.head = next,
        }
        match next {
            Some(n) => self.slot_mut(n).prev = prev,
            None => self.tail = prev,
        }
        let s = self.slot_mut(i);
        s.prev = None;
        s.next = None;
    }

    /// Append slot `i` at the MRU (tail) end. `i` must be unlinked.
    fn link_back(&mut self, i: usize) {
        let old_tail = self.tail;
        {
            let s = self.slot_mut(i);
            s.prev = old_tail;
            s.next = None;
        }
        match old_tail {
            Some(t) => self.slot_mut(t).next = Some(i),
            None => self.head = Some(i),
        }
        self.tail = Some(i);
    }

    /// Unlink, drop, and recycle slot `i`, reclaiming its bytes.
    fn evict(&mut self, i: usize) {
        self.unlink(i);
        let slot = self.slots[i].take().expect("live slot");
        self.map.remove(&slot.key);
        self.bytes -= slot.size;
        self.free.push(i);
    }

    /// Drop every entry (used by the test-only `MediaCache::evict_mem_for_test`, which emulates
    /// LRU eviction so a cached placeholder can be observed without its full thumb).
    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.slots.clear();
        self.free.clear();
        self.head = None;
        self.tail = None;
        self.bytes = 0;
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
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

    #[test]
    fn touch_reorders_across_many_entries_so_eviction_picks_the_true_lru() {
        let mut lru = ByteLru::<u32>::new(16); // 4 entries of 4 bytes
        for k in 1..=4 {
            lru.insert(k, img(), 4);
        }
        // Use them out of order; the recency order becomes 2,4,1,3 (3 most recent).
        let _ = lru.get(&2);
        let _ = lru.get(&4);
        let _ = lru.get(&1);
        let _ = lru.get(&3);
        lru.insert(5, img(), 4); // over budget -> evict the LRU, which is key 2
        assert!(lru.get(&2).is_none(), "the true LRU (key 2) is evicted");
        for k in [1, 3, 4, 5] {
            assert!(lru.get(&k).is_some(), "key {k} survives");
        }
        assert_eq!(lru.len(), 4);
    }

    #[test]
    fn remove_reclaims_bytes_and_keeps_the_list_consistent() {
        let mut lru = ByteLru::<u32>::new(100);
        for k in 1..=3 {
            lru.insert(k, img(), 4);
        }
        lru.remove(&2); // unlink a middle node
        assert_eq!(lru.bytes(), 8);
        assert!(lru.get(&2).is_none());
        // The neighbours 1 and 3 are still reachable and still order correctly.
        let _ = lru.get(&1); // 1 -> MRU, so 3 is now LRU
        lru.insert(9, img(), 4);
        lru.insert(10, img(), 4); // budget is roomy; just exercise links
        assert!(lru.get(&1).is_some() && lru.get(&3).is_some());
        assert_eq!(lru.len(), 4);
    }

    #[test]
    fn evicted_slots_are_recycled_without_corrupting_order() {
        let mut lru = ByteLru::<u32>::new(8); // only 2 live at a time
        for k in 1..=6 {
            lru.insert(k, img(), 4); // each insert evicts the oldest, freeing a slot to reuse
        }
        // Only the last two inserts survive, in the right order.
        assert!(lru.get(&5).is_some());
        assert!(lru.get(&6).is_some());
        for k in 1..=4 {
            assert!(lru.get(&k).is_none(), "key {k} was evicted");
        }
        assert_eq!(lru.len(), 2);
        assert!(lru.bytes() <= 8);
    }
}
