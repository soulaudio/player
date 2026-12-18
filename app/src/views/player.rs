//! Now-playing panel: cover art, title/artist, transport controls, and the
//! hand-built seek + volume sliders (`views::slider`). Pinned at the bottom
//! of the fixed-width `views::sidebar`, so every row below is sized to fit
//! that width exactly rather than the full-window numbers Tasks 5-6 built
//! it at.
#![forbid(unsafe_code)]

use std::path::Path;

use rune::tok::motion;
use rune::{
    Align, Cursor, Cx, El, Icon, Image, SurfaceFit, Transition, Tx, WheelEvent, col, el, icon, row,
    text,
};
use soul_player_host::media::{album_seed, artist_seed};
use soul_player_host::{AlbumUidRef, Command, RepeatMode, SignalPath, SourceFormat, TrackView};

use crate::media::{DisplaySize, MediaRequest};
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::icons;
use crate::views::slider::slider;
use crate::{State, set_volume, toggle_mute};

/// The researched default volume step for a notched wheel tick, 5%, as
/// YouTube/Spotify-style players use (and the Up/Down keys). `Shift` drops to a
/// 1% fine step.
const VOL_WHEEL_STEP: f32 = 0.05;
const VOL_WHEEL_STEP_FINE: f32 = 0.01;
/// Trackpad (precise) deltas are proportional to travel at this gain, capped to
/// one coarse step per event so a flick can't lurch the volume 0→100.
const VOL_WHEEL_PRECISE_GAIN: f32 = 0.005;
const VOL_WHEEL_PRECISE_FINE_GAIN: f32 = 0.001;

/// The volume change for one wheel/trackpad event, following researched best
/// practice. A notched wheel steps a fixed amount per notch (5%, or 1% with
/// `Shift`); a trackpad's `precise` deltas move proportionally but are capped to
/// one coarse step so a fling can't jump far; coasting `momentum` is ignored so a
/// swipe nudges a few steps rather than flinging. `dy` follows rune's convention:
/// positive pans the content DOWN, which reveals the top of a list (a scroll UP,
/// the same delta every scroll view in the app takes), so `dy > 0` (scrolling up)
/// RAISES the volume and `dy < 0` lowers it, matching the Up/Down keys and the OS
/// scroll direction. Pure, so the mapping is unit-tested without a Runtime.
fn wheel_volume_delta(e: &WheelEvent) -> f32 {
    if e.momentum || e.dy == 0.0 {
        return 0.0;
    }
    if e.precise {
        let gain = if e.mods.shift {
            VOL_WHEEL_PRECISE_FINE_GAIN
        } else {
            VOL_WHEEL_PRECISE_GAIN
        };
        (e.dy * gain).clamp(-VOL_WHEEL_STEP, VOL_WHEEL_STEP)
    } else {
        let step = if e.mods.shift {
            VOL_WHEEL_STEP_FINE
        } else {
            VOL_WHEEL_STEP
        };
        if e.dy > 0.0 { step } else { -step }
    }
}

/// A compact one-line summary of the current track's decode→output chain for
/// the now-playing panel, e.g. `DSD64 · 44.1→48 kHz · RG +2.3 dB` (DSD stays
/// DSD), `16-bit · 44.1 kHz` (a matched-rate, sample-rate-exact PCM path), or
/// `24-bit · 96 kHz`. `a→b kHz` means the engine resamples; a single rate means
/// no resample. Pure, so it's unit-tested without a Runtime.
fn signal_path_summary(sp: &SignalPath) -> String {
    use std::fmt::Write;
    // kHz label: whole kHz stays integer (48, 96), fractional keeps one place
    // (44.1, 88.2, 176.4).
    fn khz(hz: u32) -> String {
        if hz % 1000 == 0 {
            format!("{}", hz / 1000)
        } else {
            format!("{:.1}", f64::from(hz) / 1000.0)
        }
    }
    let mut out = String::new();
    match sp.source {
        // rate_hz / (44100 base × 64) → 1/2/4/8 → DSD64/128/256/512.
        SourceFormat::Dsd { rate_hz } => {
            let _ = write!(out, "DSD{}", (rate_hz / 44_100 / 64).max(1) * 64);
        }
        SourceFormat::Pcm { bits } => {
            let _ = write!(out, "{bits}-bit");
        }
    }
    if sp.resampling {
        let _ = write!(
            out,
            " · {}→{} kHz",
            khz(sp.decoded_rate),
            khz(sp.device_rate)
        );
    } else {
        let _ = write!(out, " · {} kHz", khz(sp.decoded_rate));
    }
    if sp.replay_gain_db.abs() >= 0.05 {
        let _ = write!(out, " · RG {:+.1} dB", sp.replay_gain_db);
    }
    out
}

/// Now-playing cover side, in points, the old app's `w-10` (40 px).
const COVER_SIZE: f32 = 40.0;
/// Queue-row cover side: the old app's small `TrackItem` thumbnail (`w-8`, 32 px).
pub const QUEUE_COVER: f32 = 32.0;
/// NowPlayingPanel padding: the old app's `p-4` (16 px).
const NP_PAD: f32 = space::LG;
/// The controls block below the now-playing row (old app's `px-4 pt-2 pb-4`).
const CTRL_PAD_X: f32 = space::LG;
const CTRL_PAD_T: f32 = space::SM;
const CTRL_PAD_B: f32 = space::LG;
/// Gap between the controls rows (old app's `space-y-3`) and eyebrow→row (`mb-3`).
const CTRL_GAP: f32 = space::MD;
/// Fixed label widths flanking the seek bar (current/duration, e.g.
/// `"12:34"`) and the volume bar (`"Vol"` / `"100%"`); the sliders
/// (`.grow(1.0)`, see `views::slider`) take whatever's left of the row
/// after these and the row gaps.
const TIME_LABEL_W: f32 = 36.0;
const VOL_PCT_W: f32 = 38.0;
/// Gap between a row's fixed labels and its slider, and between the
/// transport row's buttons, tightened from Task 5-6's full-width numbers
/// so shuffle/prev/play/next/repeat fit the sidebar's ~248pt content width.
const ROW_GAP: f32 = space::SM;
/// Transport-button side (circular, so each button's radius is half this); the
/// centre play/pause button is a touch larger.
const BTN_SIZE: f32 = 32.0;
const PLAY_SIZE: f32 = 40.0;

fn fmt_dur(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// The muted cover box at `size` pt with a centered music-note glyph, for no
/// now-playing track, a track with no embedded art, or art that is still
/// decoding or failed, a placeholder that reads as "no art", not a blank box.
fn cover_placeholder(size: f32, corner: f32, p: &Palette) -> El {
    el().key("cover")
        .size(size, size)
        .radius(corner)
        .fill(p.muted)
        .center()
        .child(icon(&icons::MUSIC, (size * 0.5).round()).color(p.text_secondary))
}

/// A GLYPHLESS muted box, the cold placeholder for an AVATAR: an artist card /
/// hero overlays its own person silhouette, so a music-note underneath would show
/// a second icon through the scrim (both an avatar and a music note). Just the
/// neutral fill; the silhouette carries the "no photo" meaning on its own.
fn avatar_placeholder(size: f32, corner: f32, p: &Palette) -> El {
    el().key("cover")
        .size(size, size)
        .radius(corner)
        .fill(p.muted)
}

/// Whether `frame` has no drawable tier yet (no decoded art and no ThumbHash
/// placeholder): the genuinely-cold state where [`image_el`] would fall back to
/// its music-note placeholder. An avatar caller uses this to substitute a
/// glyphless box instead.
fn frame_is_cold(frame: &crate::media::MediaFrame) -> bool {
    frame
        .full
        .as_ref()
        .filter(|i| i.error().is_none())
        .is_none()
        && frame
            .placeholder
            .as_ref()
            .filter(|i| i.error().is_none())
            .is_none()
}

/// The seed of the generated cover for track `id` when it has no art: its album (by title,
/// matching how the library groups albums), else its artist, else its title, else a hash of its
/// id. `Some` for any existing track (so an art-less track always shows a generated gradient, not
/// the bare placeholder); `None` only when the id names no track.
pub(crate) fn generated_seed_for_track(s: &State, id: u32) -> Option<u64> {
    let t = s.track(id)?;
    // A track that EXISTS always gets a generated-cover seed, so an art-less track shows our
    // generated gradient instead of the bare music-note placeholder. Prefer the album (so an
    // album's tracks share one cover), then the artist, then the track title; a track with no
    // text metadata at all falls back to a stable hash of its id, so it still gets a distinct
    // gradient rather than the placeholder.
    Some(
        t.album
            .as_deref()
            .and_then(album_seed)
            .or_else(|| t.artist.as_deref().and_then(artist_seed))
            .or_else(|| t.title.as_deref().and_then(album_seed))
            .unwrap_or_else(|| seed_from_id(id)),
    )
}

/// A well-mixed, deterministic seed from a track id (SplitMix64 finalizer), the last-resort
/// generated-cover seed for a track carrying no album / artist / title text at all. Avoids the
/// dull gradient a raw small integer would produce.
fn seed_from_id(id: u32) -> u64 {
    let mut z = u64::from(id).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// THE shared progressive cover renderer: a never-background blur-up stack. From the resolved
/// [`MediaFrame`](crate::media::MediaFrame) plus an optional instant `floor`, it paints an opaque
/// cover-coloured FLOOR that is always present (so a load or a tier upgrade never flashes the
/// backdrop) with the sharp decoded tier dissolving in over it. The view never blocks on a decode;
/// a cold arted cover shows the neutral skeleton and fills in as the store resolves it off-thread.
///
/// `floor` is the caller's instant stand-in when the store has no ThumbHash yet: a generated
/// cover's tiny synchronous gradient (byte-identical to the store's full render, so the sharp tier
/// swaps in as a pure sharpen). Embedded covers pass `None` and fall back to the frame's ThumbHash.
pub(crate) fn image_el(
    frame: crate::media::MediaFrame,
    floor: Option<Image>,
    fade_in: bool,
    size: f32,
    corner: f32,
    p: &Palette,
    fit: SurfaceFit,
) -> El {
    // `fit` is `Fill` (aspect-fill + crop to a flush square) for cover TILES (grid cards, detail
    // hero, playlist tiles) where the art should read 1:1, and `Fit` (whole art, letterboxed) for
    // the small inline thumbnails (track rows, now playing, queue) where showing the complete
    // cover matters more. Square art reads identically either way; the choice only bites
    // non-square art (a landscape photo, a non-square embedded picture).
    let layer = move |img: &Image, key: &'static str| {
        el().key(key)
            .size(size, size)
            .radius(corner)
            .pixels_fit(img.pixels(), fit) // arch-allow: THE shared media renderer (image_el)
            .absolute(0.0, 0.0)
    };
    let full = frame.full.as_ref().filter(|i| i.error().is_none());
    // The instant blur-up FLOOR: prefer the store's ThumbHash placeholder (an accurate low-res blur
    // of the real art), else the caller's stand-in (a generated cover's tiny gradient, the
    // never-muted fallback a cold cover shows instead of the bare backdrop). Opaque and present
    // whenever we can show the cover at all, so nothing ever dissolves through the backdrop.
    let floor = frame
        .placeholder
        .filter(|i| i.error().is_none())
        .or_else(|| floor.filter(|i| i.error().is_none()));
    // Truly cold: no decoded tier AND no floor (an arted cover on its genuine first load). The
    // neutral skeleton, never the page backdrop; the first tier fades in over it once it lands.
    if full.is_none() && floor.is_none() {
        return cover_placeholder(size, corner, p);
    }
    // A rounded, clipped box filled with the neutral skeleton (the ultimate floor, so even a
    // letterboxed `Fit` cover mats onto the skeleton, never the backdrop).
    let mut stack = el()
        .key("cover")
        .size(size, size)
        .radius(corner)
        .fill(p.muted);
    // FLOOR: stable-keyed, opaque, NO transition. It must persist unbroken under the sharp tier so
    // no frame is ever without a cover-like image (the fix for a generated cover flashing dark on a
    // switch). A generated floor is the same gradient as the full tier, just soft.
    if let Some(floor) = floor.as_ref() {
        stack = stack.child(layer(floor, "cover-floor"));
    }
    // SHARP: the best decoded tier, STABLE-keyed so a tier upgrade (128 -> 512) swaps pixels in
    // PLACE (no remount, no exit-fade, no gap). `fade_in` gives it an ENTER-ONLY opacity transition
    // (it dissolves in over the floor the first time it mounts, and NEVER fades OUT to the backdrop
    // on an eviction/flicker). The hero passes `fade_in = false`: its own poll-driven track
    // crossfade owns the motion, and a rune enter fade here would duel it and expose the backdrop
    // between the two, so its sharp mounts instant.
    if let Some(full) = full {
        let sharp = layer(full, "cover-sharp");
        let sharp = if fade_in {
            sharp.transition(Transition::asymmetric(
                Transition::opacity(),
                Transition::none(),
            ))
        } else {
            sharp.transition(Transition::none())
        };
        stack = stack.child(sharp);
    }
    stack
}

/// How far the GRID artist avatar's texture is downscaled below its draw size. The texture is
/// requested at `size * AVATAR_SOFT_SCALE` and drawn at `size`, so the bilinear upscale softens the
/// art behind the silhouette glyph: this is the soft look the cards used to get from a live `.blur()`,
/// but WITHOUT the per-element offscreen render target a blur allocates (which pooled into ~1 GB of
/// GPU-shared scratch across the virtualized grid, see `media_card`). The softness lives in a small
/// cached texture governed by the byte-budgeted LRU, so it scales to any grid size. A generated
/// gradient is already smooth, so the downscale is invisible on art-less artists; only a real-art
/// avatar visibly softens. ~0.33 is a ~3x upscale, matching the old blur's strength without looking
/// interpolated.
const AVATAR_SOFT_SCALE: f32 = 0.33;
/// A floor (logical px) on the downscaled avatar texture, so a very dense grid still requests a sane
/// texture rather than a degenerate few-pixel one.
const AVATAR_SOFT_MIN_PX: f32 = 24.0;

/// A GRID artist avatar: the cover track's real art if it has any, else the generated cover seeded by
/// the **artist** (not the album), so an art-less artist keeps one look everywhere. Drawn at `size`,
/// but with the texture requested at a FRACTION of it ([`AVATAR_SOFT_SCALE`]) so it upscales soft, the
/// old per-card blur look without its render-target cost. The artist detail HERO calls
/// [`artist_avatar`] directly and stays full-resolution.
pub fn artist_cover(
    s: &State,
    cover_id: u32,
    artist: &str,
    size: f32,
    corner: f32,
    p: &Palette,
    scale: f32,
) -> El {
    let tex_px = (size * AVATAR_SOFT_SCALE).max(AVATAR_SOFT_MIN_PX);
    let frame = s.media.image(
        MediaRequest::ArtistAvatar {
            cover_id,
            seed: artist_seed(artist),
        },
        DisplaySize { px: tex_px, scale },
    );
    // Cold: a glyphless box, not the music-note placeholder, so the card's person
    // silhouette never sits over a second (music) icon while the avatar loads.
    if frame_is_cold(&frame) {
        return avatar_placeholder(size, corner, p);
    }
    image_el(frame, None, true, size, corner, p, SurfaceFit::Fill)
}

/// The shared [`MediaRequest::ArtistAvatar`] render (the grid card AND the artist detail hero): one
/// request, resolved off the UI thread (F1, no synchronous `has_art` probe) -- the cover track's
/// real art if it carries any, else the generated cover seeded by `seed` (the ARTIST, not the
/// album, so an art-less artist keeps ONE look across its card and its hero; the detail hero used
/// to route through `cover_request` and fall back to the album-name gradient, so it differed from
/// the card). The view gets the best tier instantly and fills in later.
pub fn artist_avatar(
    s: &State,
    cover_id: u32,
    seed: Option<u64>,
    size: f32,
    corner: f32,
    p: &Palette,
    scale: f32,
) -> El {
    let frame = s.media.image(
        MediaRequest::ArtistAvatar { cover_id, seed },
        DisplaySize { px: size, scale },
    );
    if frame_is_cold(&frame) {
        return avatar_placeholder(size, corner, p);
    }
    image_el(frame, None, true, size, corner, p, SurfaceFit::Fill)
}

/// A rounded cover TILE at `size` pt: the track's decoded art if ready, else its generated
/// cover (album / artist seeded), else the placeholder. Cover-crops to a flush 1:1 square
/// (`Fill`), for the grid cards, detail hero and playlist tiles. For the small inline thumbnails
/// (track rows, now playing, queue) use [`cover_inline`], which shows the WHOLE art instead.
pub fn cover(s: &State, id: Option<u32>, size: f32, corner: f32, p: &Palette, scale: f32) -> El {
    track_cover(s, id, size, corner, p, scale, SurfaceFit::Fill)
}

/// Like [`cover`] but draws the FULL art (`Fit`, letterboxed in the box) rather than
/// cover-cropping to a square: the small inline thumbnails beside a track's text (the track rows,
/// now playing, queue) show the complete cover, so a non-square embedded picture is never cropped
/// to an unrecognizable centre square. Square art reads identically to [`cover`].
pub fn cover_inline(
    s: &State,
    id: Option<u32>,
    size: f32,
    corner: f32,
    p: &Palette,
    scale: f32,
) -> El {
    track_cover(s, id, size, corner, p, scale, SurfaceFit::Fit)
}

/// Shared body of [`cover`] / [`cover_inline`]: resolve the track's embedded cover (else its
/// seeded generated fallback, else the placeholder) off the UI thread and draw it with `fit`.
/// One request, no synchronous `has_art` probe (F1, nav-instant): the module returns the best
/// tier instantly (a cached thumb / ThumbHash placeholder, else the neutral skeleton) and
/// schedules the embedded-cover read on the worker; a track WITH art shows the skeleton while it
/// decodes (never a gradient flash), an art-less track resolves to its seeded cover.
fn track_cover(
    s: &State,
    id: Option<u32>,
    size: f32,
    corner: f32,
    p: &Palette,
    scale: f32,
    fit: SurfaceFit,
) -> El {
    let Some(id) = id else {
        return cover_placeholder(size, corner, p);
    };
    let want = DisplaySize { px: size, scale };
    let req = cover_request(s, id);
    let floor = generated_floor_for(s, &req);
    let frame = s.media.image(req, want);
    // `fade_in = true`: a grid/row cover has no outer crossfade of its own, so the shared renderer's
    // enter fade is its blur-up. The Now Playing hero uses `cover_no_fade` instead.
    image_el(frame, floor, true, size, corner, p, fit)
}

/// A cover (`Fill`) with the shared renderer's own enter fade DISABLED (`fade_in = false`), for a
/// context that owns the cover's motion itself: the Now Playing hero, whose track change is animated
/// by the page's poll-driven crossfade ([`crate::tick_np_crossfade`]). A second rune fade inside the
/// cover would duel that crossfade and flash the backdrop between the two. Tier upgrades still
/// sharpen in place over the floor.
pub fn cover_no_fade(
    s: &State,
    id: Option<u32>,
    size: f32,
    corner: f32,
    p: &Palette,
    scale: f32,
) -> El {
    let Some(id) = id else {
        return cover_placeholder(size, corner, p);
    };
    let want = DisplaySize { px: size, scale };
    let req = cover_request(s, id);
    // The gradient floor is ONLY for a genuinely art-less cover (a `Generated` request); an arted
    // cover must NEVER flash its (wrong, random) gradient while its real art loads. An arted cover's
    // never-background floor is its ThumbHash blur (image_el falls back to it); until that exists,
    // the page's crossfade holds the OLD cover, so the hero still never shows the bare backdrop.
    let floor = generated_floor_for(s, &req);
    let frame = s.media.image(req, want);
    image_el(frame, floor, false, size, corner, p, SurfaceFit::Fill)
}

/// The Now Playing hero cover as a poll-driven BLUR-UP. It draws the best SMALL cached tier (`soft`:
/// a sidebar/queue thumb, or the ThumbHash, naturally blurry upscaled) as an opaque floor, and fades
/// the requested HIGH tier (`sharp`) in over it by `sharp_fade` (0..=1, stepped by the page poll in
/// [`crate::tick_np_crossfade`]). So the cover visibly resolves from low to high resolution instead
/// of popping, and never shows the bare backdrop. It reports via `np_sharp_ready` whether the sharp
/// tier is present, so the poll advances the fade exactly as it lands. An art-less cover uses the
/// generated gradient as the soft floor (its `sharp` is the generated full).
pub fn cover_hero_progressive(
    s: &State,
    id: Option<u32>,
    size: f32,
    corner: f32,
    p: &Palette,
    scale: f32,
    sharp_fade: f32,
) -> El {
    let Some(id) = id else {
        s.np_sharp_ready.set(true);
        return cover_placeholder(size, corner, p);
    };
    let want = DisplaySize { px: size, scale };
    let req = cover_request(s, id);
    // Warm an intermediate 256px tier so an arted hero climbs 128 -> 256 -> full as the full tier
    // decodes, rather than sitting on the queue's 128 thumb (the only lower tier) until the slow
    // full decode lands. 256 is a distinct cache bucket from the full (so it never blocks fetching
    // it) and decodes far faster, bridging the gap; the full then fades in over it. A generated
    // cover skips this: its instant synchronous gradient floor is already its low-res stand-in.
    // (A finer 512 rung is not possible here: it shares the full's bucket, and a cached 512 thumb
    // would stop the full ever being fetched through the warm-hit short-circuit.)
    if !matches!(req, MediaRequest::Generated(_)) {
        let _ = s.media.image(
            req.clone(),
            DisplaySize {
                px: 256.0,
                scale: 1.0,
            },
        );
    }
    let (sharp, soft) = s.media.image_pair(req.clone(), want);
    let sharp = sharp.filter(|i| i.error().is_none());
    // Soft floor: the low-res tier, else (art-less) the generated gradient. The sharp tier's presence
    // is what the poll waits on, so report it before any early return.
    let soft = soft
        .filter(|i| i.error().is_none())
        .or_else(|| generated_floor_for(s, &req));
    s.np_sharp_ready.set(sharp.is_some());
    if sharp.is_none() && soft.is_none() {
        return cover_placeholder(size, corner, p);
    }
    let layer = move |img: &Image, key: &'static str| {
        el().key(key)
            .size(size, size)
            .radius(corner)
            .pixels_fit(img.pixels(), SurfaceFit::Fill) // arch-allow: shared hero media renderer
            .absolute(0.0, 0.0)
    };
    let mut stack = el()
        .key("cover")
        .size(size, size)
        .radius(corner)
        .fill(p.muted);
    if let Some(soft) = soft.as_ref() {
        stack = stack.child(layer(soft, "cover-floor"));
    }
    if let Some(sharp) = sharp.as_ref() {
        // The high-res tier over the soft floor, its opacity stepped by the poll: a blur-up, never a
        // pop. No rune transition -- a decode landing is a wake, which rune lands instantly anyway.
        stack = stack.child(layer(sharp, "cover-sharp").opacity(sharp_fade.clamp(0.0, 1.0)));
    }
    stack
}

/// The instant blur-up floor for a cover request: a tiny synchronous render of the generated
/// gradient when the request IS a generated cover (an art-less track/album/artist/playlist), so it
/// shows its gradient the frame it appears instead of flashing the backdrop; `None` for an embedded
/// request (whose floor is the store's ThumbHash, applied inside [`image_el`]) so an arted cover is
/// never briefly painted with a wrong gradient.
fn generated_floor_for(s: &State, req: &MediaRequest) -> Option<Image> {
    match req {
        MediaRequest::Generated(seed) => s.media.generated_floor(*seed),
        _ => None,
    }
}

/// The media request for track `id`'s cover. Known-art-less tracks go straight to the seeded
/// generated cover (no flash); an arted track routes through its ALBUM's durable cover key so every
/// surface shares one cache entry per album; an art-less local track uses the generated gradient.
///
/// Routing the cover through [`MediaRequest::AlbumCover`] (not a per-track `TrackCover(id)`) is what
/// makes the cache reusable across surfaces: the Now Playing hero, the album detail hero, the grid
/// card, the track rows and the full-screen viewer all resolve the SAME album to the SAME key, so a
/// cover already decoded on one page is an instant cache HIT on the next (and only one disk thumb is
/// stored per album, not one per track). Core resolves a local `AlbumCover` via the album's
/// representative track (embedded-else-folder-else-generated), identical pixels to the old per-track
/// request. It also means `land` never records a per-track `art_present` entry for these covers
/// (`art_id_of` returns `None` for `AlbumCover`), so a transient remote fetch failure recovers on
/// the next frame instead of pinning the track to the gradient for the session.
///
/// The decode-free `has_art` flag answers art-less for a LOCAL track instantly (no probe decode);
/// the probe-populated `art_present_cached` stays as the fallback for a track the flag can't speak
/// for yet (a corrupt local picture that fails to decode records `false` and flips to the gradient).
pub(crate) fn cover_request(s: &State, id: u32) -> MediaRequest {
    let Some(t) = s.track(id) else {
        return MediaRequest::Generated(generated_seed_for_track(s, id).unwrap_or(0));
    };
    // A user-set custom album cover ("Edit Artwork") wins over the embedded/generated art on EVERY
    // surface that resolves a cover by track id -- the queue, the track rows, the Now Playing bar +
    // hero, and the full-screen viewer -- the same edited cover the album grid card and detail hero
    // already show from `custom_path`. Routed through the album's ONE durable `Custom` key so every
    // surface shares a single cache entry (like `AlbumCover`). Gated on `has_custom` first, since
    // core returns `Failed` for a `Custom` request with nothing set. Checked BEFORE the art-less
    // short-circuit below so an album whose tracks have NO embedded art but a user cover still shows
    // it (issue #721: "edited album cover doesnt show in queue ... albums with no cover image").
    if let Some(a) = t.album_ref {
        let entity =
            crate::views::detail_page::entity_of_album(&crate::covers::AlbumIdentity::Uid {
                source_uid: a.source_uid,
                album_uid: a.album_uid,
            });
        if s.media.has_custom(&entity) {
            return MediaRequest::Custom(entity);
        }
    }
    // A genuinely art-less LOCAL track (decode-free flag), or any track a prior probe confirmed
    // art-less, goes STRAIGHT to the seeded generated gradient -- no probe decode, no flash.
    let known_art_less =
        (t.remote_source.is_none() && !t.has_art) || s.media.art_present_cached(id) == Some(false);
    if known_art_less {
        return MediaRequest::Generated(generated_seed_for_track(s, id).unwrap_or(0));
    }
    // Otherwise route through the album's durable cover key (shared across all surfaces). Fall back
    // to the per-track cover only when the track has no durable album identity (an ephemeral
    // `source_uid == 0`, e.g. `Library::scan`), where no `AlbumCover` key can be formed.
    match t.album_ref {
        Some(a) => MediaRequest::AlbumCover {
            source_uid: a.source_uid,
            album_uid: a.album_uid,
        },
        None => MediaRequest::TrackCover(id),
    }
}

/// A rounded cover box at `size` pt showing the generated gradient for `seed` (the deterministic
/// art an art-less album / artist / playlist falls back to, seeded by its name). Decoded off the
/// UI thread through the same pipeline as every other tile. Shared by the playlist grid + detail
/// for an empty playlist, mirroring how an art-less album shows its generated cover.
pub fn generated(s: &State, seed: u64, size: f32, corner: f32, p: &Palette, scale: f32) -> El {
    let frame = s.media.image(
        MediaRequest::Generated(seed),
        DisplaySize { px: size, scale },
    );
    image_el(
        frame,
        s.media.generated_floor(seed),
        true,
        size,
        corner,
        p,
        SurfaceFit::Fill,
    )
}

/// A rounded cover box at `size` pt showing the decoded image at `path` (a
/// playlist's custom cover file), or the placeholder when it hasn't decoded
/// yet, the cache isn't wired, or the file can't be read. Mirrors [`cover`]
/// but keyed by an on-disk path instead of a library track id.
pub fn cover_from_path(
    s: &State,
    path: &Path,
    size: f32,
    corner: f32,
    p: &Palette,
    scale: f32,
) -> El {
    cover_from_path_impl(s, path, size, corner, p, scale, true)
}

/// Like [`cover_from_path`] but with the shared renderer's own enter fade DISABLED, for the
/// full-screen cover viewer: the modal appears as one unit, so a second fade inside it (which, over
/// the dim backdrop, reads as the cover flickering in from dark and then popping to the sharp tier)
/// is wrong. The cover shows its best tier at once and sharpens in place.
pub fn cover_from_path_no_fade(
    s: &State,
    path: &Path,
    size: f32,
    corner: f32,
    p: &Palette,
    scale: f32,
) -> El {
    cover_from_path_impl(s, path, size, corner, p, scale, false)
}

fn cover_from_path_impl(
    s: &State,
    path: &Path,
    size: f32,
    corner: f32,
    p: &Palette,
    scale: f32,
    fade_in: bool,
) -> El {
    let frame = s
        .media
        .image_from_path(path, DisplaySize { px: size, scale });
    image_el(frame, None, fade_in, size, corner, p, SurfaceFit::Fill)
}

/// Whether the custom cover at `cover` should animate: true only while the pointer rests on that
/// exact cover (`hovered`). One predicate so the grid cards and the detail hero never drift.
pub(crate) fn should_animate_cover(hovered: Option<&Path>, cover: &Path) -> bool {
    hovered == Some(cover)
}

/// A custom-cover tile that plays its animation while `animate` is true. At rest (or for a
/// non-animated file) it is identical to [`cover_from_path`]; while animating it draws Rune's
/// animating image over the static first frame as a floor, so the still shows until the animation
/// decodes and there is no flash.
pub fn cover_from_path_animated(
    s: &State,
    path: &Path,
    size: f32,
    corner: f32,
    p: &Palette,
    scale: f32,
    animate: bool,
) -> El {
    // Gate on the file actually being an animated GIF (cached sniff): a static custom cover
    // (JPEG/PNG, or a single-frame GIF) renders the plain still and never requests the animating
    // load, so hovering it costs nothing extra and the poll never keeps the renderer awake for it.
    if !animate || !s.media.path_is_animated(path) {
        return cover_from_path_impl(s, path, size, corner, p, scale, true);
    }
    let want = DisplaySize { px: size, scale };
    let floor = s.media.image_from_path(path, want).full;
    let frame = s.media.image_from_path_animated(path, want);
    image_el(frame, floor, true, size, corner, p, SurfaceFit::Fill)
}

/// The full-screen cover viewer's image: a smooth low-to-high blur-up, like the Now Playing hero,
/// NOT a plain `cover` (whose single sharp layer, over the dim modal backdrop, flickered in from
/// dark and then popped to the forced high tier). The best SMALLER cached tier is an opaque FLOOR;
/// the requested sharp tier fades in OVER it (the modal-open commit is input-caused, and later
/// tiers ride the animated media pump), so it dissolves. A 256px tier is warmed so the floor is
/// present even for a cover never shown in a grid first, avoiding any fade from the bare backdrop.
pub fn cover_viewer_image(
    s: &State,
    id: u32,
    size: f32,
    corner: f32,
    p: &Palette,
    scale: f32,
) -> El {
    let want = DisplaySize { px: size, scale };
    let req = cover_request(s, id);
    // Ensure a non-dark backing: warm a mid tier the sharp can fade in over.
    let _ = s.media.image(
        req.clone(),
        DisplaySize {
            px: 256.0,
            scale: 1.0,
        },
    );
    let (sharp, soft) = s.media.image_pair(req, want);
    image_el(
        crate::media::MediaFrame {
            full: sharp,
            placeholder: None,
        },
        soft,
        true,
        size,
        corner,
        p,
        SurfaceFit::Fill,
    )
}

/// A rounded cover box at `size` pt for a REMOTE album's grid tile: the server-rendered
/// cover thumbnail (`MediaRequest::AlbumCover` -> core's `RemoteMediaSource`), resolved off
/// the UI thread like every other tile (the store returns the best tier instantly and fetches
/// the rest on the worker). Used only for a remote album card (`media_card`), where `host.art`
/// has no local file to read; a LOCAL album keeps the embedded / generated [`cover`] path. A
/// failed fetch (no server cover, offline) resolves to the neutral placeholder, never a wrong
/// image.
pub fn remote_album_cover(
    s: &State,
    album: AlbumUidRef,
    size: f32,
    corner: f32,
    p: &Palette,
    scale: f32,
) -> El {
    let frame = s.media.image(
        MediaRequest::AlbumCover {
            source_uid: album.source_uid,
            album_uid: album.album_uid,
        },
        DisplaySize { px: size, scale },
    );
    image_el(frame, None, true, size, corner, p, SurfaceFit::Fill)
}

/// Side of the inline "remote" badge icon marking a track whose source is a
/// remote server (`TrackView::remote_source`), small enough to read as a
/// marker next to a title, not a second glyph competing for attention.
const REMOTE_BADGE_PX: f32 = 12.0;

/// A subtle cloud glyph marking a track that streams from a remote source
/// rather than sitting on local disk (`TrackView::remote_source`). Shared by
/// the one shared track row (`views::track_row`, used by the main track list and
/// the album/artist/genre/playlist detail pages) and the now-playing title line
/// below, nothing renders for a local track, since local is the unremarked default.
///
/// `host` names WHICH remote server the track streams from (`remote_source`'s
/// `Some` payload), it drives the hover tooltip ([`El::help`], shown after
/// the system's hover delay) so the badge is more than a bare flag: resting
/// the pointer on the cloud answers "remote from where". The accessible
/// label stays the generic "Remote track" (assistive tech reads it
/// immediately, with no hover); the host-naming tooltip is additive.
pub(crate) fn remote_badge(track_id: u32, host: &str, p: &Palette) -> El {
    remote_badge_for(&format!("track-remote-{track_id}"), host, p)
}

/// [`remote_badge`]'s key-generic form: the same cloud glyph + "streams from
/// {host}" tooltip, but keyed by whatever stable identity the caller has in
/// hand rather than a track id. A grid card or a detail-page header has no
/// single track id to key by (a card represents a whole album/artist/genre),
/// so callers build their own stable key (e.g. `"{card_key}-remote"`,
/// `"{prefix}-remote"`) and pass it straight through.
pub(crate) fn remote_badge_for(key: &str, host: &str, p: &Palette) -> El {
    el().key(key.to_string())
        .role("img")
        .label(t!("library.remoteTrack").to_string())
        .help(t!("library.streamsFrom", host => host).to_string())
        .child(icon(&icons::CLOUD, REMOTE_BADGE_PX).color(p.text_secondary))
}

/// A grouped card's (album/artist/genre) remote-source consensus: `Some(host)`
/// only when every track folded into the group shares that same `Some(host)`
/// `remote_source`; `None` the instant a local track (`None`) or a second,
/// differing host appears, and `None` for an empty group. Mirrors the
/// grouping functions' own "first-seen wins, mismatch locks to Unknown" style,
/// but for source-ness a mismatch locks to "no badge" rather than falling back
/// to a placeholder value, a mixed/local card is the unremarked default, same
/// as a single local track. Shared by every grouping fn (`group_albums`,
/// `group_artists`, `group_genres`) so the grid cards and the detail-page
/// header (which just reads the already-grouped struct's field) agree.
pub(crate) fn group_remote_source<'a, I>(sources: I) -> Option<String>
where
    I: IntoIterator<Item = &'a Option<String>>,
{
    let mut iter = sources.into_iter();
    let first = iter.next()?.clone()?;
    iter.all(|s| s.as_deref() == Some(first.as_str()))
        .then_some(first)
}

fn now_playing_row(s: &State, now: Option<&TrackView>, p: &Palette, scale: f32) -> El {
    let Some(track) = now else {
        // Empty state, as the old app's NowPlayingPanel: a larger muted cover and
        // "nothing playing", no title/artist row and no heart.
        return row()
            .key("now-playing")
            .gap(space::MD)
            .center_y()
            .child(cover(s, None, 48.0, radius::MD, p, scale))
            .child(
                text(t!("player.nothingPlaying").to_string())
                    .font(type_::BODY)
                    .color(p.text_secondary),
            );
    };
    let title = track
        .title
        .clone()
        .unwrap_or_else(|| t!("library.unknown").to_string());
    let artist = track.artist.as_deref().unwrap_or_default().to_string();
    let album = track.album.as_deref().map(|n| crate::AlbumRef {
        key: track.album_key,
        name: n.to_string(),
        album: track.album_ref,
    });
    let title_el = text(title).font(type_::TITLE).color(p.fg).truncate();
    // A local track (the overwhelming default) keeps the plain title text
    // unchanged; only a remote one gains the badge row, so the common case
    // never pays for an extra wrapper.
    let title_row: El = if let Some(host) = &track.remote_source {
        row()
            .key("now-playing-title")
            .gap(space::XXS)
            .center_y()
            .min_w(0.0)
            .child(title_el.grow(1.0))
            .child(remote_badge(track.id, host, p))
    } else {
        title_el
    };
    // Title/artist open the track's album detail page (the old app's TrackInfo
    // navigates to the album on click), only when the track has an album.
    let mut text_col = col()
        .key("now-playing-text")
        .gap(space::XXS)
        .align(Align::Start)
        .grow(1.0)
        .min_w(0.0)
        .child(title_row)
        .child(
            // The artist name links to the artist page; the rest of this column still
            // opens the album (Rune hit-tests the innermost target).
            crate::views::track_row::link_to_artist(
                text(artist.clone())
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .truncate(),
                &artist,
                p,
            ),
        );
    // Signal path: the real decode→output chain (source format, rate, resample,
    // ReplayGain), so the DSD/RG/resample work is visible, what foobar/Audirvana
    // call the "signal path". A tertiary line below the artist; pressing it opens
    // the stage-by-stage panel (`views::signal_path`).
    if let Some(sp) = &s.signal_path {
        text_col = text_col.child(
            text(signal_path_summary(sp))
                .key("signal-path")
                .role("button")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .font(type_::LABEL)
                .color(p.text_secondary)
                .truncate()
                .on_press(crate::toggle_signal_path),
        );
    }
    if album.is_some() {
        let a11y_label = album.as_ref().map_or_default(|r| r.name.clone());
        text_col = text_col
            .role("button")
            .label(a11y_label)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut State| {
                if let Some(a) = &album {
                    crate::navigate_to(st, crate::Route::Album, Some(a.clone()), None, None, None);
                }
            });
    }
    let track_id = track.id;
    row()
        .key("now-playing")
        .gap(space::COZY)
        .center_y()
        .child(
            cover_inline(s, Some(track.id), COVER_SIZE, radius::MD, p, scale)
                .key("np-cover")
                .role("button")
                .label(t!("player.nowPlaying").to_string())
                .cursor(Cursor::Pointer)
                .on_press_tx(|st: &mut State, tx: &mut Tx| {
                    crate::navigate_to(st, crate::Route::NowPlaying, None, None, None, None);
                    // Rest the page queue at the current track: centre the now-playing
                    // row so "Up next" sits just below it and "Previously played" is a
                    // scroll-up, rather than opening buried under a long history band.
                    // The row is an as-yet-unrealized virtual row in the page we are
                    // about to build; `scroll_center_in` mounts and reveals it in that
                    // commit, scoped to the page queue so nothing else is touched.
                    tx.scroll_center_in("np-queue-box", "queue-now-playing");
                }),
        )
        .child(text_col)
        // A heart on the right (old app's `Heart` button): there is no
        // favourites/liked concept in this build, so it isn't a toggle with a
        // filled/liked state; pressing it opens the add/remove-playlist
        // membership manager for the current track (mirrors `transport_button`'s
        // interactive-icon-button shape).
        .child(
            el().key("np-heart")
                .role("button")
                .label(t!("player.addToPlaylist").to_string())
                .focusable(true)
                .padding(space::XXS)
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .hover(p.fg.alpha(fx::HOVER))
                .press(p.fg.alpha(fx::PRESS))
                .on_press(move |st: &mut State| crate::open_add_to_playlist(st, track_id))
                .child(icon(&icons::HEART, 16.0).color(p.text_secondary)),
        )
}

/// The seek slider now fills whatever's left of the row after the two fixed
/// time labels (`.grow(1.0)`, see `views::slider`), rather than a width this
/// row computes by hand, the row's own key is `"seek-row"`, distinct from
/// the slider's `"seek"` key, so `Cx::layout_size("seek")` inside `slider`
/// unambiguously reads the slider's own laid-out width, not this row's.
fn seek_row(s: &State, p: &Palette, cx: &Cx<State>) -> El {
    let duration = s.duration_secs;
    // While scrubbing, the knob and elapsed-time label follow the previewed
    // position (`scrub_secs`); otherwise they track real playback.
    let shown_secs = s.scrub_secs.unwrap_or(s.position_secs);
    let value01 = if duration > 0.0 {
        (shown_secs / duration).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let dragging = s.dragging_slider.as_deref() == Some("seek");
    row()
        .key("seek-row")
        .gap(ROW_GAP)
        .center_y()
        .child(
            text(fmt_dur(shown_secs))
                .font(type_::LABEL.mono())
                .color(p.text_secondary)
                .w(TIME_LABEL_W),
        )
        .child(slider(
            "seek",
            value01,
            dragging,
            cx,
            p,
            // Scrub: preview the dragged position (no seek yet), so the knob and
            // time track the pointer without decoding a seek on every move.
            move |st: &mut State, v: f32| {
                st.scrub_secs = Some(f64::from(v) * duration);
            },
            // Commit on release: seek once to the dropped position, and keep
            // previewing that target (do NOT clear scrub here) until playback
            // actually reaches it, `State::apply`'s `settle_scrub` clears it then,
            // so the knob holds steady instead of flicking to the stale position
            // and back while the seek is in flight.
            move |st: &mut State, v: f32| {
                let target = f64::from(v) * duration;
                st.host.send(Command::Seek { secs: target });
                st.scrub_secs = Some(target);
            },
        ))
        .child(
            text(fmt_dur(s.duration_secs))
                .font(type_::LABEL.mono())
                .color(p.text_secondary)
                .w(TIME_LABEL_W)
                .align(Align::End),
        )
}

fn transport_button(
    key: &str,
    label: String,
    ic: &'static Icon,
    enabled: bool,
    p: &Palette,
    on_press: impl Fn(&mut State) + 'static,
) -> El {
    let base = el()
        .key(key)
        .role("button")
        .label(label)
        .focusable(enabled)
        .size(BTN_SIZE, BTN_SIZE)
        .center()
        .radius(radius::MD)
        .child(icon(ic, 16.0).color(p.text_secondary));
    if enabled {
        base.cursor(Cursor::Pointer)
            .hover(p.fg.alpha(fx::HOVER))
            .press(p.fg.alpha(fx::PRESS))
            .on_press(on_press)
    } else {
        // Disabled with no current track (old app's `disabled:opacity-0.5
        // cursor-not-allowed`): dimmed, no cursor/hover/press, inert.
        base.opacity(fx::DISABLED)
    }
}

fn play_pause_button(s: &State, p: &Palette) -> El {
    let enabled = s.now_playing_id.is_some();
    let ic: &'static Icon = if s.playing {
        &icons::PAUSE
    } else {
        &icons::PLAY
    };
    let base = el()
        .key("play-pause")
        .role("button")
        .label(if s.playing {
            t!("player.pause").to_string()
        } else {
            t!("player.play").to_string()
        })
        .focusable(enabled)
        .size(PLAY_SIZE, PLAY_SIZE)
        .center()
        .radius(radius::LG)
        .fill(p.primary)
        .motion(motion::SNAPPY)
        .child(icon(ic, 18.0).color(p.bg));
    if enabled {
        base.cursor(Cursor::Pointer)
            .hover(p.bg.alpha(fx::HOVER_FILL))
            .press(p.bg.alpha(fx::PRESS_FILL))
            .on_press(|st: &mut State| {
                st.host.send(if st.playing {
                    Command::Pause
                } else {
                    Command::Play
                });
            })
    } else {
        base.opacity(fx::DISABLED)
    }
}

/// Compact icon button (32x32, matching `transport_button`'s size): the old
/// app's shuffle/repeat used text labels ("Shuffle", "Repeat: All") that fit
/// a full-width player but overflow the sidebar's ~248pt content width
/// across five transport buttons, so these render a glyph instead. The
/// descriptive `label`/`role` stay for accessibility regardless.
fn shuffle_button(s: &State, p: &Palette) -> El {
    let enabled = s.now_playing_id.is_some();
    let base = el()
        .key("shuffle")
        .role("switch")
        .label(t!("player.shuffle").to_string())
        .checked(s.shuffle)
        .focusable(enabled)
        .size(BTN_SIZE, BTN_SIZE)
        .center()
        .radius(radius::MD)
        .child(icon(&icons::SHUFFLE, 14.0).color(if s.shuffle {
            p.accent
        } else {
            p.text_secondary
        }));
    if enabled {
        base.cursor(Cursor::Pointer)
            .hover(p.fg.alpha(fx::HOVER))
            .press(p.fg.alpha(fx::PRESS))
            .on_press(|st: &mut State| st.host.send(Command::SetShuffle(!st.shuffle)))
    } else {
        base.opacity(fx::DISABLED)
    }
}

fn repeat_button(s: &State, p: &Palette) -> El {
    let (ic, label, on): (&'static Icon, String, bool) = match s.repeat {
        RepeatMode::Off => (&icons::REPEAT, t!("player.repeat").to_string(), false),
        RepeatMode::All => (&icons::REPEAT, t!("player.repeatAll").to_string(), true),
        RepeatMode::One => (&icons::REPEAT_1, t!("player.repeatOne").to_string(), true),
    };
    let enabled = s.now_playing_id.is_some();
    let base = el()
        .key("repeat")
        .role("button")
        .label(label)
        .focusable(enabled)
        .size(BTN_SIZE, BTN_SIZE)
        .center()
        .radius(radius::MD)
        .child(icon(ic, 14.0).color(if on { p.accent } else { p.text_secondary }));
    if enabled {
        base.cursor(Cursor::Pointer)
            .hover(p.fg.alpha(fx::HOVER))
            .press(p.fg.alpha(fx::PRESS))
            .on_press(|st: &mut State| {
                let next = match st.repeat {
                    RepeatMode::Off => RepeatMode::All,
                    RepeatMode::All => RepeatMode::One,
                    RepeatMode::One => RepeatMode::Off,
                };
                st.host.send(Command::SetRepeat(next));
            })
    } else {
        base.opacity(fx::DISABLED)
    }
}

/// Pressing the lyrics mic: open the full-page synced-lyrics view
/// ([`crate::Route::Lyrics`]), or, when it is already open, step back to the page we
/// came from. The mic is a toggle, mirroring the Settings gear's "selected"
/// affordance. Opening remembers the current location on `nav_history` (via
/// [`crate::navigate_to`]); pressing it again on the lyrics page pops that entry (via
/// [`crate::go_back`]), so we land exactly where we were, or on Home if the mic was
/// the first place we went. Before this, the selected mic re-navigated to Lyrics (a
/// no-op), so there was no way to close the page from its own button.
fn toggle_lyrics(st: &mut State) {
    if st.route == crate::Route::Lyrics {
        crate::go_back(st);
    } else {
        crate::navigate_to(st, crate::Route::Lyrics, None, None, None, None);
    }
}

/// Whether the lyrics mic shows its "selected" accent, mirroring the Settings gear
/// (`sidebar::gear_is_selected`): only where the sidebar shows selection at all
/// (`shows_selection`, i.e. the desktop rail) and only on the lyrics route. The mobile
/// menu is a launcher that highlights nothing, so the mic is NOT selected there even on
/// the lyrics page, matching the gear and the nav items.
fn lyrics_is_selected(shows_selection: bool, route: crate::Route) -> bool {
    shows_selection && route == crate::Route::Lyrics
}

/// The lyrics toggle: a microphone that opens the full-page synced-lyrics view
/// (`Route::Lyrics`) for the now-playing track, pressing it again steps back off the page
/// ([`toggle_lyrics`]). It carries the accent "selected" wash while the lyrics page is
/// open, but only where the sidebar shows selection (the desktop rail); the mobile menu
/// suppresses it ([`lyrics_is_selected`]), exactly like the Settings gear. Disabled with
/// no track, like its transport-row siblings. Same 32pt glyph button shape as
/// `shuffle_button` / `repeat_button`.
fn lyrics_button(s: &State, p: &Palette, shows_selection: bool) -> El {
    let active = lyrics_is_selected(shows_selection, s.route);
    let enabled = s.now_playing_id.is_some();
    let base = el()
        .key("lyrics-toggle")
        .role("button")
        .label(t!("lyrics.title").to_string())
        .focusable(enabled)
        .size(BTN_SIZE, BTN_SIZE)
        .center()
        // Square-ish (rounded), not circular, matching the Settings gear / heart.
        .radius(radius::MD)
        .child(icon(&icons::MIC, 16.0).color(if active { p.primary } else { p.text_secondary }));
    if !enabled {
        base.opacity(fx::DISABLED)
    } else if active {
        // On the lyrics page: the same accent wash the Settings gear shows on
        // /settings. Pressing again steps back off the page (`toggle_lyrics`).
        base.fill(p.accent.alpha(0.2))
            .cursor(Cursor::Pointer)
            .on_press(toggle_lyrics)
    } else {
        base.cursor(Cursor::Pointer)
            .hover(p.fg.alpha(fx::HOVER))
            .press(p.fg.alpha(fx::PRESS))
            .on_press(toggle_lyrics)
    }
}

/// Shuffle/prev/play/next/repeat plus the lyrics toggle in one row. At
/// 32+32+40+32+32+32 = 200pt of buttons plus 5 gaps (`ROW_GAP` = 8pt, 40pt), that
/// is 240pt, still under the sidebar's ~248pt content width.
fn transport_row(s: &State, p: &Palette, shows_selection: bool) -> El {
    // With no current track every control is disabled, as the old app's
    // PlaybackControls (`disabled={!hasCurrentTrack}` on all five).
    let enabled = s.now_playing_id.is_some();
    row()
        .key("transport")
        .gap(ROW_GAP)
        .center()
        .child(shuffle_button(s, p))
        .child(transport_button(
            "prev",
            t!("player.previous").to_string(),
            &icons::SKIP_BACK,
            enabled,
            p,
            State::prev_pressed,
        ))
        .child(play_pause_button(s, p))
        .child(transport_button(
            "next",
            t!("player.next").to_string(),
            &icons::SKIP_FORWARD,
            // Live when there is a real next track, OR a radio to re-enter (we returned from
            // one), OR radio-autoplay is on (Next then starts a continuation). Only dead at the
            // end of a non-repeating queue with radio off and nothing to resume.
            enabled && (s.has_next_track() || s.has_radio_to_resume() || s.radio_autoplay),
            p,
            |st: &mut State| {
                if st.has_next_track() {
                    st.host.send(Command::Next);
                } else if st.has_radio_to_resume() {
                    // We returned from a radio to its album; Next re-enters the SAME radio
                    // (the album<->radio toggle), not a freshly generated, different one.
                    st.resume_radio();
                } else if st.radio_autoplay {
                    // End of the queue with radio on: flow into a radio continuation rather than
                    // sit on a dead no-op that keeps the last track playing.
                    st.start_radio_continuation();
                }
            },
        ))
        .child(repeat_button(s, p))
        .child(lyrics_button(s, p, shows_selection))
}

/// The volume slider likewise fills whatever's left of the row; see
/// `seek_row`'s doc comment for why the row's own key (`"volume-row"`)
/// stays distinct from the slider's (`"volume"`).
fn volume_row(s: &State, p: &Palette, cx: &Cx<State>) -> El {
    let muted = s.muted;
    // While muted the slider and % read 0 (the old app's `displayVolume`); the
    // real level is preserved in the backend and restored on un-mute.
    let display_vol = if muted { 0.0 } else { s.volume };
    let dragging = s.dragging_slider.as_deref() == Some("volume");
    row()
        .key("volume-row")
        .gap(ROW_GAP)
        .center_y()
        // Scrolling anywhere over the whole volume row (icon + slider + %) nudges
        // the volume, a bigger, more forgiving target than the thin slider.
        // Returns true to take the gesture so the sidebar never scrolls under it.
        .on_wheel(|st: &mut State, e: WheelEvent, _tx| {
            let delta = wheel_volume_delta(&e);
            if delta != 0.0 {
                set_volume(st, st.volume + delta);
            }
            true
        })
        .child(
            // The speaker icon is a mute toggle (the old app's VolumeControl); the
            // backend owns the mute state (and the pre-mute level), so the UI just
            // sends `ToggleMute` and reflects `Tick.muted` (#105).
            el().key("volume-mute")
                .role("button")
                .label(
                    if muted {
                        t!("player.unmute")
                    } else {
                        t!("player.mute")
                    }
                    .to_string(),
                )
                .focusable(true)
                .padding(space::XXS)
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .hover(p.fg.alpha(fx::HOVER))
                .press(p.fg.alpha(fx::PRESS))
                .on_press(toggle_mute)
                .child(
                    icon(
                        if muted {
                            &icons::VOLUME_X
                        } else {
                            &icons::VOLUME
                        },
                        16.0,
                    )
                    .color(p.text_secondary),
                ),
        )
        // Volume commits live: scrubbing and the final release both set the
        // volume, so the knob tracks the pointer and the host hears every move.
        .child(slider(
            "volume",
            display_vol,
            dragging,
            cx,
            p,
            set_volume,
            set_volume,
        ))
        .child(
            text(format!("{:.0}", display_vol * 100.0))
                .font(type_::LABEL.mono())
                .color(p.text_secondary)
                .w(VOL_PCT_W)
                .align(Align::End),
        )
}

/// The now-playing panel: cover art + title/artist, the seek bar with
/// current/duration times, a transport row (shuffle, prev, play/pause,
/// next, repeat), and the volume bar. `scale` is the window's device-pixel
/// scale (`Cx::env().scale`), threaded down to `ImageCache::load_mime`.
/// `cx` is threaded down to the seek/volume sliders (`views::slider`) so
/// they can read their own real laid-out width back (`Cx::layout_size`)
/// instead of this panel computing it by hand from a fixed outer width.
/// `shows_selection` gates the lyrics mic's "selected" accent: the desktop rail shows it,
/// the mobile menu does not (mirroring the Settings gear).
pub fn player_panel(
    s: &State,
    p: &Palette,
    cx: &Cx<State>,
    scale: f32,
    shows_selection: bool,
) -> El {
    let now = s.now_playing_id.and_then(|id| s.track(id));
    col()
        .key("player")
        .w_full()
        // No own fill: the sidebar already paints `p.card` behind us. A full-width
        // fill here would overpaint the sidebar's 1 px right border along this
        // band, breaking the divider into "only beside some containers", so we
        // stay transparent and let the one continuous border show through.
        // NowPlayingPanel (old app's `p-4`): the uppercase eyebrow then the
        // cover + title/artist row, `mb-3` apart.
        .child(
            col()
                .key("now-playing-panel")
                .padding(NP_PAD)
                .gap(CTRL_GAP)
                .child(
                    text(t!("player.nowPlaying").to_string())
                        .font(type_::SECTION)
                        .color(p.text_secondary),
                )
                .child(now_playing_row(s, now, p, scale)),
        )
        // Controls block (old app's `px-4 pt-2 pb-4 space-y-3`): seek, transport,
        // volume.
        .child(
            col()
                .key("player-controls")
                .px(CTRL_PAD_X)
                .pt(CTRL_PAD_T)
                .pb(CTRL_PAD_B)
                .gap(CTRL_GAP)
                .child(seek_row(s, p, cx))
                .child(transport_row(s, p, shows_selection))
                .child(volume_row(s, p, cx)),
        )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use rune::{Cx, El, Env, Mods, Runtime, Tx, WheelEvent};
    use soul_player_host::PlayerHandle;

    use super::{
        generated_seed_for_track, group_remote_source, lyrics_is_selected, player_panel,
        toggle_lyrics, wheel_volume_delta,
    };
    use crate::State;
    use crate::config;
    use crate::media::{DisplaySize, MediaCache, MediaRequest};

    #[test]
    fn a_cover_animates_only_when_it_is_the_hovered_one() {
        use std::path::Path;
        let a = Path::new("/covers/a.gif");
        let b = Path::new("/covers/b.gif");
        assert!(super::should_animate_cover(Some(a), a));
        assert!(!super::should_animate_cover(Some(b), a));
        assert!(!super::should_animate_cover(None, a));
    }

    /// A notched mouse wheel steps the researched 5% per notch, up on scroll-up
    /// (dy > 0) and down on scroll-down, regardless of the notch's magnitude.
    #[test]
    fn wheel_notched_steps_five_percent_by_direction() {
        assert_eq!(wheel_volume_delta(&WheelEvent::new(0.0, 10.0)), 0.05); // scroll up -> +5%
        assert_eq!(wheel_volume_delta(&WheelEvent::new(0.0, -10.0)), -0.05); // scroll down -> -5%
        // One step per notch, a bigger line-delta is still one 5% step.
        assert_eq!(wheel_volume_delta(&WheelEvent::new(0.0, 120.0)), 0.05);
    }

    /// Shift is fine control: 1% per notch.
    #[test]
    fn wheel_shift_is_fine_one_percent() {
        let fine = WheelEvent::new(0.0, 10.0).mods(Mods {
            shift: true,
            ..Default::default()
        });
        assert!((wheel_volume_delta(&fine) - 0.01).abs() < 1e-6);
    }

    /// The signal-path line reads the real chain: DSD stays DSD, `a→b kHz` means
    /// a resample (a single rate = sample-rate-exact), and ReplayGain shows when
    /// non-trivial.
    #[test]
    fn signal_path_summary_formats_the_chain() {
        use super::signal_path_summary;
        use soul_player_host::{SignalPath, SourceCodec, SourceFormat};
        // The compact now-playing line shows bit depth, not codec (the codec lives
        // in the expanded Source stage), so a fixed codec here doesn't affect it.
        let sp = |source, decoded_rate, replay_gain_db, device_rate, resampling| SignalPath {
            source,
            codec: SourceCodec::Pcm,
            decoded_rate,
            decoded_bits: 24,
            channels: 2,
            replay_gain_db,
            device_rate,
            resampling,
            output_bits: 24,
            exclusive: false,
            loudness: None,
        };
        // DSD64 on a 44.1k device: native DSD, no resample.
        assert_eq!(
            signal_path_summary(&sp(
                SourceFormat::Dsd { rate_hz: 2_822_400 },
                44_100,
                0.0,
                44_100,
                false
            )),
            "DSD64 · 44.1 kHz"
        );
        // DSD256 resampled to 48k with positive ReplayGain.
        assert_eq!(
            signal_path_summary(&sp(
                SourceFormat::Dsd {
                    rate_hz: 11_289_600
                },
                44_100,
                2.34,
                48_000,
                true
            )),
            "DSD256 · 44.1→48 kHz · RG +2.3 dB"
        );
        // 16-bit/44.1 PCM, matched rate (sample-rate-exact), negative gain.
        assert_eq!(
            signal_path_summary(&sp(
                SourceFormat::Pcm { bits: 16 },
                44_100,
                -3.0,
                44_100,
                false
            )),
            "16-bit · 44.1 kHz · RG -3.0 dB"
        );
        // 24/96 PCM, no gain.
        assert_eq!(
            signal_path_summary(&sp(
                SourceFormat::Pcm { bits: 24 },
                96_000,
                0.0,
                96_000,
                false
            )),
            "24-bit · 96 kHz"
        );
    }

    /// A trackpad's precise deltas move proportionally to travel, but a fling is
    /// capped to one coarse step so it can't lurch the volume 0→100.
    #[test]
    fn wheel_precise_is_proportional_and_capped() {
        let small = WheelEvent::new(0.0, 4.0).precise(true); // scroll up
        assert!((wheel_volume_delta(&small) - 0.02).abs() < 1e-6); // 4 * 0.005
        assert_eq!(
            wheel_volume_delta(&WheelEvent::new(0.0, 400.0).precise(true)),
            0.05 // scroll up, capped to one coarse step
        );
        assert_eq!(
            wheel_volume_delta(&WheelEvent::new(0.0, -400.0).precise(true)),
            -0.05 // scroll down, capped
        );
    }

    /// A zero delta is a no-op (nothing to change).
    #[test]
    fn wheel_zero_delta_is_noop() {
        assert_eq!(wheel_volume_delta(&WheelEvent::new(0.0, 0.0)), 0.0);
    }

    /// Every track sharing one host is a consensus; a local track or a
    /// differing host breaks it; an empty group has no consensus either.
    #[test]
    fn group_remote_source_requires_unanimous_agreement() {
        let h = |s: &str| Some(s.to_string());
        assert_eq!(
            group_remote_source([&h("a"), &h("a"), &h("a")]),
            Some("a".to_string()),
            "all remote, same host -> that host"
        );
        assert_eq!(
            group_remote_source([&h("a")]),
            Some("a".to_string()),
            "a single remote track is trivially unanimous -> that host"
        );
        assert_eq!(
            group_remote_source([&h("a"), &None, &h("a")]),
            None,
            "one local track breaks consensus"
        );
        assert_eq!(
            group_remote_source([&h("a"), &h("b")]),
            None,
            "two different hosts break consensus"
        );
        assert_eq!(
            group_remote_source([&None, &None]),
            None,
            "all local -> no badge"
        );
        assert_eq!(
            group_remote_source(std::iter::empty()),
            None,
            "an empty group has no consensus"
        );
    }

    fn testdata_dir() -> PathBuf {
        // app -> repo-root/testdata
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../testdata")
    }

    /// `MediaCache::image(TrackEmbedded)` resolves and decodes real cover-art bytes end to
    /// end (`PlayerHandle::art` -> the module's off-thread decode -> `ImageCache::rgba`),
    /// independent of whether the track is actually playing: `arted.flac`'s metadata-only
    /// fixture carries embedded art that never starts a Null-sink playback within a short
    /// virtual-clock window, which is why the player-panel snapshots fall back to the
    /// placeholder for it, this test proves the module itself, not the unrelated playback race.
    #[test]
    fn media_decodes_a_known_embedded_cover() {
        let host = PlayerHandle::offline();
        let views = host.open_folder(&testdata_dir()).expect("scan testdata/");
        let id = views
            .iter()
            .find(|v| v.title.as_deref() == Some("Arted Track"))
            .expect("arted.flac view")
            .id;

        let mut media = MediaCache::new();
        media.wire(Arc::new(|| {}));
        media.rebind_library(&host);
        let want = DisplaySize {
            px: 160.0,
            scale: 2.0,
        };
        // Headless: `image` schedules on the pool; `settle_until_warmed` lands the decode in
        // the cache (non-flaky: it waits for THIS request specifically). A real embedded cover
        // resolves via `TrackCover` (embedded-else-external-else-generated internally).
        let req = MediaRequest::TrackCover(id);
        let _ = media.image(req.clone(), want);
        media.settle_until_warmed(
            std::slice::from_ref(&req),
            std::time::Duration::from_secs(10),
        );
        assert!(
            media.warmed_for_test(&req),
            "the embedded cover decode should land"
        );
        let image = media
            .image(req.clone(), want)
            .full
            .expect("known embedded art should resolve through the module");
        image.wait().expect("embedded cover should decode");
        assert!(image.is_ready());
        assert!(image.error().is_none());
        // The worker confirmed this track DOES carry an embedded picture (vs the generated
        // fallback), the signal playlist-cover classification reads non-blocking.
        assert_eq!(
            media.art_present_cached(id),
            Some(true),
            "a real embedded cover records confirmed art-presence for its id"
        );

        // Cached: a second request is a pure memory hit, the same decoded handle.
        let again = media.image(req, want).full.expect("memoized lookup");
        assert_eq!(again.id(), image.id());
    }

    /// An album with no art (no embedded picture, no folder image) gets the generated cover:
    /// every track of it shares one decoded image, it decodes, and it's the album's seed.
    ///
    /// The seed itself is checked against core's `soul_player_host::media::album_seed` (Task 9
    /// moved `generated_seed_for_track` onto it). Core and the app now agree: both pin
    /// `ALGO_VERSION == 2` (the multi-blob look), so `media_session.rs`'s Now Playing art and
    /// `genres.rs`'s cover (still calling the app's `generated_cover` directly) render the same
    /// picture for a given art-less album/artist as this module's `media`-routed tiles do.
    #[test]
    fn art_less_tracks_get_their_albums_generated_cover() {
        use soul_player_host::media::album_seed;
        let dir = std::env::temp_dir().join(format!("soul-gen-cover-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // meta.wav carries tags but no picture; two copies = one art-less album.
        for n in ["a.wav", "b.wav"] {
            std::fs::copy(testdata_dir().join("meta.wav"), dir.join(n)).unwrap();
        }
        let mut s = State::new(PlayerHandle::offline());
        let up = s.host.add_folder(&dir).expect("scan");
        crate::apply_watch(&mut s, up);
        assert_eq!(s.library.len(), 2);
        let (a, b) = (s.library[0].id, s.library[1].id);
        assert!(s.host.art(a).is_none(), "fixture must be art-less");
        let album = s.library[0]
            .album
            .clone()
            .expect("meta.wav has an album tag");

        s.media.wire(Arc::new(|| {}));
        s.media.rebind_library(&s.host);
        let seed = generated_seed_for_track(&s, a).expect("album seed");
        assert_eq!(Some(seed), album_seed(&album));
        assert_eq!(
            generated_seed_for_track(&s, b),
            Some(seed),
            "same album, same cover"
        );
        let want = DisplaySize {
            px: 160.0,
            scale: 2.0,
        };
        let req = MediaRequest::Generated(seed);
        let _ = s.media.image(req.clone(), want);
        s.media.settle_until_warmed(
            std::slice::from_ref(&req),
            std::time::Duration::from_secs(10),
        );
        let image = s.media.image(req.clone(), want).full.expect("generated");
        image.wait().expect("generated cover decodes");
        assert!(image.error().is_none());
        assert_eq!(
            s.media.image(req, want).full.unwrap().id(),
            image.id(),
            "memoized: one decode per album"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn env() -> Env {
        Env {
            system_dark: true,
            scale: 2.0,
        }
    }

    /// Render just the now-playing panel (the same "skip the app shell"
    /// pattern other view tests use), reading the active theme/scale off
    /// `cx` the same way `main.rs`'s own `view` does.
    fn test_view(s: &State, cx: &mut Cx<State>) -> El {
        let p = crate::current_palette(s, cx.system_dark());
        let scale = cx.env().scale;
        player_panel(s, &p, cx, scale, true)
    }

    /// A minimal valid stereo PCM WAV (silence), just enough for the importer
    /// to scan it into one cached track. Mirrors `add_to_playlist.rs`'s own
    /// `tiny_wav`.
    fn tiny_wav() -> Vec<u8> {
        let (rate, frames, channels, bits): (u32, u32, u16, u16) = (48_000, 4_800, 2, 16);
        let block_align = channels * bits / 8;
        let data_len = frames * u32::from(block_align);
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVE");
        v.extend_from_slice(b"fmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&channels.to_le_bytes());
        v.extend_from_slice(&rate.to_le_bytes());
        v.extend_from_slice(&(rate * u32::from(block_align)).to_le_bytes());
        v.extend_from_slice(&block_align.to_le_bytes());
        v.extend_from_slice(&bits.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        v.resize(v.len() + data_len as usize, 0);
        v
    }

    /// A `Runtime<State>` backed by a real scanned temp library holding one
    /// file per `names`, rendering just the now-playing panel. Each call gets
    /// its own temp dir (a process-wide atomic counter alongside the process
    /// id), so two tests in this binary never collide. Caller must hold
    /// `config::use_test_config_dir()` for the duration (`State::new` loads
    /// the on-disk playlist store).
    fn runtime_over_library(names: &[&str]) -> Runtime<State> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "soul_rune_player_heart_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in names {
            std::fs::write(dir.join(name), tiny_wav()).unwrap();
        }
        let host = PlayerHandle::offline();
        host.open_folder(&dir).expect("scan the temp library");
        let s = State::new(host);
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env());
        rt.frame(0.0);
        rt
    }

    /// A `Runtime<State>` over an empty library with nothing playing.
    fn empty_runtime() -> Runtime<State> {
        let s = State::new(PlayerHandle::offline());
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env());
        rt.frame(0.0);
        rt
    }

    /// Whether an element keyed `key` is in the last rendered frame.
    fn has_element(rt: &Runtime<State>, key: &str) -> bool {
        rt.find(key).is_some()
    }

    /// When a track is playing, the now-playing panel renders the heart button
    /// (keyed `np-heart`) that opens the add/remove-playlist membership manager.
    /// The click-through itself is covered in `main.rs` against the full app;
    /// this panel-only test harness does not route pointer events to the panel's
    /// buttons, so here we only assert the heart is present when it should be.
    #[test]
    fn now_playing_heart_renders_when_a_track_is_playing() {
        let _g = config::use_test_config_dir();
        let mut rt = runtime_over_library(&["a.wav"]);
        let tid = rt.state.library[0].id;
        rt.update(move |st: &mut State, _tx: &mut Tx| st.now_playing_id = Some(tid));
        rt.frame(0.0);
        assert!(has_element(&rt, "np-heart"));
    }

    /// With nothing playing, the now-playing panel shows its empty state and
    /// omits the heart entirely (there is no track to add to a playlist).
    #[test]
    fn no_heart_when_nothing_is_playing() {
        let rt = empty_runtime();
        assert!(!has_element(&rt, "np-heart"));
    }

    /// The lyrics mic is a toggle: from another page it opens the full-page lyrics
    /// view (remembering where we were), and pressing it again while on that page
    /// steps back to exactly the page we came from, rather than sitting on Lyrics.
    #[test]
    fn lyrics_mic_opens_then_steps_back_to_origin() {
        let _g = config::use_test_config_dir();
        let mut s = State::new(PlayerHandle::offline());
        s.route = crate::Route::Albums;
        toggle_lyrics(&mut s);
        assert!(
            matches!(s.route, crate::Route::Lyrics),
            "the mic opens the lyrics page"
        );
        toggle_lyrics(&mut s);
        assert!(
            matches!(s.route, crate::Route::Albums),
            "pressing the selected mic returns to the page we came from"
        );
    }

    /// Stepping back off the lyrics page is never a dead end: with nothing on the
    /// nav stack (the mic was the first place we went) it falls back to Home.
    #[test]
    fn lyrics_mic_back_with_no_history_falls_back_to_home() {
        let _g = config::use_test_config_dir();
        let mut s = State::new(PlayerHandle::offline());
        s.route = crate::Route::Lyrics;
        toggle_lyrics(&mut s);
        assert!(
            matches!(s.route, crate::Route::Home),
            "back off Lyrics with an empty nav stack lands on Home, not a dead end"
        );
    }

    /// The lyrics mic shows its "selected" accent only where the sidebar shows selection
    /// (the desktop rail) and only on the lyrics route, mirroring `gear_is_selected`. In
    /// the mobile menu nothing is selected, so the mic is NOT selected there even on the
    /// lyrics page.
    #[test]
    fn lyrics_mic_is_selected_on_the_rail_only() {
        use crate::Route;
        // Desktop rail (shows_selection = true): selected on the lyrics route, not elsewhere.
        assert!(lyrics_is_selected(true, Route::Lyrics));
        assert!(!lyrics_is_selected(true, Route::Home));
        // Mobile menu (shows_selection = false): never selected, even on the lyrics route,
        // just like the Settings gear and the nav items.
        assert!(!lyrics_is_selected(false, Route::Lyrics));
    }
}
