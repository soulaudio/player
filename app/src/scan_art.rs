//! Decode an album scan's bytes to a Rune GPU texture, cached two-tier (small grid
//! thumbs, a few full-size viewer pages), bounded. Built-in formats go through Rune's
//! `ImageCache` (its own 4-thread pool + mips); JPEG XL is decoded by `jxl-oxide` on a
//! serialized app worker and handed over as straight-alpha sRGB RGBA8 via `ImageCache::rgba`.
//! Sibling to `views::player::ArtCache` (different key space + lifetimes). UI-thread-free:
//! bytes are read and JXL is decoded off the UI thread.
#![forbid(unsafe_code)]
// The cache's request/finish/clear surface and the pure `decode_kind`/`scan_stamp`/
// `decode_jxl_rgba` helpers gain their non-test callers in the gallery views
// (Phase 1 Tasks 4-6); the state field + `setup_art` wiring land this task.
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::HashSet;

use rune::{Image, ImageCache, Waker};
use soul_player_host::{AlbumUidRef, ImageFormat, PlayerHandle};

use crate::scans::ScanItem;
use crate::views::player::BoundedCache;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Tier {
    Thumb,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ScanKey {
    pub source_uid: u64,
    pub album_uid: u32,
    pub index: u32,
    pub tier: Tier,
    /// `content_key` when non-zero, else a mix of `(size, mtime_s)`.
    pub stamp: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decode {
    ImageCrate,
    Jxl,
    Broken,
}

/// Which decoder a side image is routed to. Built-in raster formats ride Rune's
/// `ImageCache` pool; JPEG XL needs `jxl-oxide`; AVIF/HEIC and unknown formats have no
/// in-tree decoder, so they resolve to the broken-image placeholder (never a crash).
pub(crate) fn decode_kind(format: Option<ImageFormat>) -> Decode {
    match format {
        Some(ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Webp)
        | Some(ImageFormat::Gif | ImageFormat::Bmp | ImageFormat::Tiff) => Decode::ImageCrate,
        Some(ImageFormat::Jxl) => Decode::Jxl,
        Some(ImageFormat::Avif | ImageFormat::Heic) | None => Decode::Broken,
    }
}

/// The cache-invalidation stamp for a side image: core's content hash when it has one,
/// else a cheap mix of `(size, mtime_s)` so a re-saved scan still misses the old texture.
pub(crate) fn scan_stamp(content_key: u64, size: u64, mtime_s: u32) -> u64 {
    if content_key != 0 {
        content_key
    } else {
        // a cheap non-crypto mix of (size, mtime): no hashing crate needed
        size.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (u64::from(mtime_s).rotate_left(32))
    }
}

impl ScanKey {
    fn new(album: AlbumUidRef, item: &ScanItem, tier: Tier) -> Self {
        Self {
            source_uid: album.source_uid,
            album_uid: album.album_uid,
            index: item.index,
            tier,
            stamp: scan_stamp(item.content_key, item.size, item.mtime_s),
        }
    }
}

/// A decode result produced off the UI thread, turned into an `Image` on the UI thread.
pub(crate) enum Produced {
    Encoded {
        bytes: Vec<u8>,
        mime: String,
        px: f32,
        scale: f32,
    },
    Rgba {
        w: u32,
        h: u32,
        rgba: Vec<u8>,
    },
    Failed,
}

/// Grid thumbs are many and small; a browse should keep a few screens' worth live.
const THUMB_CAP: usize = 256;
/// Full-size viewer pages are large; only the current page and a little lookahead.
const FULL_CAP: usize = 8;

pub(crate) struct ScanArtCache {
    cache: Option<ImageCache>,
    thumbs: RefCell<BoundedCache<ScanKey, Image>>,
    full: RefCell<BoundedCache<ScanKey, Image>>,
    inflight: RefCell<HashSet<ScanKey>>,
}

impl Default for ScanArtCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ScanArtCache {
    pub(crate) fn new() -> Self {
        Self {
            cache: None,
            thumbs: RefCell::new(BoundedCache::new(THUMB_CAP)),
            full: RefCell::new(BoundedCache::new(FULL_CAP)),
            inflight: RefCell::new(HashSet::new()),
        }
    }

    /// Wire the app's `Waker` so a finished decode wakes a redraw (`setup_art`).
    pub(crate) fn wire(&mut self, waker: Waker) {
        self.cache = Some(ImageCache::new(waker));
    }

    /// Drop every cached texture and in-flight marker (e.g. on a library swap).
    pub(crate) fn clear(&self) {
        *self.thumbs.borrow_mut() = BoundedCache::new(THUMB_CAP);
        *self.full.borrow_mut() = BoundedCache::new(FULL_CAP);
        self.inflight.borrow_mut().clear();
    }

    fn tier(&self, tier: Tier) -> &RefCell<BoundedCache<ScanKey, Image>> {
        match tier {
            Tier::Thumb => &self.thumbs,
            Tier::Full => &self.full,
        }
    }

    /// Returns the texture if cached (or, headless, if it just decoded inline); otherwise
    /// `None` and enqueues one decode. A `Decode::Broken` item is never fetched; the view
    /// draws the broken-image placeholder for it.
    // The grid/viewer call sites (Tasks 4-6) supply all of these: the tier, the album +
    // item being drawn, the host to read bytes, the UI handle to marshal back on, and the
    // cell's size/scale; they do not reduce to a struct without churn here.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn request(
        &self,
        tier: Tier,
        album: AlbumUidRef,
        item: &ScanItem,
        host: &PlayerHandle,
        app_handle: Option<rune::AppHandle<crate::State>>,
        scale: f32,
        px: f32,
    ) -> Option<Image> {
        let key = ScanKey::new(album, item, tier);
        if let Some(img) = self.tier(tier).borrow().get(&key) {
            return Some(img.clone());
        }
        if decode_kind(item.format) == Decode::Broken {
            return None;
        }
        if !self.inflight.borrow_mut().insert(key) {
            return None; // already queued
        }
        let (index, format) = (item.index, item.format);
        let produce =
            move |host: &PlayerHandle| produce(host, album, index, format, tier, px, scale);
        match app_handle {
            Some(h) => {
                let host = host.clone();
                std::thread::spawn(move || {
                    let p = produce(&host);
                    h.update(move |s: &mut crate::State, _tx: &mut rune::Tx| {
                        s.scan_art.finish(tier, key, p)
                    });
                });
                None
            }
            None => {
                // Headless (scenes/tests): decode inline so `Image::wait()` sees real pixels.
                let p = produce(host);
                self.finish(tier, key, p);
                self.tier(tier).borrow().get(&key).cloned()
            }
        }
    }

    /// Land a produced decode on the UI thread: hand the bytes to Rune and cache the handle.
    /// A `Failed` decode caches nothing, so the view keeps drawing the broken placeholder.
    pub(crate) fn finish(&self, tier: Tier, key: ScanKey, produced: Produced) {
        self.inflight.borrow_mut().remove(&key);
        let Some(cache) = self.cache.as_ref() else {
            return;
        };
        let image = match produced {
            Produced::Encoded {
                bytes,
                mime,
                px,
                scale,
            } => cache.load_mime(bytes, &mime, px, scale),
            Produced::Rgba { w, h, rgba } => cache.rgba(w, h, rgba),
            Produced::Failed => return, // uncached -> view shows the broken placeholder
        };
        self.tier(tier).borrow_mut().insert(key, image);
    }

    /// Test-only: the live texture for `key`, if cached (no decode triggered).
    #[cfg(test)]
    pub(crate) fn cached(&self, tier: Tier, key: ScanKey) -> Option<Image> {
        self.tier(tier).borrow().get(&key).cloned()
    }

    /// Test-only: live texture count in a tier (to assert the bound holds).
    #[cfg(test)]
    pub(crate) fn tier_len(&self, tier: Tier) -> usize {
        self.tier(tier).borrow().len()
    }
}

/// Off-UI-thread: fetch bytes and (for JXL) decode + downscale. Mime/encoded bytes for
/// built-in formats are handed to Rune's pool on the UI thread by `finish`.
fn produce(
    host: &PlayerHandle,
    album: AlbumUidRef,
    index: u32,
    format: Option<ImageFormat>,
    tier: Tier,
    px: f32,
    scale: f32,
) -> Produced {
    let Ok(side) = host.side_bytes(album, index) else {
        return Produced::Failed;
    };
    match decode_kind(format) {
        Decode::ImageCrate => Produced::Encoded {
            bytes: side.bytes,
            mime: side.mime,
            px,
            scale,
        },
        Decode::Jxl => match decode_jxl_rgba(&side.bytes) {
            Ok((w, h, rgba)) => {
                let target = match tier {
                    Tier::Thumb => (px * scale).round().clamp(64.0, 512.0) as u32,
                    Tier::Full => 8192u32.min(((px * scale).round() as u32).max(1024)),
                };
                let (w, h, rgba) = downscale_rgba(w, h, rgba, target);
                Produced::Rgba { w, h, rgba }
            }
            Err(_) => Produced::Failed,
        },
        Decode::Broken => Produced::Failed,
    }
}

/// Decode a JPEG XL to 8-bit straight-alpha sRGB RGBA (one 2D keyframe). `jxl-oxide` is
/// pinned at `0.11`; `render_frame` + `image_all_channels` are its 0.11 accessors.
pub(crate) fn decode_jxl_rgba(bytes: &[u8]) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    use jxl_oxide::JxlImage;
    // `jxl-oxide`'s error is a boxed `dyn Error`, which `?` can't lift into `anyhow` directly.
    let image = JxlImage::builder()
        .read(std::io::Cursor::new(bytes))
        .map_err(|e| anyhow::anyhow!("jxl read: {e}"))?;
    let render = image
        .render_frame(0)
        .map_err(|e| anyhow::anyhow!("jxl render: {e}"))?;
    let fb = render.image_all_channels();
    let (w, h, ch) = (fb.width() as u32, fb.height() as u32, fb.channels());
    let src = fb.buf(); // &[f32], row-major, `ch` channels
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    for px in src.chunks_exact(ch) {
        match ch {
            1 => {
                let g = to8(px[0]);
                out.extend_from_slice(&[g, g, g, 255]);
            }
            2 => {
                let g = to8(px[0]);
                out.extend_from_slice(&[g, g, g, to8(px[1])]);
            }
            3 => out.extend_from_slice(&[to8(px[0]), to8(px[1]), to8(px[2]), 255]),
            _ => out.extend_from_slice(&[to8(px[0]), to8(px[1]), to8(px[2]), to8(px[3])]),
        }
    }
    Ok((w, h, out))
}

/// Downscale RGBA so the longest side <= `max_px` (in-tree `image`, no new dep). Never upscales.
fn downscale_rgba(w: u32, h: u32, rgba: Vec<u8>, max_px: u32) -> (u32, u32, Vec<u8>) {
    let longest = w.max(h);
    if longest <= max_px || longest == 0 {
        return (w, h, rgba);
    }
    let Some(img) = image::RgbaImage::from_raw(w, h, rgba) else {
        return (w, h, Vec::new());
    };
    let scale = max_px as f32 / longest as f32;
    let (nw, nh) = (
        (w as f32 * scale).round().max(1.0) as u32,
        (h as f32 * scale).round().max(1.0) as u32,
    );
    let small = image::imageops::thumbnail(&img, nw, nh);
    (nw, nh, small.into_raw())
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_player_host::{ImageFormat, SideRole};

    #[test]
    fn decode_kind_picks_rgba_only_for_jxl_and_broken_for_avif_heic_unknown() {
        assert_eq!(decode_kind(Some(ImageFormat::Jpeg)), Decode::ImageCrate);
        assert_eq!(decode_kind(Some(ImageFormat::Tiff)), Decode::ImageCrate);
        assert_eq!(decode_kind(Some(ImageFormat::Jxl)), Decode::Jxl);
        assert_eq!(decode_kind(Some(ImageFormat::Avif)), Decode::Broken);
        assert_eq!(decode_kind(Some(ImageFormat::Heic)), Decode::Broken);
        assert_eq!(decode_kind(None), Decode::Broken);
    }

    #[test]
    fn scan_stamp_uses_content_key_when_nonzero_else_size_and_mtime() {
        assert_eq!(scan_stamp(0xABCD, 10, 20), 0xABCD);
        let a = scan_stamp(0, 10, 20);
        let b = scan_stamp(0, 11, 20);
        assert_ne!(a, b, "a size change changes the stamp");
    }

    #[test]
    fn decode_jxl_rgba_decodes_a_tiny_fixture_to_rgba8() {
        let bytes = include_bytes!("testdata/tiny.jxl");
        let (w, h, rgba) = decode_jxl_rgba(bytes).expect("tiny.jxl decodes");
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        assert!(w >= 1 && h >= 1);
    }

    #[test]
    fn decode_jxl_rgba_errs_on_truncated_bytes_without_panicking() {
        assert!(decode_jxl_rgba(b"not a jxl").is_err());
    }

    // ---- Cache-level behaviour (headless, no PlayerHandle needed) -------------------------

    fn item(index: u32, format: ImageFormat, content_key: u64) -> ScanItem {
        ScanItem {
            index,
            role: SideRole::Front,
            disc: 0,
            format: Some(format),
            dims: Some((2, 2)),
            name: format!("s{index}.img"),
            content_key,
            size: 100,
            mtime_s: 0,
        }
    }

    fn album() -> AlbumUidRef {
        AlbumUidRef {
            source_uid: 7,
            album_uid: 3,
        }
    }

    fn rgba1x1(tint: u16) -> Produced {
        Produced::Rgba {
            w: 1,
            h: 1,
            rgba: vec![(tint & 0xff) as u8, (tint >> 8) as u8, 0, 255],
        }
    }

    #[test]
    fn a_content_change_mints_a_new_key_so_it_misses_the_old_texture() {
        // Stamp drives the key, so re-saved bytes (a new content_key) never serve the stale
        // decode; identical items collide (a true cache hit).
        let a = ScanKey::new(album(), &item(0, ImageFormat::Jpeg, 0xAAAA), Tier::Thumb);
        let same = ScanKey::new(album(), &item(0, ImageFormat::Jpeg, 0xAAAA), Tier::Thumb);
        let changed = ScanKey::new(album(), &item(0, ImageFormat::Jpeg, 0xBBBB), Tier::Thumb);
        assert_eq!(a, same, "identical content maps to one key");
        assert_ne!(a, changed, "a content change invalidates the key");
        // The two tiers never collide for the same side.
        let full = ScanKey::new(album(), &item(0, ImageFormat::Jpeg, 0xAAAA), Tier::Full);
        assert_ne!(a, full, "thumb and full are distinct keys");
    }

    #[test]
    fn finish_caches_a_decode_a_hit_shares_the_handle_and_a_failure_caches_nothing() {
        let mut cache = ScanArtCache::new();
        cache.wire(std::sync::Arc::new(|| {}));
        let key = ScanKey::new(album(), &item(0, ImageFormat::Jxl, 1), Tier::Thumb);

        cache.finish(Tier::Thumb, key, rgba1x1(0x0102));
        let first = cache.cached(Tier::Thumb, key).expect("cached after finish");
        let second = cache.cached(Tier::Thumb, key).expect("still cached");
        assert_eq!(
            first.id(),
            second.id(),
            "a hit returns the same handle, no re-decode"
        );

        // A failed decode is never cached: the view falls back to the broken placeholder.
        let miss = ScanKey::new(album(), &item(1, ImageFormat::Jxl, 2), Tier::Thumb);
        cache.finish(Tier::Thumb, miss, Produced::Failed);
        assert!(
            cache.cached(Tier::Thumb, miss).is_none(),
            "a failure caches nothing"
        );
    }

    #[test]
    fn the_thumb_tier_evicts_under_its_bound_and_never_grows_unbounded() {
        let mut cache = ScanArtCache::new();
        cache.wire(std::sync::Arc::new(|| {}));
        for i in 0..(THUMB_CAP as u32 + 32) {
            let key = ScanKey::new(
                album(),
                &item(i, ImageFormat::Jxl, u64::from(i) + 1),
                Tier::Thumb,
            );
            cache.finish(Tier::Thumb, key, rgba1x1(i as u16));
        }
        assert_eq!(
            cache.tier_len(Tier::Thumb),
            THUMB_CAP,
            "the tier is bounded at THUMB_CAP, not unbounded"
        );
        // The full tier was never touched.
        assert_eq!(cache.tier_len(Tier::Full), 0);
    }
}
