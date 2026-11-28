//! The unified media-loading slice: every image the app shows flows through `MediaCache`.
//! Decoding happens in-app (image crate + jxl-oxide) on a priority pool, sized to the
//! display tier, cached to byte-budgeted memory + a disk thumb cache, with a ThumbHash
//! placeholder and a blur-up crossfade. Enforced by `crate::arch_tests` (Task 4).
#![forbid(unsafe_code)]
#![allow(dead_code)] // consumers/variants land in Tasks 4-7, mirroring scan_art.rs staging.

pub(crate) mod cache;
pub(crate) mod decode;
pub(crate) mod key;
pub(crate) mod pool;

pub(crate) use key::{DisplaySize, MediaKey, Tier};

use std::cell::RefCell;
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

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
    pool: Option<PoolHandle>,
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

impl MediaCache {
    pub(crate) fn new() -> Self {
        Self {
            cache: None,
            mem: RefCell::new(ByteLru::new(MEM_BUDGET)),
            inflight: RefCell::new(HashSet::new()),
            failed: RefCell::new(BoundedCache::new(FAILED_CAP)),
            has_art: RefCell::new(BoundedCache::new(16_384)),
            pool: None,
        }
    }

    pub(crate) fn wire(&mut self, waker: Waker) {
        self.cache = Some(ImageCache::new(waker));
        if self.pool.is_none() {
            self.pool = Some(PoolHandle::new(pool_size()));
        }
    }

    pub(crate) fn clear(&self) {
        self.mem.borrow_mut().clear();
        self.inflight.borrow_mut().clear();
        *self.failed.borrow_mut() = BoundedCache::new(FAILED_CAP);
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
        let ck = (key.clone(), tier);
        if let Some(img) = self.mem.borrow_mut().get(&ck) {
            return MediaFrame {
                placeholder: None,
                full: Some(img),
                tier,
                alpha: 1.0,
            };
        }
        if self.failed.borrow().get(&ck).is_none() && self.inflight.borrow_mut().insert(ck.clone())
        {
            self.schedule(key, tier, host, app_handle, want);
        }
        MediaFrame {
            placeholder: None,
            full: None,
            tier,
            alpha: 1.0,
        }
    }

    fn schedule(
        &self,
        key: MediaKey,
        tier: Tier,
        host: &PlayerHandle,
        app_handle: Option<AppHandle<crate::State>>,
        want: DisplaySize,
    ) {
        let max_px = target_px(tier, want);
        let produce = {
            let key = key.clone();
            let host = host.clone();
            move || produce(&host, &key, max_px, want)
        };
        match (app_handle, self.pool.as_ref()) {
            (Some(h), Some(pool)) => {
                let ck = (key, tier);
                let tok = token(&ck);
                pool.submit(
                    tok,
                    Priority::Visible,
                    Box::new(move || {
                        let p = produce();
                        h.update(move |s: &mut crate::State, _tx: &mut rune::Tx| {
                            s.media.finish(ck.0, ck.1, p)
                        });
                    }),
                );
            }
            _ => {
                // Headless (scenes/tests): decode inline so `Image::wait()` sees pixels.
                let p = produce();
                self.finish(key, tier, p);
            }
        }
    }

    pub(crate) fn finish(&self, key: MediaKey, tier: Tier, produced: Produced) {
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
                let size_bytes = (w * h * 4) as usize;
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
                let px = (want.px * want.scale).clamp(64.0, 320.0) as u32;
                Produced::Encoded {
                    bytes: generated_cover::render_png(*seed, px),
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
        MediaKey::Generated(seed) => {
            let px = (want.px * want.scale).clamp(64.0, 320.0) as u32;
            Produced::Encoded {
                bytes: generated_cover::render_png(*seed, px),
                mime: "image/png".into(),
                px: want.px,
                scale: want.scale,
            }
        }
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

    #[test]
    fn generated_key_decodes_inline_headless_and_memoizes() {
        let mut media = MediaCache::new();
        media.wire(std::sync::Arc::new(|| {}));
        let want = DisplaySize {
            px: 160.0,
            scale: 2.0,
        };
        // First call schedules + (headless) decodes inline, so the texture is cached now.
        let _ = media.image(
            MediaKey::Generated(42),
            &PlayerHandle::offline(),
            None,
            want,
        );
        let hit = media
            .cached(MediaKey::Generated(42), Tier::Thumb)
            .expect("decoded inline");
        assert!(hit.wait().is_ok(), "generated cover produces real pixels");
        // Second call is a pure memory hit (same handle id).
        let frame = media.image(
            MediaKey::Generated(42),
            &PlayerHandle::offline(),
            None,
            want,
        );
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
        let want = DisplaySize {
            px: 160.0,
            scale: 2.0,
        };
        // An art-less track id on an offline host -> host.art is None -> Failed.
        let _ = media.image(
            MediaKey::TrackEmbedded(999),
            &PlayerHandle::offline(),
            None,
            want,
        );
        assert!(
            media
                .cached(MediaKey::TrackEmbedded(999), Tier::Thumb)
                .is_none()
        );
        // Negative-cached: a second call does not re-insert inflight.
        let _ = media.image(
            MediaKey::TrackEmbedded(999),
            &PlayerHandle::offline(),
            None,
            want,
        );
        assert!(
            media
                .failed
                .borrow()
                .get(&(MediaKey::TrackEmbedded(999), Tier::Thumb))
                .is_some()
        );
    }
}
