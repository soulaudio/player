//! The thin app-side wrapper over core's `soul-audio-media::MediaStore`. Core is GPU-free
//! and returns raw RGBA `Image`; this wrapper owns the single piece core deliberately does
//! NOT: the GPU texture upload + a byte-budgeted LRU of `rune::Image` handles, so a warm
//! tile is served without re-uploading (and without paying core's per-get RGBA clone).
#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
#[cfg(test)]
use std::collections::HashSet;
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::path::{Path, PathBuf};

use rune::{AppHandle, Image, ImageCache, Waker};
use soul_player_host::media::{
    AlbumKey, DisplaySize, MediaConfig, MediaEntity, MediaFrame as CoreFrame, MediaRequest,
    MediaStore, Tier, decode_local_image,
};
use soul_player_host::{AlbumUidRef, PlayerHandle};

use crate::State;
use crate::scans::ScanItem;

/// Decoded-texture memory budget (bytes) for the main catalog-cover LRU (`tex`). 160 MB, matching
/// the old `MediaCache::MEM_BUDGET`.
pub(crate) const MEM_BUDGET: usize = 160 * 1024 * 1024;

/// Memory budget (bytes) for the arbitrary-file texture LRU (`path_tex`): playlist custom covers,
/// file-path detail heroes, the crop preview. Far smaller than `tex`'s budget because only a handful
/// of these are ever live at once; the old code reused the full 160 MB `tex` budget here, letting
/// `path_tex` balloon to a second 160 MB. A single oversize entry (e.g. a large crop preview) still
/// survives alone via the LRU's keep-at-least-one guard.
pub(crate) const PATH_TEX_BUDGET: usize = 64 * 1024 * 1024;

/// Memory budget (bytes) for the ThumbHash placeholder LRU (`placeholders`). These are tiny
/// (~ThumbHash-sized) GPU textures, but the map was UNBOUNDED and only ever cleared by a library
/// rebind, so browsing a huge library pinned one placeholder texture per visited cover forever. A
/// modest cap (thousands of placeholders) keeps the low-res stand-in warm for recently seen covers
/// while bounding growth; an evicted placeholder whose full tier is gone just re-decodes on request.
const PLACEHOLDER_BUDGET: usize = 16 * 1024 * 1024;

/// Memory budget (bytes) for the generated-cover FLOOR LRU (`gen_floor`). Each entry is a single
/// [`GEN_FLOOR_PX`]-square texture (~4 KB). The map was UNBOUNDED and NEVER cleared (not even on
/// rebind, since it is seed-keyed and library-independent), so over a long session it accumulated one
/// texture per distinct art-less name. A cap bounds it; an evicted floor is sub-millisecond to
/// re-render on demand.
const GEN_FLOOR_BUDGET: usize = 8 * 1024 * 1024;

/// Side (device px) of the synchronous generated-cover FLOOR render (see
/// [`MediaCache::generated_floor`]). Tiny: it only ever draws upscaled-and-soft beneath the full
/// tier, so it is sub-millisecond to render and a smooth gradient upscales cleanly.
const GEN_FLOOR_PX: u32 = 32;

/// The texture-cache slot: a request plus the resolution bucket, so a 40pt tile and a 460pt
/// hero of the SAME source never collide on one texture. The request is core's `MediaRequest`.
pub(crate) type MapKey = (soul_player_host::media::MediaRequest, u32);

/// The display-size to tier rule (ported from the deleted `media/key.rs`): a tile (<= 512
/// device px) draws Thumb; a larger request draws Full.
pub(crate) fn tier_for(want: DisplaySize) -> Tier {
    if (want.px * want.scale).round() <= 512.0 {
        Tier::Thumb
    } else {
        Tier::Full
    }
}

/// Target longest-side pixels for a tier (device px).
pub(crate) fn target_px(tier: Tier, want: DisplaySize) -> u32 {
    let dev = (want.px * want.scale).round();
    match tier {
        Tier::Placeholder => 32,
        Tier::Thumb => dev.clamp(64.0, 512.0) as u32,
        Tier::Full => 8192u32.min((dev as u32).max(1024)),
    }
}

/// Fold a target (longest-side device px) to a canonical cache bucket. Thumb targets fold to
/// 128/256/512; Full targets (>= 1024) get their OWN larger buckets (1024/2048/4096) rather than
/// all collapsing onto the 512 ceiling. Without the Full buckets a hero or a full-screen viewer
/// (Full tier, 1024..8192 px) shared bucket 512 with a grid thumbnail, so its request WARM-HIT the
/// small cached thumb and never decoded its full tier (a permanently-soft hero on any HiDPI scale).
/// Must stay in sync with [`BUCKETS`].
pub(crate) fn size_bucket(target: u32) -> u32 {
    match target {
        0..=128 => 128,
        129..=256 => 256,
        257..=512 => 512,
        513..=1024 => 1024,
        1025..=2048 => 2048,
        _ => 4096,
    }
}

/// The bucket a request folds to (the wrapper's texture-cache granularity). Full-tier
/// requests also fold through `size_bucket(target_px(..))`, so a 460pt hero and a 2048pt
/// viewer page of the same source keep separate textures.
pub(crate) fn cache_bucket(want: DisplaySize) -> u32 {
    size_bucket(target_px(tier_for(want), want))
}

/// Cap a `Generated` cover request at the top Thumb bucket (512 device px). A generated cover is a
/// smooth gradient that upscales cleanly, but is per-pixel `libm` to render, so a large art-less
/// hero or a full-screen art-less viewer would otherwise ask for a Full tier (up to 8192px) and pay
/// a ~half-second render for no visible gain. Clamping also folds every generated size onto one 512
/// bucket, so one render/texture serves the grid tile, the hero and the viewer. Non-generated
/// requests pass through unchanged (real art genuinely needs its high tier).
fn effective_want(req: &MediaRequest, want: DisplaySize) -> DisplaySize {
    if matches!(req, MediaRequest::Generated(_)) && want.px * want.scale > 512.0 {
        DisplaySize {
            px: 512.0,
            scale: 1.0,
        }
    } else {
        want
    }
}

/// The texture-cache key for an arbitrary local-file image: (path, size bucket). Used by
/// `MediaCache::image_from_path`/`forget_path` (a playlist custom cover, a file-path detail
/// hero, the crop preview) - these are raw paths with no catalog entity, so they cannot share
/// `MapKey`'s `MediaRequest` keying.
pub(crate) fn path_key(path: &Path, want: DisplaySize) -> (PathBuf, u32) {
    (path.to_path_buf(), cache_bucket(want))
}

/// A byte-budgeted LRU of decoded `rune::Image` textures (ported from the deleted
/// `media/cache.rs`). Evicts the least-recently-used entry once total bytes exceed budget.
pub(crate) struct ByteLru<K: Eq + Hash + Clone> {
    map: HashMap<K, (Image, usize)>,
    order: VecDeque<K>,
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
    /// Whether `k` is resident, WITHOUT touching LRU recency (a read-only peek for the hero's
    /// progressive-fade readiness check, which must not reorder eviction).
    pub(crate) fn contains(&self, k: &K) -> bool {
        self.map.contains_key(k)
    }
    /// Clone `k`'s image WITHOUT touching LRU recency. The O(1) read for the per-frame placeholder
    /// and generated-floor lookups, which must not pay the O(n) recency reorder on every visible
    /// cover (these caches only need a size CAP, not true recency; they evict in insertion order).
    pub(crate) fn peek(&self, k: &K) -> Option<Image> {
        self.map.get(k).map(|(img, _)| img.clone())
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
pub(crate) struct MediaFrame {
    pub(crate) placeholder: Option<Image>,
    pub(crate) full: Option<Image>,
}

/// Three dominant cover colours (sRGB, 0..=255), darkest to lightest. Extracted from a cover's
/// ThumbHash (core's `MediaFrame.placeholder` RGBA); drives the Now Playing page's ambient gradient.
pub(crate) type CoverPalette = [[u8; 3]; 3];

/// The grain tile is sized to the backdrop's DEVICE pixels so it draws ~1:1 (see [`make_grain`]):
/// its side is the backdrop's larger device dimension, bucketed to `GRAIN_BUCKET` (so routine
/// resizes reuse the tile), and clamped to `[GRAIN_MIN, GRAIN_MAX]`. The max bounds memory (a
/// `GRAIN_MAX` squared RGBA tile) and keeps it above the 1024 pixel atlas so it gets its own
/// standalone GPU page (never evicting cover thumbs); beyond it the tile mildly magnifies on huge
/// HiDPI panes.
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

/// Build the film-grain tile at `dim` squared texels, sized by the caller to the backdrop's DEVICE pixels
/// so it draws ~1:1 (stretching is what made earlier grain soft and oversized on HiDPI). The look
/// is BLUE NOISE, the modern grainy-gradient fix for "clumpy": start from white noise, then HIGH-PASS
/// it (subtract each pixel's 8-neighbour mean). Removing the local mean strips the low frequencies
/// that make white noise clump into random dense/sparse patches, leaving an even, fine stipple whose
/// amplitude is bell-shaped (most pixels near zero, a few strong) -> subtle, not chunky. `dark` picks
/// a THEME-ADAPTIVE single polarity: light specks over a dark backdrop, dark specks over a light one
/// (cleaner than black specks muddying a dark wash); `|residual|` -> alpha, so plain src-over alpha
/// (rune has no blend modes) textures without greying. The overlay opacity sets the final strength.
fn make_grain(dim: u32, dark: bool) -> rune::Pixels {
    let pixels = rune::Pixels::new();
    pixels.set(dim, dim, grain_rgba(dim, dark));
    pixels
}

/// The pure RGBA bytes of the grain tile (the GPU-free half of [`make_grain`], split out so the
/// interior fast-path can be tested byte-for-byte against the simple all-wrap reference).
fn grain_rgba(dim: u32, dark: bool) -> Vec<u8> {
    let d = dim as usize;
    let n = d * d;
    // White-noise field in [0, 1], then high-pass it below. Nested x/y fill avoids a per-pixel
    // `i % d` / `i / d` division.
    let mut w = vec![0f32; n];
    for y in 0..d {
        let row = y * d;
        for x in 0..d {
            w[row + x] = grain_hash(x as i32, y as i32, 0x9e37_79b9);
        }
    }
    let di = d as i32;
    // Toroidal fetch for the 1-px border ONLY, so the tile has no edge seam; the interior (the vast
    // majority of a up-to-2048^2 tile) indexes its 8 neighbours DIRECTLY below, so the hot path pays
    // no `rem_euclid` (two per neighbour x eight neighbours x millions of pixels is what made this
    // build a UI-thread hitch on a resize/theme change). Byte-identical output to the all-wrap form.
    let at = |x: i32, y: i32| w[(y.rem_euclid(di) as usize) * d + x.rem_euclid(di) as usize];
    let rgb = if dark { 255u8 } else { 0u8 };
    let encode = |hp: f32| ((hp * GRAIN_SPREAD).abs().min(1.0) * 255.0) as u8;
    let mut rgba = vec![0u8; n * 4];
    let (chunks, _) = rgba.as_chunks_mut::<4>();
    for y in 0..d {
        let row = y * d;
        let interior_y = y > 0 && y + 1 < d;
        for x in 0..d {
            let i = row + x;
            // High-pass = centre minus the mean of its 8 neighbours (a 3x3 Laplacian-of-mean).
            let neigh = if interior_y && x > 0 && x + 1 < d {
                let (up, down) = (i - d, i + d);
                w[up - 1]
                    + w[up]
                    + w[up + 1]
                    + w[i - 1]
                    + w[i + 1]
                    + w[down - 1]
                    + w[down]
                    + w[down + 1]
            } else {
                let (xi, yi) = (x as i32, y as i32);
                at(xi - 1, yi - 1)
                    + at(xi, yi - 1)
                    + at(xi + 1, yi - 1)
                    + at(xi - 1, yi)
                    + at(xi + 1, yi)
                    + at(xi - 1, yi + 1)
                    + at(xi, yi + 1)
                    + at(xi + 1, yi + 1)
            };
            let hp = w[i] - neigh / 8.0;
            chunks[i] = [rgb, rgb, rgb, encode(hp)];
        }
    }
    rgba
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

/// The buckets a request can occupy, for `forget`/`pump`/`lower_tier`/`has_any_tier`. The 128/256/
/// 512 Thumb tiers mirror core's own `BUCKETS`; 1024/2048/4096 are the Full-tier buckets (hero,
/// cover viewer, scan viewer) kept distinct from the 512 Thumb ceiling. Must stay in sync with
/// [`size_bucket`].
const BUCKETS: [u32; 6] = [128, 256, 512, 1024, 2048, 4096];

/// Accepted custom-cover extensions (lowercased), matching core's `custom::COVER_EXTS`.
const COVER_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

/// FNV-1a 64, byte-identical to core's `custom::fnv1a64` and the old `covers::fnv1a64`, so a
/// path-identity stem computed here matches one computed by core or the retired app code.
pub(crate) fn fnv1a64(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Slugify a name for a stem (lowercase, non-alnum -> '-', collapse, trim), matching core's
/// `custom::slug` byte-for-byte.
pub(crate) fn slug(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// The on-disk stem for an entity (matching core's `custom::album_stem`/`artist_stem`), so a
/// cover written by core (or the retired app `CoverStore`) is recognized in place by the
/// wrapper's own presence scan without re-deriving the scheme independently.
pub(crate) fn custom_stem(entity: &MediaEntity) -> String {
    match entity {
        MediaEntity::Album(AlbumKey::Uid {
            source_uid,
            album_uid,
        }) => format!("albumuid-{source_uid:016x}-{album_uid:08x}"),
        MediaEntity::Album(AlbumKey::Path(k)) => format!("albumid-{:016x}", fnv1a64(k)),
        MediaEntity::Artist(name) => format!("artist-{}", slug(name)),
    }
}

/// The thin app-side wrapper over core's `soul-audio-media::MediaStore`: owns the one piece core
/// deliberately does NOT (the GPU texture upload + a byte-budgeted LRU of `rune::Image` handles),
/// so a warm tile is served without re-uploading and without paying core's per-get RGBA clone.
/// `store` is `None` until a library first loads (and again whenever `rebind_library` is not yet
/// called after a library swap).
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
    /// Cleared by `rebind_library` for the same renumbered-id reason as `tex`. A byte-budgeted LRU
    /// ([`PLACEHOLDER_BUDGET`]) so browsing a huge library can't pin one placeholder per visited
    /// cover forever; reads ([`placeholder_of`](Self::placeholder_of)) use `peek` (no recency
    /// reorder), so entries evict in insertion order.
    placeholders: RefCell<ByteLru<MapKey>>,
    /// Three dominant colours (sRGB) extracted from each cover's ThumbHash placeholder, keyed by
    /// `MediaRequest` (size-independent, so a tile and a hero of one source share the entry). Drives
    /// the Now Playing page's ambient gradient; filled lazily in `absorb` when a placeholder is
    /// first built, so it rides the decode the cover already does. Palettes are 9 bytes each and are
    /// cleared by `rebind_library` (same renumbered-id reason as `tex`), so growth is bounded to the
    /// current library; a plain `HashMap` suffices (no byte budget needed).
    palettes: RefCell<HashMap<MediaRequest, CoverPalette>>,
    /// Film-grain tile for the Now Playing backdrop, built on demand sized to the backdrop's
    /// DEVICE pixels (so it draws ~1:1 and stays crisp, see [`make_grain`]) and cached by that
    /// side length + theme polarity: `(dim, dark, tile)`. Regenerated only when the bucketed
    /// device size or polarity changes, reused as a cheap `Pixels` clone otherwise; `None` until
    /// the backdrop first paints, so tests that never open Now Playing pay nothing. Library-
    /// independent (pure noise), so `rebind_library` deliberately does NOT clear it.
    grain: RefCell<Option<(u32, bool, rune::Pixels)>>,
    /// Memoized tiny synchronous renders of generated-cover gradients, keyed by SEED: the instant,
    /// never-background blur-up FLOOR under a generated cover's full decode. Core's generated render
    /// is the verbatim, byte-identical port of the one this calls (`generated_cover::render_rgba`),
    /// so the floor is the SAME gradient at a low resolution -- the sharp tier swaps in as a pure
    /// sharpen, never a content change. Keyed by seed (not a track id), so it is library-independent
    /// and, like `grain`, deliberately NOT cleared by `rebind_library`. A byte-budgeted LRU
    /// ([`GEN_FLOOR_BUDGET`]) so a long session can't accumulate one texture per distinct art-less
    /// name without bound; an evicted floor is sub-millisecond to re-render. Reads use `peek` (no
    /// recency reorder), so entries evict in insertion order.
    gen_floor: RefCell<ByteLru<u64>>,
    /// The UI handle used by `on_ready` to schedule a `pump` + redraw. Stored so `on_ready`
    /// can be registered once the handle and the store both exist.
    app_handle: Option<AppHandle<State>>,
    /// Set once `register_on_ready` has wired the store's `on_ready` callback. While false the
    /// per-frame `view()` pump ([`pump_fallback`](Self::pump_fallback)) drains the mailbox; once
    /// true `on_ready` is the sole drainer and the per-frame pump steps aside (so it can't pre-drain
    /// a landing on an instant frame and eat the blur-up enter fade during a scan).
    on_ready_wired: Cell<bool>,
    /// Bumped each time a real cover tier lands (queue-rail memo invalidation).
    generation: Cell<u64>,
    /// CONFIRMED real-art presence per track/cover id (playlist classification). `None` until
    /// the id's cover has decoded once. Populated from `pump`'s `MediaFrame::is_real_art`.
    /// Cleared by `rebind_library` for the same renumbered-id reason as `tex`.
    art_present: RefCell<HashMap<u32, bool>>,
    /// The in-memory custom-cover index: on-disk stem -> the cover file's full path. Core exposes
    /// NO public "is there a custom cover?" query (`MediaStore::get` on a `Custom` request with
    /// nothing set resolves to `Failed`, not derived art), so this is the ONLY non-blocking
    /// custom-vs-derived signal the app has. Storing the PATH (not just the stem) keeps
    /// `custom_path` an O(1) lookup: the app calls it per visible custom-covered card per frame,
    /// so it must not scan `custom_dir` each time (the old `CoverStore` was likewise a pure
    /// in-memory map with no per-call stat). Seeded by `reload_custom_presence` (from
    /// `rebind_library`) and kept in sync by every `set_custom`/`clear_custom`/`rekey_custom`/
    /// `copy_custom` (which scan for the stem's path ONCE, on that rare write, not per frame).
    present_custom: RefCell<HashMap<String, PathBuf>>,
    /// Uploaded textures for arbitrary local-file images (a playlist custom cover, a file-path
    /// detail hero, the crop preview), keyed by `path_key`. NOT routed through `MediaStore`
    /// (core keys custom art by entity, and these are raw paths with no entity); this is the
    /// wrapper's own memory cache so a steady re-render or a pan/zoom does not re-decode.
    path_tex: RefCell<ByteLru<(PathBuf, u32)>>,
    /// Test-only: the set of requests whose `full` decode has LANDED via `pump`/`settle` (see
    /// `land`). The faithful, non-scheduling warmth probe the old `MediaCache::cached` gave the
    /// prefetch test: recorded at the instant the pool completion lands, so it is immune to the
    /// extra failure modes a `scan_image`-based probe would add (self-scheduling a cold entry,
    /// a post-`settle` mem eviction, a headless texture-upload hiccup) - any of which flakes
    /// under full-suite parallel load.
    #[cfg(test)]
    warmed: RefCell<HashSet<MediaRequest>>,
}

impl Default for MediaCache {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaCache {
    pub(crate) fn new() -> Self {
        Self {
            cache: None,
            store: None,
            tex: RefCell::new(ByteLru::new(MEM_BUDGET)),
            placeholders: RefCell::new(ByteLru::new(PLACEHOLDER_BUDGET)),
            palettes: RefCell::new(HashMap::new()),
            grain: RefCell::new(None),
            gen_floor: RefCell::new(ByteLru::new(GEN_FLOOR_BUDGET)),
            app_handle: None,
            on_ready_wired: Cell::new(false),
            generation: Cell::new(0),
            art_present: RefCell::new(HashMap::new()),
            present_custom: RefCell::new(HashMap::new()),
            path_tex: RefCell::new(ByteLru::new(PATH_TEX_BUDGET)),
            #[cfg(test)]
            warmed: RefCell::new(HashSet::new()),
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
        self.palettes.borrow_mut().clear();
        self.art_present.borrow_mut().clear();
        #[cfg(test)]
        self.warmed.borrow_mut().clear();
        // Bump the art generation so EVERY art-versioned `memo` (the album/artist/playlist
        // cards, the track rows, the queue rail) rebuilds on the next frame. A rescan/reindex/
        // recache dirties the data AND clears the texture cache above, but a card/row whose
        // other version fields happen to be unchanged (a recache that refreshes covers without
        // renumbering ids) would otherwise hold its memo and keep painting the now-evicted
        // texture (a stale/placeholder cover that never re-requests). One bump here forces the
        // rebuild, which re-reads the fresh library data and re-requests covers from the new
        // store. Cheap: a rebind is rare, and a cover landing already bumps this same counter.
        self.generation.set(self.generation.get().wrapping_add(1));
        // The LOCAL-only library, NOT the local+remote aggregate: with the aggregate, a remote
        // album resolves `album_id_for = Some` and core's cover `retrieve` takes the local
        // (sentinel-path) branch for it instead of fetching from the server, so remote covers come
        // up blank. Over a local-only library a remote album resolves to `None` -> the server fetch
        // (via `HostRemote` below), while local covers still resolve locally. See soul-player-ng#533.
        let Some(lib) = host.core_library_local() else {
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
        self.reload_custom_presence();
    }

    fn register_on_ready(&mut self) {
        if let (Some(store), Some(ah)) = (self.store.as_mut(), self.app_handle.clone()) {
            store.on_ready(Box::new(move || {
                // `update_if`, NOT `update`: core fires `on_ready` once PER completion, from up to
                // `workers` pool threads, but the FIRST pump in a burst drains the whole mailbox, so
                // every later `on_ready` in that burst lands nothing. `update` always forces a
                // commit + redraw, so a streaming scan became a storm of empty animated frames.
                // Returning `pump`'s landed-count as the `update_if` flag makes an empty pump a true
                // no-op (no re-run, no redraw), and only stamps the commit animated when a tier
                // actually landed.
                ah.update_if(|s: &mut State, tx: &mut rune::Tx| {
                    let landed = s.media.pump();
                    // A decode landing is a WAKE (not input-caused), so rune would mount the
                    // freshly decoded cover instantly. Mark this commit animated so the shared
                    // renderer's blur-up enter fade plays as each tier lands -- the smooth
                    // low-to-high dissolve, universally: grids, rows, the album-detail hero, the
                    // cover viewer. The Now Playing hero opts out (its sharp is `Transition::none`
                    // and it runs its own poll crossfade), so this never double-animates it.
                    if landed > 0 {
                        tx.animated();
                    }
                    landed > 0
                });
            }));
            // `on_ready` is now the authoritative drainer (it fires on every completion), so the
            // per-frame `view()` pump can step down to a pre-wiring-only fallback: see
            // [`pump_fallback`](Self::pump_fallback).
            self.on_ready_wired.set(true);
        }
    }

    /// The persistent disk thumb cache dir: `<cache>/soul-player/thumbs` in production
    /// (same path the old `DiskThumbCache::default_root` used), the calling thread's
    /// isolated temp dir under `#[cfg(test)]` so the suite never reads or writes the
    /// user's real thumb cache.
    #[cfg(not(test))]
    fn cache_dir() -> std::path::PathBuf {
        dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("soul-player")
            .join("thumbs")
    }
    #[cfg(test)]
    fn cache_dir() -> std::path::PathBuf {
        crate::config::soul_player_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("thumbs")
    }

    /// The custom-art dir: `<config>/soul-player/covers` in production (the SAME
    /// `<config>/covers` the old `CoverStore` used, so existing `albumuid-`/`albumid-`/
    /// `artist-` files are recognized in place with zero migration), the calling
    /// thread's isolated temp config dir under `#[cfg(test)]` (via
    /// `config::soul_player_dir`), so tests never read or write the user's real covers.
    fn custom_dir() -> std::path::PathBuf {
        crate::config::soul_player_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("covers")
    }

    /// `custom_dir`, exposed for the one-time legacy title-cover migration (Task 12), which
    /// runs from `main.rs` before any `MediaCache` instance necessarily exists yet. Production
    /// wiring is the ONLY caller; a test must pass an explicit `tempfile::tempdir()` path to
    /// `legacy_migrate::migrate_legacy_title_covers` instead of this (which resolves to the
    /// calling thread's real, if test-isolated, config dir, not a disposable one).
    pub(crate) fn custom_dir_pub() -> std::path::PathBuf {
        Self::custom_dir()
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
        let want = effective_want(&req, want);
        let key: MapKey = (req.clone(), cache_bucket(want));
        // Bind the warm hit in its OWN statement so the `tex` borrow is dropped at the `;` before
        // any helper runs (`placeholder_of`, `lower_tier`), mirroring `image_pair`. Resolving it
        // inside an `if let self.tex.borrow_mut()...` would hold the borrow through the body; this
        // body only happens to touch a DIFFERENT cell today, so an inline form would be one careless
        // edit from the double-borrow panic `image_pair` was fixed for.
        let warm = self.tex.borrow_mut().get(&key);
        if let Some(img) = warm {
            return MediaFrame {
                full: Some(img),
                placeholder: self.placeholder_of(&key),
            };
        }
        // Progressive blur-up: while the requested (larger) tier is still decoding, stand in with
        // the best SMALLER cached tier of the SAME request. A big hero's 512-bucket is a miss on
        // first show, but the sidebar / queue already loaded this track's 128-bucket thumb, so the
        // view draws that upscaled (a soft preview) INSTANTLY instead of popping from the music-note
        // placeholder, then swaps to the sharp tier the frame it lands. Makes covers (embedded AND
        // generated gradients) appear snappy on a track change even before the full render finishes.
        let lower = self.lower_tier(&req, key.1);
        let Some(store) = self.store.as_ref() else {
            return MediaFrame {
                full: lower,
                placeholder: self.placeholder_of(&key),
            };
        };
        let frame = store.get(req, want);
        let resolved = self.absorb(&key, frame);
        MediaFrame {
            full: resolved.full.or(lower),
            placeholder: resolved.placeholder,
        }
    }

    /// A progressive pair for a blur-up renderer: `(sharp, soft)`. `sharp` is the REQUESTED (high)
    /// tier, `None` until it decodes. `soft` is the best SMALLER cached tier (a sidebar/queue thumb,
    /// naturally blurry upscaled), else the ThumbHash placeholder: the low-resolution stand-in shown
    /// instantly and kept UNDER `sharp` as it fades in. Unlike [`image`] (which collapses both into
    /// one `full`), this keeps them apart so the hero can fade the sharp tier in over the soft one.
    /// Warm path and scheduling identical to [`image`].
    pub(crate) fn image_pair(
        &self,
        req: MediaRequest,
        want: DisplaySize,
    ) -> (Option<Image>, Option<Image>) {
        let want = effective_want(&req, want);
        let key: MapKey = (req.clone(), cache_bucket(want));
        // Bind the warm hit in its OWN statement so the `tex` borrow is released at the `;` BEFORE
        // `lower_tier` (which re-borrows `tex`); an `if let self.tex.borrow_mut()...` would hold the
        // borrow through the body and double-borrow-panic. `image` is safe only because it calls
        // `lower_tier` AFTER the `if let`, not inside it.
        let warm = self.tex.borrow_mut().get(&key);
        if let Some(img) = warm {
            let soft = self
                .lower_tier(&req, key.1)
                .or_else(|| self.placeholder_of(&key));
            return (Some(img), soft);
        }
        let soft = self
            .lower_tier(&req, key.1)
            .or_else(|| self.placeholder_of(&key));
        let Some(store) = self.store.as_ref() else {
            return (None, soft);
        };
        let frame = store.get(req, want);
        let resolved = self.absorb(&key, frame);
        (resolved.full, soft.or(resolved.placeholder))
    }

    /// Whether ANY tier of `req` is a resident texture (no scheduling, no LRU touch): the hero's
    /// track-crossfade readiness, so the outgoing cover only fades out once the incoming one has
    /// something to show (never a fade through the dark backdrop).
    pub(crate) fn has_any_tier(&self, req: &MediaRequest) -> bool {
        let tex = self.tex.borrow();
        BUCKETS.iter().any(|&b| tex.contains(&(req.clone(), b)))
    }

    /// The best cached texture for `req` at a bucket SMALLER than `bucket`, largest-first (closest
    /// to the requested resolution). The blur-up stand-in while the requested tier decodes; `None`
    /// when nothing smaller is cached yet (e.g. the smallest bucket, or a never-seen request).
    fn lower_tier(&self, req: &MediaRequest, bucket: u32) -> Option<Image> {
        let mut tex = self.tex.borrow_mut();
        BUCKETS
            .iter()
            .rev()
            .filter(|&&b| b < bucket)
            .find_map(|&b| tex.get(&(req.clone(), b)))
    }

    /// Upload a core frame's raw RGBA into the texture caches and return the app frame.
    fn absorb(&self, key: &MapKey, frame: CoreFrame) -> MediaFrame {
        let Some(cache) = self.cache.as_ref() else {
            return MediaFrame {
                full: None,
                placeholder: None,
            };
        };
        if let Some(ph) = frame.placeholder {
            // Extract the cover's dominant palette from the ThumbHash RGBA BEFORE `cache.rgba`
            // moves it, keyed by the request alone (size-independent) and computed once per
            // request. Only the Now Playing backdrop reads this (via `cover_request`, which emits
            // AlbumCover/TrackCover/Generated/Custom), so skip the k-means for a `Scan` request: its
            // palette is never queried, and a big scan would run it per side for nothing.
            if !matches!(key.0, MediaRequest::Scan { .. }) {
                self.palettes
                    .borrow_mut()
                    .entry(key.0.clone())
                    .or_insert_with(|| palette_from_rgba(&ph.rgba));
            }
            if !self.placeholders.borrow().contains(key) {
                let bytes = (ph.w as usize * ph.h as usize * 4).max(4);
                let img = cache.rgba(ph.w, ph.h, ph.rgba);
                self.placeholders
                    .borrow_mut()
                    .insert(key.clone(), img, bytes);
            }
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
        self.placeholders.borrow().peek(key)
    }

    /// The three dominant colours for `req`'s cover, once its ThumbHash has decoded (which the
    /// normal cover request triggers via `absorb`). `None` until then; the Now Playing backdrop
    /// falls back to a flat node.
    pub(crate) fn cover_palette(&self, req: &MediaRequest) -> Option<CoverPalette> {
        self.palettes.borrow().get(req).copied()
    }

    /// A tiny ([`GEN_FLOOR_PX`]-square) synchronous render of the generated gradient for `seed`,
    /// memoized by seed. The instant, never-background blur-up FLOOR a generated cover draws under
    /// its full decode, so switching to an art-less track shows its gradient the FRAME it appears
    /// instead of flashing the backdrop while the off-thread render runs. Byte-identical algo to the
    /// store's own generated decode (core's `generated.rs` is the verbatim port of this crate's
    /// `generated_cover`), so the full tier swaps in as a pure sharpen, never a content change.
    /// `None` only before the GPU cache is wired (tests); otherwise cheap, rendered once per seed.
    pub(crate) fn generated_floor(&self, seed: u64) -> Option<Image> {
        if let Some(img) = self.gen_floor.borrow().peek(&seed) {
            return Some(img);
        }
        let cache = self.cache.as_ref()?;
        let rgba = soul_player_host::generated_cover::render_rgba(seed, GEN_FLOOR_PX);
        let img = cache.rgba(GEN_FLOOR_PX, GEN_FLOOR_PX, rgba);
        let bytes = (GEN_FLOOR_PX as usize * GEN_FLOOR_PX as usize * 4).max(4);
        self.gen_floor.borrow_mut().insert(seed, img.clone(), bytes);
        Some(img)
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

    /// Drain every decode that finished on the pool. For each landed real frame, upload it into
    /// the texture cache (so the next `image` warm-hits it), bump `generation`, and record
    /// real-art presence for `TrackCover`/`ArtistAvatar` requests. Called from the `on_ready`
    /// callback's `AppHandle::update`.
    /// Drain core's completion mailbox, apply [`land`](Self::land) to each, and return how many
    /// completions landed (so `on_ready`'s `update_if` can skip the redraw when nothing did).
    pub(crate) fn pump(&self) -> usize {
        let Some(store) = self.store.as_ref() else {
            return 0;
        };
        let landed = store.pump();
        for (req, frame) in &landed {
            self.land(req, frame);
        }
        landed.len()
    }

    /// The per-frame `view()` drain, a FALLBACK to `on_ready`. Once `register_on_ready` has wired
    /// the store's `on_ready` callback, THAT is the authoritative drainer (it fires on every
    /// completion and commits animated), so pumping again here every frame only races ahead of it:
    /// on the instant frames a library scan pins at 60fps, the per-frame pump would land the decode
    /// and mount the cover on an instant commit BEFORE the animated `on_ready` update runs, so the
    /// blur-up enter fade never played (exactly during a streaming scan, the case it exists for).
    /// So this pumps only BEFORE `on_ready` is wired (a request issued before the first
    /// `rebind_library`/`set_app_handle`); afterwards it is a no-op and `on_ready` owns draining.
    pub(crate) fn pump_fallback(&self) {
        if !self.on_ready_wired.get() {
            self.pump();
        }
    }

    /// The per-completion bookkeeping shared by `pump`/`settle`: record real-art presence for a
    /// `TrackCover`/`ArtistAvatar` completion from `frame.is_real_art()` (a `Generated` source,
    /// or no decoded `full` at all, is NOT real art), and on a landed `full` bump `generation`
    /// (so a memoized cover-painting view refreshes) and drop `req`'s stale texture entry across
    /// every bucket. The decode's actual size is not in `frame`, so we DROP rather than guess
    /// the bucket; the next `image(req, size)` re-resolves (now a core mem hit) and uploads to
    /// the right one. Pure aside from the `RefCell`/`Cell` writes, so a test can drive it
    /// directly with a synthetic `(MediaRequest, MediaFrame)` and no live `MediaStore`.
    fn land(&self, req: &MediaRequest, frame: &CoreFrame) {
        if let Some(id) = art_id_of(req) {
            self.art_present
                .borrow_mut()
                .insert(id, frame.is_real_art());
        }
        if frame.full.is_some() {
            self.generation.set(self.generation.get().wrapping_add(1));
            for &b in &BUCKETS {
                self.tex.borrow_mut().remove(&(req.clone(), b));
            }
            #[cfg(test)]
            self.warmed.borrow_mut().insert(req.clone());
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
                // Apply the same bookkeeping `pump` does, via the shared `land` helper.
                for (req, frame) in &landed {
                    self.land(req, frame);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A counter bumped whenever `pump`/`settle` lands >= 1 real completion (see `land`). A
    /// memoized cover-painting view (e.g. the sidebar queue rail) folds this into its row
    /// version, so a cover that decodes AFTER the row was first built still streams in: the bump
    /// invalidates the memo once and the row rebuilds to the sharper tier.
    pub(crate) fn art_generation(&self) -> u64 {
        self.generation.get()
    }

    /// Test-only: bump `generation` deterministically (as a real landed completion would in
    /// `land`), so a memoized cover-painting view's rebuild-on-bump can be exercised without a
    /// live decode-pool race.
    #[cfg(test)]
    pub(crate) fn bump_generation_for_test(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
    }

    /// CONFIRMED real-art presence for a track/cover id, or `None` until its cover has decoded
    /// once. A non-blocking in-memory read (populated by `pump`/`settle`'s `land` from
    /// `MediaFrame::is_real_art`).
    pub(crate) fn art_present_cached(&self, id: u32) -> Option<bool> {
        self.art_present.borrow().get(&id).copied()
    }

    /// Non-blocking playlist-cover classification: the confirmed answer if this id's cover has
    /// decoded, else `false` AFTER scheduling that decode (a `TrackCover` get at `want`, the
    /// same tile the card shows), so the true answer lands on a later frame. An art-less
    /// playlist stays `Placeholder`; an arted one refines to Single/Mosaic once its covers
    /// confirm art. `seed` is unused here (a `TrackCover` get resolves embedded-else-external-
    /// else-nothing; its `Generated` fallback is NOT real art, which is exactly the
    /// classification wanted), but kept so the call site passes the seed it already computes,
    /// in case a later refinement needs it.
    pub(crate) fn art_confirmed(&self, id: u32, _seed: Option<u64>, want: DisplaySize) -> bool {
        if let Some(known) = self.art_present_cached(id) {
            return known;
        }
        // Schedule the decode (and ignore the progressive frame); the answer arrives via pump.
        let _ = self.image(MediaRequest::TrackCover(id), want);
        false
    }

    #[cfg(test)]
    pub(crate) fn record_art_for_test(&self, id: u32, present: bool) {
        self.art_present.borrow_mut().insert(id, present);
    }

    /// Scan `custom_dir` for present cover stems -> paths (called by `rebind_library`). Mirrors
    /// core's `CustomStore::open` scan (never recurses, skips index.tsv/partials/non-cover exts).
    fn reload_custom_presence(&self) {
        let mut present = HashMap::new();
        if let Ok(read) = std::fs::read_dir(Self::custom_dir()) {
            for entry in read.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                    continue;
                };
                if !COVER_EXTS.contains(&ext.to_ascii_lowercase().as_str()) {
                    continue;
                }
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    present.insert(stem.to_string(), path.clone());
                }
            }
        }
        *self.present_custom.borrow_mut() = present;
    }

    /// `reload_custom_presence`, exposed so `main.rs` can re-seed the presence set right after
    /// the one-time legacy title-cover migration (Task 12) renames files in place on disk: the
    /// migration runs AFTER `rebind_library` already scanned `custom_dir` once, so without this
    /// the newly-relinked `albumuid-`/`albumid-` files would not show as present until the next
    /// library swap.
    pub(crate) fn reload_custom_presence_pub(&self) {
        self.reload_custom_presence();
    }

    /// Find the on-disk cover file for `stem` in `custom_dir` (any extension), if present. The
    /// ONE place that scans the directory for a stem; it runs only on the rare write paths
    /// (`set_custom`/`rekey_custom`/`copy_custom`) and the full `reload_custom_presence` rebind,
    /// never per frame - the per-frame `custom_path` reads the recorded path from `present_custom`.
    fn scan_stem_path(stem: &str) -> Option<PathBuf> {
        std::fs::read_dir(Self::custom_dir())
            .ok()?
            .flatten()
            .find_map(|e| {
                let p = e.path();
                (p.is_file() && p.file_stem().and_then(|s| s.to_str()) == Some(stem)).then_some(p)
            })
    }

    /// Whether a custom cover is set for `entity` (an in-memory lookup, no per-frame I/O). The
    /// app uses this to decide custom-vs-derived art per card (core returns `Failed` for a
    /// `Custom` request with nothing set, so the caller MUST gate on this first).
    pub(crate) fn has_custom(&self, entity: &MediaEntity) -> bool {
        self.present_custom
            .borrow()
            .contains_key(&custom_stem(entity))
    }

    /// The stored custom cover file path for `entity`, if set. An O(1) in-memory lookup, NO
    /// per-frame directory scan: the path was recorded in `present_custom` by the last
    /// `reload_custom_presence`/`set_custom`/`rekey_custom`/`copy_custom`. This is called per
    /// visible custom-covered card per frame, so it must not touch the filesystem (the old
    /// `CoverStore::cover_path` was likewise a pure map lookup).
    pub(crate) fn custom_path(&self, entity: &MediaEntity) -> Option<PathBuf> {
        self.present_custom
            .borrow()
            .get(&custom_stem(entity))
            .cloned()
    }

    /// Set `entity`'s custom cover from `src`. Delegates file storage to the core store (which
    /// forgets the `Custom` request internally); updates the presence set and the wrapper's own
    /// texture cache (core's forget only clears core's own caches, not the wrapper's). Returns
    /// `true` iff applied.
    pub(crate) fn set_custom(&mut self, entity: MediaEntity, src: &Path) -> bool {
        let Some(store) = self.store.as_ref() else {
            return false;
        };
        let ok = store.set_custom(entity.clone(), src).is_ok();
        if ok {
            let stem = custom_stem(&entity);
            // Core just wrote the file; record its path once so `custom_path` stays O(1).
            if let Some(path) = Self::scan_stem_path(&stem) {
                self.present_custom.borrow_mut().insert(stem, path);
            }
            self.forget(&MediaRequest::Custom(entity));
        }
        ok
    }

    /// Clear `entity`'s custom cover. Delegates to the core store; updates the presence set and
    /// evicts the wrapper's own texture cache for the `Custom` request so a stale texture does
    /// not survive the clear.
    pub(crate) fn clear_custom(&mut self, entity: MediaEntity) {
        if let Some(store) = self.store.as_ref() {
            let _ = store.clear_custom(entity.clone());
        }
        self.present_custom
            .borrow_mut()
            .remove(&custom_stem(&entity));
        self.forget(&MediaRequest::Custom(entity));
    }

    /// Move the custom cover from `old` to `new` (e.g. a re-bake uid renumber). Delegates to the
    /// core store; updates the presence set and evicts the wrapper's own texture cache for BOTH
    /// `Custom` requests. Returns `true` iff a file moved.
    pub(crate) fn rekey_custom(&mut self, old: MediaEntity, new: MediaEntity) -> bool {
        let moved = self
            .store
            .as_ref()
            .is_some_and(|s| s.rekey_custom(old.clone(), new.clone()).unwrap_or(false));
        if moved {
            let old_stem = custom_stem(&old);
            let new_stem = custom_stem(&new);
            // The file now lives under `new_stem`; scan once for its path (rare rekey path).
            let new_path = Self::scan_stem_path(&new_stem);
            let mut p = self.present_custom.borrow_mut();
            p.remove(&old_stem);
            if let Some(path) = new_path {
                p.insert(new_stem, path);
            }
        }
        self.forget(&MediaRequest::Custom(old));
        self.forget(&MediaRequest::Custom(new));
        moved
    }

    /// Copy the custom cover from `old` to `new` (organize-Copy), leaving `old` in place.
    /// Delegates to the core store; updates the presence set and evicts the wrapper's own
    /// texture cache for BOTH `Custom` requests. Returns `true` iff a file was copied.
    pub(crate) fn copy_custom(&mut self, old: MediaEntity, new: MediaEntity) -> bool {
        let copied = self
            .store
            .as_ref()
            .is_some_and(|s| s.copy_custom(old.clone(), new.clone()).unwrap_or(false));
        if copied {
            let new_stem = custom_stem(&new);
            // A copy left a new file under `new_stem`; scan once for its path (rare copy path).
            if let Some(path) = Self::scan_stem_path(&new_stem) {
                self.present_custom.borrow_mut().insert(new_stem, path);
            }
        }
        self.forget(&MediaRequest::Custom(old));
        self.forget(&MediaRequest::Custom(new));
        copied
    }

    /// A library scan image (the gallery grid cell / fullscreen viewer). Maps to core's
    /// `MediaRequest::Scan { source_uid, album_uid, index }` and reuses the shared `image` path
    /// (texture-cache short-circuit -> core `store.get` -> upload); core's `retrieve` reads the
    /// side's catalog format itself, so the old app-side `scan_formats` stash (and its
    /// pre-fetch decodability gate) is gone - core handles an undecodable side internally.
    pub(crate) fn scan_image(
        &self,
        item: &ScanItem,
        album: AlbumUidRef,
        want: DisplaySize,
    ) -> MediaFrame {
        let req = MediaRequest::Scan {
            source_uid: album.source_uid,
            album_uid: album.album_uid,
            index: item.index,
        };
        self.image(req, want)
    }

    /// Decode an arbitrary local image file (a playlist custom cover, a file-path detail hero,
    /// the crop preview). NOT routed through `MediaStore` (core keys custom art by entity, and
    /// these are raw paths with no entity); memory-cached by `path_key` so a steady re-render or
    /// a pan/zoom does not re-decode. Decodes synchronously on the calling thread via core's
    /// `decode_local_image` (core offers no async arbitrary-path request) - only the FIRST
    /// render of each bucket pays the decode.
    pub(crate) fn image_from_path(&self, path: &Path, want: DisplaySize) -> MediaFrame {
        let key = path_key(path, want);
        // Bind the warm hit in its own statement so the `path_tex` borrow drops before the body
        // (mirrors `image`/`image_pair`): an inline `if let self.path_tex.borrow_mut()...` would
        // hold the borrow through the block, one careless edit from the double-borrow panic.
        let warm = self.path_tex.borrow_mut().get(&key);
        if let Some(img) = warm {
            return MediaFrame {
                full: Some(img),
                placeholder: None,
            };
        }
        let Some(cache) = self.cache.as_ref() else {
            return MediaFrame {
                full: None,
                placeholder: None,
            };
        };
        let max_px = target_px(tier_for(want), want);
        match decode_local_image(path, max_px) {
            Some(img) => {
                let bytes = (img.w as usize * img.h as usize * 4).max(4);
                let tex = cache.rgba(img.w, img.h, img.rgba);
                self.path_tex.borrow_mut().insert(key, tex.clone(), bytes);
                MediaFrame {
                    full: Some(tex),
                    placeholder: None,
                }
            }
            None => MediaFrame {
                full: None,
                placeholder: None,
            },
        }
    }

    /// Invalidate a path-keyed texture (a custom cover file replaced in place at `path`), across
    /// every bucket it may have been rendered at.
    pub(crate) fn forget_path(&self, path: &Path) {
        for &b in &BUCKETS {
            self.path_tex.borrow_mut().remove(&(path.to_path_buf(), b));
        }
    }

    #[cfg(test)]
    pub(crate) fn note_present_for_test(&self, stem: String) {
        // Record the real file's path if the test wrote one (so `custom_path` resolves it), else
        // a bare stem path (a has_custom-only fixture that never renders).
        let path = Self::scan_stem_path(&stem).unwrap_or_else(|| Self::custom_dir().join(&stem));
        self.present_custom.borrow_mut().insert(stem, path);
    }

    /// Test-only, NON-SCHEDULING warmth probe: has `req`'s `full` decode landed via `pump`/
    /// `settle`? Unlike calling `scan_image`/`image` (which would `store.get` a cold entry and
    /// schedule a fresh decode), this only reads what the pool actually completed, so a test can
    /// assert the PREFETCH warmed a neighbour without the probe itself warming it.
    #[cfg(test)]
    pub(crate) fn warmed_for_test(&self, req: &MediaRequest) -> bool {
        self.warmed.borrow().contains(req)
    }

    /// Test-only: pump the store until every request in `reqs` has a landed `full` decode
    /// (recorded in `land` -> `warmed`), or `timeout` elapses. `settle` early-exits after three
    /// quiet pumps, so under full-suite parallel load it can return before a CPU-starved pool has
    /// even STARTED the already-scheduled decodes; this instead waits for the SPECIFIC expected
    /// set, so a prefetch test asserts the decodes LAND without flaking on pool scheduling
    /// latency. Non-scheduling: it issues no `get` (a prefetch that scheduled nothing can never
    /// satisfy it - it just waits out the deadline and the caller's assertion fails), it only
    /// drains completions.
    #[cfg(test)]
    pub(crate) fn settle_until_warmed(&self, reqs: &[MediaRequest], timeout: std::time::Duration) {
        use std::time::Instant;
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let deadline = Instant::now() + timeout;
        loop {
            for (req, frame) in &store.pump() {
                self.land(req, frame);
            }
            if reqs.iter().all(|r| self.warmed.borrow().contains(r)) {
                return;
            }
            if Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[cfg(test)]
    pub(crate) fn insert_texture_for_test(&mut self, key: MapKey, size: usize) {
        // A marker-only insert path for the non-GPU forget test: a 1x1 RGBA decodes inline on
        // the calling thread (`rune_image`'s `INLINE_RGBA_PIXELS` fast path), so this needs no
        // live GPU or window, yet still stands in for a real uploaded texture at this key.
        let cache = ImageCache::new(std::sync::Arc::new(|| {}));
        let marker = cache.rgba(1, 1, vec![1, 2, 3, 255]);
        self.placeholders
            .borrow_mut()
            .insert(key, marker, size.max(4));
    }

    #[cfg(test)]
    pub(crate) fn has_texture_for_test(&self, key: &MapKey) -> bool {
        self.placeholders.borrow().contains(key)
    }

    /// Seed a real marker texture into the `tex` LRU at `key` (a 1x1 RGBA via rune's inline fast
    /// path, so no live GPU), for the progressive blur-up test to stand in for a decoded tier.
    #[cfg(test)]
    pub(crate) fn seed_tex_for_test(&mut self, key: MapKey) {
        let cache = ImageCache::new(std::sync::Arc::new(|| {}));
        let marker = cache.rgba(1, 1, vec![1, 2, 3, 255]);
        self.tex.borrow_mut().insert(key, marker, 4);
    }
}

/// The id a cover decode's art-presence is recorded against: the track id for a track cover, the
/// cover-track id for an artist avatar. `None` for sources with no embedded-art question.
/// Consumed by `MediaCache::land` (shared by `pump`/`settle`).
fn art_id_of(req: &MediaRequest) -> Option<u32> {
    match req {
        MediaRequest::TrackCover(id) => Some(*id),
        MediaRequest::ArtistAvatar { cover_id, .. } => Some(*cover_id),
        _ => None,
    }
}

#[cfg(test)]
mod class_tests {
    use super::*;
    use soul_player_host::media::{ArtSource, Image as CoreImage};

    #[test]
    fn art_present_is_none_until_recorded_then_reflects_truth() {
        let m = MediaCache::new();
        assert_eq!(m.art_present_cached(5), None);
        m.record_art_for_test(5, true);
        assert_eq!(m.art_present_cached(5), Some(true));
        m.record_art_for_test(9, false);
        assert_eq!(m.art_present_cached(9), Some(false));
    }

    /// A library rebind (the one choke point for a rescan / reindex / recache) bumps the art
    /// generation, so every art-versioned `memo` (the album/artist/playlist cards, the track
    /// rows, the queue rail) rebuilds on the next frame and re-reads the fresh data + re-requests
    /// covers from the new store, instead of holding a stale card over the texture the rebind
    /// just evicted.
    #[test]
    fn rebind_library_bumps_generation() {
        let mut m = MediaCache::new();
        let host = soul_player_host::PlayerHandle::offline();
        let gen0 = m.art_generation();
        m.rebind_library(&host);
        assert!(
            m.art_generation() > gen0,
            "a library rebind invalidates every art-versioned memo"
        );
    }

    /// `land` (the shared `pump`/`settle` bookkeeping) is pure enough to drive with a synthetic
    /// `(MediaRequest, MediaFrame)`, no live `MediaStore` or GPU needed. A `Generated` source (the
    /// deterministic fallback) must record `false`; any other source (embedded, external, remote,
    /// custom) records `true` - the exact signal playlist-cover classification relies on.
    #[test]
    fn land_records_generated_as_false_and_any_real_source_as_true_and_bumps_generation() {
        let m = MediaCache::new();
        let img = || CoreImage {
            w: 1,
            h: 1,
            rgba: vec![0, 0, 0, 255],
        };

        let gen0 = m.art_generation();
        m.land(
            &MediaRequest::TrackCover(11),
            &CoreFrame {
                full: Some(img()),
                placeholder: None,
                source: Some(ArtSource::Generated),
            },
        );
        assert_eq!(
            m.art_present_cached(11),
            Some(false),
            "a generated fallback is NOT real art"
        );
        assert!(
            m.art_generation() > gen0,
            "a landed full frame bumps generation"
        );

        let gen1 = m.art_generation();
        m.land(
            &MediaRequest::TrackCover(12),
            &CoreFrame {
                full: Some(img()),
                placeholder: None,
                source: Some(ArtSource::Embedded),
            },
        );
        assert_eq!(
            m.art_present_cached(12),
            Some(true),
            "an embedded cover IS real art"
        );
        assert!(m.art_generation() > gen1);

        // An external cover (no embedded picture, resolved from a sibling file) counts as real
        // art too, matching the old `host.art`-backed probe (embedded-else-external).
        m.land(
            &MediaRequest::ArtistAvatar {
                cover_id: 13,
                seed: None,
            },
            &CoreFrame {
                full: Some(img()),
                placeholder: None,
                source: Some(ArtSource::External),
            },
        );
        assert_eq!(m.art_present_cached(13), Some(true));

        // A request with no embedded-art question (e.g. a Scan) is not recorded at all.
        m.land(
            &MediaRequest::Scan {
                source_uid: 1,
                album_uid: 2,
                index: 0,
            },
            &CoreFrame {
                full: Some(img()),
                placeholder: None,
                source: Some(ArtSource::Remote),
            },
        );
        assert_eq!(
            m.art_present_cached(1),
            None,
            "a Scan carries no track/cover id to record against"
        );
    }

    /// `art_confirmed` never blocks on a decode: the first ask (nothing recorded yet) returns
    /// `false` immediately, after scheduling the decode via `image`; a later ask, once `land` has
    /// recorded the real answer, reflects it without re-scheduling.
    #[test]
    fn art_confirmed_is_non_blocking_then_reflects_the_recorded_truth() {
        let m = MediaCache::new(); // unwired: no store, no GPU
        let want = DisplaySize {
            px: 160.0,
            scale: 2.0,
        };
        assert!(
            !m.art_confirmed(21, None, want),
            "unknown-yet classifies false for now, never a blocking guess"
        );
        m.record_art_for_test(21, true);
        assert!(
            m.art_confirmed(21, None, want),
            "once recorded, the confirmed answer is returned directly"
        );
    }
}

#[cfg(test)]
mod core_tests {
    use super::*;
    use soul_player_host::media::MediaRequest;

    #[test]
    fn a_full_tier_miss_blurs_up_from_a_cached_smaller_tier() {
        // A hero-sized request (bucket 512) whose sharp tier has not decoded yet stands in with the
        // SAME track's already-cached smaller thumb (bucket 128, loaded by the sidebar/queue), so
        // the view draws a soft upscaled preview instead of the bare placeholder. Store-less
        // wrapper: `image` returns that lower tier as `full`.
        let mut m = MediaCache::new();
        let req = MediaRequest::TrackCover(7);
        m.seed_tex_for_test((req.clone(), 128)); // the small thumb the queue row already loaded
        let hero = DisplaySize {
            px: 560.0,
            scale: 2.0,
        }; // 1120 device px -> Full tier -> bucket 2048
        assert_eq!(
            cache_bucket(hero),
            2048,
            "a Full-tier hero is its own bucket"
        );
        assert!(
            m.image(req, hero).full.is_some(),
            "a Full-tier miss blurs up from the cached 128-bucket thumb",
        );
        // With nothing smaller cached, there is no stand-in (the bare-placeholder path is unchanged).
        assert!(
            m.image(MediaRequest::TrackCover(8), hero).full.is_none(),
            "no lower tier cached -> no blur-up stand-in",
        );
    }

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
mod custom_tests {
    use super::*;
    use soul_player_host::media::{AlbumKey, MediaEntity};

    #[test]
    fn stems_match_the_core_scheme() {
        let uid = MediaEntity::Album(AlbumKey::Uid {
            source_uid: 0xABCD_0000_0000_0001,
            album_uid: 42,
        });
        assert_eq!(custom_stem(&uid), "albumuid-abcd000000000001-0000002a");
        let path = MediaEntity::Album(AlbumKey::Path("ephemeral/Artist/Album".into()));
        assert!(custom_stem(&path).starts_with("albumid-"));
        let artist = MediaEntity::Artist("Broke For Free".into());
        assert_eq!(custom_stem(&artist), "artist-broke-for-free");
    }

    #[test]
    fn fnv_matches_reference_vectors() {
        assert_eq!(fnv1a64(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64("a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64("foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn presence_set_tracks_known_stems() {
        // `has_custom`/`note_present_for_test` both take `&self` (the presence set is a
        // `RefCell`), so no `mut` binding is needed here.
        let m = MediaCache::new();
        let e = MediaEntity::Artist("X".into());
        assert!(!m.has_custom(&e));
        m.note_present_for_test(custom_stem(&e)); // seeds the in-memory set
        assert!(m.has_custom(&e));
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
        // Thumb targets fold to 128/256/512; Full targets get their OWN larger buckets (so a hero
        // or viewer never collapses onto the 512 Thumb ceiling and warm-hits a grid thumbnail).
        assert_eq!(size_bucket(64), 128);
        assert_eq!(size_bucket(129), 256);
        assert_eq!(size_bucket(512), 512);
        assert_eq!(size_bucket(1024), 1024);
        assert_eq!(size_bucket(1120), 2048);
        assert_eq!(size_bucket(4096), 4096);
        // The crux of the fix: a 512px grid thumb and a Full-tier hero land in DIFFERENT buckets,
        // so the hero decodes its own full tier instead of serving the cached 512 thumbnail.
        assert_ne!(
            cache_bucket(DisplaySize {
                px: 256.0,
                scale: 2.0
            }), // 512 device px -> Thumb -> 512
            cache_bucket(DisplaySize {
                px: 460.0,
                scale: 2.0
            }) // 920 device px -> Full -> 1024
        );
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
    fn grain_interior_fast_path_matches_the_wrapped_reference() {
        // The optimized interior (direct-index, no `rem_euclid`) must be BYTE-IDENTICAL to the
        // simple all-toroidal-wrap form it replaced, for every pixel including the 1-px border.
        let dim = 13u32; // odd + small, so both the border and a non-trivial interior are exercised
        let d = dim as usize;
        let got = grain_rgba(dim, true);
        // Independent reference: full white-noise field + an all-wrap high-pass at every pixel.
        let mut w = vec![0f32; d * d];
        for y in 0..d {
            for x in 0..d {
                w[y * d + x] = grain_hash(x as i32, y as i32, 0x9e37_79b9);
            }
        }
        let di = d as i32;
        let at = |x: i32, y: i32| w[(y.rem_euclid(di) as usize) * d + x.rem_euclid(di) as usize];
        for y in 0..d {
            for x in 0..d {
                let (xi, yi) = (x as i32, y as i32);
                let neigh = at(xi - 1, yi - 1)
                    + at(xi, yi - 1)
                    + at(xi + 1, yi - 1)
                    + at(xi - 1, yi)
                    + at(xi + 1, yi)
                    + at(xi - 1, yi + 1)
                    + at(xi, yi + 1)
                    + at(xi + 1, yi + 1);
                let hp = w[y * d + x] - neigh / 8.0;
                let expect = ((hp * GRAIN_SPREAD).abs().min(1.0) * 255.0) as u8;
                assert_eq!(
                    got[(y * d + x) * 4 + 3],
                    expect,
                    "alpha mismatch at ({x},{y})"
                );
            }
        }
    }

    #[test]
    fn generated_requests_clamp_to_one_thumb_bucket_but_real_art_does_not() {
        let huge = DisplaySize {
            px: 2048.0,
            scale: 2.0,
        };
        // A generated cover never renders above 512 device px (a cheap gradient that upscales),
        // so a huge art-less hero/viewer never triggers a ~half-second Full render.
        let g = effective_want(&MediaRequest::Generated(7), huge);
        assert!(
            g.px * g.scale <= 512.0,
            "generated clamped to <= 512 device px"
        );
        // ... and every LARGE generated size folds onto the one 512 bucket, so a single render
        // serves a big hero AND a full-screen viewer (small tiles keep their own smaller bucket).
        let hero = DisplaySize {
            px: 460.0,
            scale: 2.0,
        }; // 920 device px
        assert_eq!(
            cache_bucket(effective_want(&MediaRequest::Generated(7), huge)),
            cache_bucket(effective_want(&MediaRequest::Generated(7), hero)),
        );
        // Real art is NOT clamped: it genuinely needs its high tier.
        let real = effective_want(&MediaRequest::TrackCover(1), huge);
        assert_eq!(real.px * real.scale, huge.px * huge.scale);
    }

    #[test]
    fn one_album_cover_decode_serves_the_hero_and_the_detail_page() {
        // The exact bug-b scenario: a cover decoded for one surface must be reused when the SAME
        // album opens on another, not re-decoded from a low tier. cover_request routes every surface
        // to the one AlbumCover key; two surfaces at the same Full bucket are a DIRECT warm hit, and
        // a larger surface reuses the smaller cached tier as its instant blur-up stand-in.
        let mut m = MediaCache::new();
        let req = MediaRequest::AlbumCover {
            source_uid: 7,
            album_uid: 42,
        };
        // Two heroes of different point sizes that still fold to the same Full bucket (1024).
        let hero = DisplaySize {
            px: 400.0,
            scale: 2.0,
        }; // 800 dev -> Full -> 1024
        let detail = DisplaySize {
            px: 460.0,
            scale: 2.0,
        }; // 920 dev -> Full -> 1024
        assert_eq!(cache_bucket(hero), 1024);
        assert_eq!(
            cache_bucket(hero),
            cache_bucket(detail),
            "two large heroes share one Full bucket"
        );
        // Stand in for the hero's landed decode at that key.
        m.seed_tex_for_test((req.clone(), cache_bucket(hero)));
        // The detail hero asks for the SAME AlbumCover at the same bucket: a direct warm hit, full
        // tier present, no store touched (the warm path returns before `store.get`).
        assert!(
            m.image(req.clone(), detail).full.is_some(),
            "the detail hero reuses the hero's cached album cover"
        );
        // A LARGER surface (the full-screen viewer, bucket 2048) misses its own bucket but reuses
        // the cached 1024 tier as the soft blur-up stand-in, so it shows the cover instantly (then
        // sharpens) instead of popping from the bare placeholder.
        let viewer = DisplaySize {
            px: 560.0,
            scale: 2.0,
        }; // 1120 dev -> Full -> 2048
        assert_eq!(cache_bucket(viewer), 2048);
        let (sharp, soft) = m.image_pair(req, viewer);
        assert!(
            sharp.is_none(),
            "the 2048 tier is not decoded yet (no store)"
        );
        assert!(
            soft.is_some(),
            "but the cached 1024 tier stands in as the blur-up"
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

    /// `palette_from_rgba` is a pure k-means over a ThumbHash RGBA buffer (the old test fed it a
    /// JXL fixture decoded through the now-deleted app-side `media::decode`; the pure fn is tested
    /// directly instead). A hand-built buffer with a dark, a mid and a light cluster must yield
    /// three colours sorted darkest-first, each near its own cluster. Transparent pixels (alpha
    /// <= 24) are ignored.
    #[test]
    fn palette_extracts_three_colours_darkest_first() {
        // 9 opaque pixels: 3 near-black, 3 mid-grey, 3 near-white.
        let mut rgba = Vec::new();
        for _ in 0..3 {
            rgba.extend_from_slice(&[10, 10, 12, 255]);
        }
        for _ in 0..3 {
            rgba.extend_from_slice(&[120, 122, 118, 255]);
        }
        for _ in 0..3 {
            rgba.extend_from_slice(&[232, 230, 235, 255]);
        }
        let pal = palette_from_rgba(&rgba);
        let lum = |c: [u8; 3]| {
            0.299 * f32::from(c[0]) + 0.587 * f32::from(c[1]) + 0.114 * f32::from(c[2])
        };
        assert!(
            lum(pal[0]) <= lum(pal[1]) && lum(pal[1]) <= lum(pal[2]),
            "palette is returned darkest-first, got {pal:?}"
        );
        assert!(
            pal[0][0] < 60,
            "the darkest cluster stays dark, got {:?}",
            pal[0]
        );
        assert!(
            pal[2][0] > 180,
            "the lightest cluster stays light, got {:?}",
            pal[2]
        );
    }

    /// An empty or fully-transparent buffer has no sampleable pixel, so the palette falls back to
    /// the fixed neutral triple (never a panic or an out-of-range index into an empty cluster).
    #[test]
    fn palette_falls_back_on_no_opaque_pixels() {
        let fallback: CoverPalette = [[32, 32, 40], [56, 56, 68], [92, 92, 108]];
        assert_eq!(palette_from_rgba(&[]), fallback);
        // All-transparent pixels are filtered out too, yielding the same fallback.
        let transparent = [200u8, 200, 200, 0, 10, 10, 10, 0];
        assert_eq!(palette_from_rgba(&transparent), fallback);
    }

    // A cheap, non-GPU `rune::Image`: `ImageCache::new` + `.rgba` build decoded mip pixel
    // buffers purely in CPU memory (no live GPU/window needed); this is the exact pattern the
    // old `media/cache.rs`'s own non-GPU unit tests already use.
    fn mk_img() -> rune::Image {
        let cache = rune::ImageCache::new(std::sync::Arc::new(|| {}));
        cache.rgba(1, 1, vec![1, 2, 3, 255])
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;
    use soul_player_host::media::DisplaySize;

    #[test]
    fn path_key_buckets_by_size() {
        let p = std::path::Path::new("/covers/x.png");
        assert_ne!(
            path_key(
                p,
                DisplaySize {
                    px: 40.0,
                    scale: 1.0
                }
            ),
            path_key(
                p,
                DisplaySize {
                    px: 2048.0,
                    scale: 1.0
                }
            ),
        );
    }
}
