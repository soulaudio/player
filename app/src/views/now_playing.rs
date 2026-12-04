//! Now Playing page: the current track's large cover art on the left and the
//! live play queue (now playing + up next) on the right. Opened by clicking the
//! now-playing row in the player panel; `navigate_to` back returns the previous
//! page.
//!
//! This is the full-page expansion of the sidebar `NowPlayingPanel`, mirroring
//! the old soul-player's now-playing destination. The cover and the queue are
//! the existing `player::cover` / `queue::queue_section` building blocks, so the
//! page stays in sync with the rest of the app for free.

use rune::{Color, Cx, El, col, el, row, text};

use crate::State;
use crate::media::{CoverPalette, MediaRequest};
use crate::theme::Palette;
use crate::ui::{radius, space, type_};
use crate::views::player::{cover_hero_progressive, cover_no_fade, cover_request};
use crate::views::track_row::detail_is_mobile;

/// The hero cover scales with the content pane so it stays big without crowding
/// the queue: `COVER_FRACTION` of the pane width, clamped to `[COVER_MIN,
/// COVER_MAX]`. A stacked (mobile) pane uses the fixed `COVER_MOBILE`, and
/// `COVER_FALLBACK` covers the first frame before the pane is measured. Component
/// dimensions, not spacing tokens, so they live here (see rune-layout rule 4).
const COVER_FRACTION: f32 = 0.50;
const COVER_MIN: f32 = 300.0;
const COVER_MAX: f32 = 720.0;
const COVER_FALLBACK: f32 = 560.0;
const COVER_MOBILE: f32 = 360.0;

/// The queue column's width bounds (pt): it fills what's left beside the cover
/// after equal side margins, but is capped at `QUEUE_MAX` so rows don't stretch
/// too wide (titles truncate instead), and floored at `QUEUE_MIN`.
const QUEUE_MIN: f32 = 300.0;
const QUEUE_MAX: f32 = 460.0;

/// Estimated height (pt) of the title / artist / album block under the cover,
/// plus its gap to the cover. Used to (a) bound the cover so the whole pair fits
/// the pane height and (b) centre the pair vertically. An estimate is fine: it
/// only sets the resting vertical position.
const COVER_TEXT_H: f32 = 96.0;

/// Decode the hero cover at this device-px floor so enlarging it stays crisp
/// regardless of window DPI (mirrors the full-screen viewer): we request this
/// many device px into the cover box, never below the true scale. A source
/// smaller than this just decodes to its own native size.
/// Max device px for a hero cover with REAL embedded art: the container resolution (`side *
/// scale`), capped so a very large window doesn't ask for a needlessly huge decode. Sharp at every
/// realistic hero size, and an embedded JPEG/PNG decodes to it quickly.
const HERO_ART_MAX_PX: f32 = 1440.0;
/// Device px for a GENERATED (or not-yet-classified) hero cover: the Thumb tier (<=512), which
/// renders fast AND is disk-cached. A generated gradient is smooth (no detail), so it reads
/// identically upscaled to hero size; this deliberately NEVER asks core for a full-resolution
/// generated render, whose per-pixel `libm` maths costs ~500 ns/px (a 512px render is ~116 ms, a
/// 1440px one ~700 ms, benchmarked). 256px renders in ~32 ms and, being a smooth gradient, upscales
/// to the hero indistinguishably from 512 (only the grain softens), so the generated hero resolves
/// ~4x sooner. The store's blur-up still fills in from the already-cached 128 thumb immediately.
const HERO_GEN_PX: f32 = 256.0;

/// Padding around the cover side of the page so the art breathes (this is a
/// focused destination, not a dense list). The queue side deliberately runs to
/// the pane's right edge so its scrollbar sits flush there.
const PAGE_PAD: f32 = 48.0;

/// How much of the cover's dominant colour each backdrop stop carries: the colour is mixed this
/// far FROM the theme background TOWARD the cover colour, so the backdrop reads as a muted,
/// theme-aligned tint (the UI keeps full contrast over it) with the album's hue showing through,
/// rather than a vivid field fighting the theme. The gradient is built from the cover's 3 DOMINANT
/// COLOURS (via `media::cover_palette`), NOT from the cover's shape.
const BACKDROP_TINT: f32 = 0.36;

/// Radial-glow centre (fractions of the pane). Fixed across tracks: only the stop COLOURS differ
/// between tracks, so the gradient springs cleanly; moving the glow per track would read as a jump.
const BACKDROP_BLOB: [f32; 2] = [0.72, 0.28];

/// Opacity of the film-grain overlay on the backdrop (see `media::make_grain`). Deliberately low:
/// fine grain reads as tasteful modern grain only at a small amplitude (~3-5% of range); turning it
/// up is what makes it look like TV static. The blue-noise, bell-shaped amplitude means most pixels
/// are near-invisible and only a few specks carry the texture.
const GRAIN_ALPHA: f32 = 0.16;

/// The Now Playing content page. Wide panes lay the cover and queue side by
/// side; a narrow (mobile) pane stacks the cover over the queue. A theme-aligned
/// grainy gradient from the cover's colours tints the whole page behind the content.
pub fn page(s: &State, p: &Palette, cx: &Cx<State>, scale: f32) -> El {
    // Key is "now-playing-page", NOT "now-playing": the player panel's
    // now-playing row (sidebar) already owns "now-playing", and sharing it would
    // make `detail_is_mobile` read that narrow row's width and always fold.
    let mobile = detail_is_mobile(cx, "now-playing-page");
    let dims = cx.layout_size("now-playing-page");
    let pane_w = dims.map(|[w, _]| w);
    let pane_h = dims.map(|[_, h]| h);
    let side = cover_side(mobile, pane_w, pane_h);
    // Centre the cover vertically, and make the queue a bounded box aligned to it:
    // `top_offset` drops both the cover and the queue's top to the centred line,
    // and `queue_pb` lifts the queue's bottom up to the cover IMAGE's bottom (the
    // title/artist sit below the cover on the left, outside the box). The rows
    // scroll inside that box. Mobile stacks, so the queue just fills below.
    let (top_offset, queue_pb) = if mobile {
        (space::SM, 0.0)
    } else if let Some(h) = pane_h {
        let off = ((h - (side + COVER_TEXT_H)) / 2.0).max(PAGE_PAD);
        (off, (h - off - side).max(PAGE_PAD))
    } else {
        (PAGE_PAD, PAGE_PAD)
    };
    // Queue width: fill what's left after the cover and EQUAL side margins, but
    // capped so the track rows don't stretch too wide (long titles truncate
    // instead). `None` on mobile, where the stacked queue fills the width.
    let queue_w = if mobile {
        None
    } else {
        pane_w.map(|w| (w - side - space::SECTION - 2.0 * PAGE_PAD).clamp(QUEUE_MIN, QUEUE_MAX))
    };
    // The hero cover + backdrop crossfade on a track change, driven by the poll-stepped
    // `np_cover_fade` (0 just switched -> 1 settled). `cover_hero` / `ambient_backdrop` read the
    // `np_cover_shown` / `np_cover_prev` / `np_cover_fade` state directly.
    let hero = cover_hero(s, p, scale, side);
    let queue = queue_panel(s, p, scale, top_offset, queue_pb, queue_w);
    let content = page_content(mobile, hero, queue, top_offset);
    // Ambient grainy gradient behind the content (clipped to the page, anchored to
    // the theme bg for contrast). The content key stays on the inner node so
    // `detail_is_mobile` keeps measuring the pane.
    col()
        .key("np-root")
        .grow(1.0)
        .min_h(0.0)
        .clip_rounded(0.0)
        .child(ambient_backdrop(s, p, pane_w, pane_h, scale))
        .child(content)
}

/// Smoothstep ease-in-out for the crossfade progress `t` (0..1): slow at both ends, so the cover
/// dissolve and backdrop colour morph accelerate in and settle out rather than running linearly.
fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The cover + queue content, laid out for the given width. Keyed
/// "now-playing-page" (the node `detail_is_mobile` measures). `top_offset`
/// vertically centres the cover (its own top padding) to match the queue's first
/// row, so the two columns read as one centred pair.
fn page_content(mobile: bool, hero: El, queue: El, top_offset: f32) -> El {
    if mobile {
        // Stacked: the cover centred over the queue, generous padding around.
        col()
            .key("now-playing-page")
            .grow(1.0)
            .min_h(0.0)
            .padding(PAGE_PAD)
            .gap(space::SECTION)
            .child(row().key("np-hero-row").justify_center().child(hero))
            .child(queue.grow(1.0))
    } else {
        // Side by side, centred as one group so the left and right margins match:
        // the cover column and the (capped-width) queue box sit vertically centred
        // next to each other, `justify_center` splits the leftover width into equal
        // side margins.
        row()
            .key("now-playing-page")
            .grow(1.0)
            .min_h(0.0)
            .justify_center()
            .child(
                row()
                    .key("np-group")
                    .min_h(0.0)
                    .min_w(0.0)
                    .gap(space::SECTION)
                    .child(col().key("np-hero-wrap").pt(top_offset).child(hero))
                    .child(queue),
            )
    }
}

/// An ambient gradient filling the page, built from the shown cover's THREE DOMINANT COLOURS: a
/// vertical gradient plus a soft colour blob. It's the album's palette as an abstract gradient, NOT
/// the cover's shape. On a track change the stop colours are LERPed from the outgoing cover's
/// palette to the new one by the poll-stepped, eased `np_cover_fade` (manual, because rune's colour
/// spring is snapped by the `tx.instant()` every event commits with). A missing palette (not decoded
/// yet) reads as the flat theme wash and lerps into the real colours once it lands.
fn ambient_backdrop(
    s: &State,
    p: &Palette,
    pane_w: Option<f32>,
    pane_h: Option<f32>,
    scale: f32,
) -> El {
    // The cover's palette is keyed by its resolved `cover_request` (the SAME key the hero decodes
    // under), so the backdrop reads the palette the cover already extracted -- an arted track via
    // its shared `AlbumCover`, an art-less track via `Generated` (no placeholder, so no palette),
    // which keeps the flat theme wash, the intended look.
    let pal_of = |id: Option<u32>| id.and_then(|id| s.media.cover_palette(&cover_request(s, id)));
    let pal_cur = pal_of(s.np_cover_shown);
    let pal_prev = pal_of(s.np_cover_prev);
    let e = ease(s.np_cover_fade);
    // Each stop: the theme background mixed `extra` beyond `BACKDROP_TINT` toward the cover colour
    // (anchored to `p.bg` to stay theme-aligned and high-contrast), LERPed prev -> current by `e`.
    let one = |pal: Option<CoverPalette>, i: usize, extra: f32| match pal {
        Some(pal) => p.bg.mix(srgb8(pal[i]), (BACKDROP_TINT + extra).min(0.9)),
        None => p.bg,
    };
    let tint = |i: usize, extra: f32| one(pal_prev, i, extra).mix(one(pal_cur, i, extra), e);
    let radius = pane_w.unwrap_or(1400.0) * 0.9;
    // Size the grain tile to the backdrop's larger DEVICE dimension so it draws ~1:1 and stays a
    // crisp fine grain (stretching a fixed tile is what made it soft and oversized on HiDPI).
    // Theme-adaptive polarity: light specks over a dark backdrop, dark specks over a light one.
    let grain_px = (pane_w.unwrap_or(1400.0).max(pane_h.unwrap_or(900.0)) * scale) as u32;
    let grain = s.media.grain(grain_px, p.bg.luminance() < 0.5);
    el().key("np-backdrop")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .clip_rounded(0.0)
        .fill(p.bg)
        // Vertical gradient (mid tint at the top, darkest at the bottom); its stop colours SPRING
        // between palettes on this stable element.
        .gradient(tint(1, 0.06), tint(0, 0.0))
        // A soft off-centre colour glow (the lightest cover colour, fading to clear) adds depth; its
        // stops spring too.
        .child(
            el().key("np-backdrop-blob")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .radial_gradient(
                    BACKDROP_BLOB,
                    radius,
                    [(0.0, tint(2, 0.16)), (1.0, Color::TRANSPARENT)],
                ),
        )
        // Film grain on top: a device-resolution BLUE-NOISE tile (high-passed white noise, so it's
        // an even fine stipple not clumpy, theme-adaptive polarity), drawn ~1:1 so it stays a fine,
        // crisp grain rather than a stretched, soft one.
        .child(
            el().key("np-grain")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .pixels_fit(&grain, rune::SurfaceFit::Fill) // arch-allow: decorative grain, not cover art
                .opacity(GRAIN_ALPHA),
        )
}

/// A cover-palette sRGB byte triple -> an opaque rune `Color` (linear sRGB). Gamma-2.2 decode is
/// close enough for a backdrop wash.
fn srgb8(c: [u8; 3]) -> Color {
    let d = |v: u8| (f32::from(v) / 255.0).powf(2.2);
    Color {
        r: d(c[0]),
        g: d(c[1]),
        b: d(c[2]),
        a: 1.0,
    }
}

/// The hero cover's side (pt): a fraction of the pane WIDTH, but also bounded by
/// the pane HEIGHT (so the cover + its text + padding always fit vertically and
/// never clip), clamped to `[COVER_MIN, COVER_MAX]`. Fixed on mobile;
/// `COVER_FALLBACK` until the pane is first measured.
fn cover_side(mobile: bool, pane_w: Option<f32>, pane_h: Option<f32>) -> f32 {
    if mobile {
        return COVER_MOBILE;
    }
    let by_w = pane_w.map_or(COVER_FALLBACK, |w| w * COVER_FRACTION);
    let by_h = pane_h.map_or(COVER_MAX, |h| h - COVER_TEXT_H - 2.0 * PAGE_PAD);
    by_w.min(by_h).clamp(COVER_MIN, COVER_MAX)
}

/// The big cover plus the title / artist / album, as a fixed-width column (the
/// cover's `side`) so the text truncates to the cover rather than stretching the
/// layout. The cover decodes at a high device-px floor so it stays sharp.
fn cover_hero(s: &State, p: &Palette, scale: f32, side: f32) -> El {
    // The title/artist/album follow the LIVE current track, not the shown cover: within an album
    // the cover is held (`np_cover_shown` lags so it stays a decoded cache hit and never blinks),
    // while the song text still updates track to track. Across albums they switch together, since
    // the crossfade advances `np_cover_shown` to the current track.
    let track = s.now_playing_id.and_then(|i| s.track(i));

    let title = track
        .and_then(|t| t.title.clone())
        .unwrap_or_else(|| t!("player.nothingPlaying").to_string());
    let mut info = col()
        .key("np-info")
        .gap(space::XXS)
        .child(text(title).font(type_::DISPLAY).color(p.fg).truncate());
    if let Some(artist) = track.and_then(|t| t.artist.as_deref()) {
        info = info.child(
            text(artist)
                .font(type_::ITEM)
                .color(p.text_secondary)
                .truncate(),
        );
    }
    if let Some(album) = track.and_then(|t| t.album.as_deref()) {
        info = info.child(
            text(album)
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .truncate(),
        );
    }

    col()
        .key("np-hero")
        .w(side)
        .gap(space::LG)
        .child(cover_crossfade(s, side, p, scale))
        .child(info)
}

/// The device-px-per-point scale to request for the hero cover of `id`. A REAL cover (an
/// embedded/album request) gets the full container resolution so the hero is sharp; a generated
/// gradient gets only the fast Thumb tier (`HERO_GEN_PX`), since a full-size per-pixel gradient
/// render is slow and pointless (it upscales cleanly). Keyed off `cover_request`, NOT
/// `art_present_cached`: covers now route through `AlbumCover`, for which `land` never records an
/// art-presence entry, so the old presence check left every arted hero stuck on the 256px thumb.
fn hero_decode_scale(s: &State, id: Option<u32>, side: f32, scale: f32) -> f32 {
    let real_art = id.is_some_and(|i| !matches!(cover_request(s, i), MediaRequest::Generated(_)));
    let target = if real_art {
        (side * scale).min(HERO_ART_MAX_PX)
    } else {
        HERO_GEN_PX
    };
    (target / side).max(0.1)
}

/// The hero cover, cross-dissolving on a TRACK change: the new cover is drawn at full opacity
/// UNDERNEATH and the old one fades out ON TOP, so the new is revealed with no dip through the
/// backdrop. Each cover is the shared [`cover`] component (universal progressive load: ThumbHash
/// blur backing + the decoded tier dissolving in, never the bare background), sized by art-presence
/// (`hero_decode_scale`). The track fade is poll-driven (`tick_np_crossfade`) because rune
/// transitions are snapped by the `tx.instant()` each backend event commits with; it HOLDS the old
/// cover until the new one has a tier (`np_cover_ready`), so a track change never flashes dark.
fn cover_crossfade(s: &State, side: f32, p: &Palette, scale: f32) -> El {
    let e = ease(s.np_cover_fade);
    let fading = s.np_cover_fade < 1.0;
    // Report whether the INCOMING cover has something to show, so `tick_np_crossfade` holds the old
    // one on top until it does (never fading out into a not-yet-ready new cover). A generated cover
    // is ready instantly (its synchronous floor); an arted one waits for a decoded tier.
    s.np_cover_ready.set(match s.np_cover_shown {
        Some(id) => {
            let req = cover_request(s, id);
            matches!(req, MediaRequest::Generated(_)) || s.media.has_any_tier(&req)
        }
        None => true,
    });
    let mut r#box = el().key("np-cover-box").size(side, side);
    // New cover underneath, full while an old cover fades over it; otherwise fade it in. Each is the
    // shared hero cover with its OWN rune fade disabled: the only motion is this poll-driven
    // crossfade, so the new cover is shown opaque and the old fades out on top to reveal it -- the
    // two never partially overlap onto the backdrop (`tick_np_crossfade` also holds the fade until
    // the new cover has something to show, so the old never fades out into a blank new one).
    let cur_opacity = if s.np_cover_prev.is_some() && fading {
        1.0
    } else {
        e
    };
    r#box = r#box.child(
        cover_hero_progressive(
            s,
            s.np_cover_shown,
            side,
            radius::XL,
            p,
            hero_decode_scale(s, s.np_cover_shown, side, scale),
            ease(s.np_sharp),
        )
        .key("np-cover-cur")
        .absolute(0.0, 0.0)
        .opacity(cur_opacity),
    );
    // The outgoing cover (a track change) fades out on top to reveal the new one.
    if fading && s.np_cover_prev.is_some() {
        r#box = r#box.child(
            cover_no_fade(
                s,
                s.np_cover_prev,
                side,
                radius::XL,
                p,
                hero_decode_scale(s, s.np_cover_prev, side, scale),
            )
            .key("np-cover-prev")
            .absolute(0.0, 0.0)
            .opacity(1.0 - e),
        );
    }
    r#box
}

/// The live play queue: the shared `queue_section` in top-anchored page mode
/// (soonest-first, top-down), the same queue the sidebar rail shows on other
/// routes (the rail hides itself here, so only this instance renders). No header
/// of its own: the section already labels its bands ("Next in queue" / "Up Next").
///
/// The `np-queue` wrapper makes the queue a bounded box aligned to the cover: `pt`
/// drops its top to the cover's top, `pb` lifts its bottom to the cover's bottom,
/// and `width` (`Some` on a wide pane) caps it so rows don't stretch too wide
/// (titles truncate). The rows scroll inside that box (`Some(0.0)` = top-anchored,
/// no extra inset on top of `pt`).
fn queue_panel(s: &State, p: &Palette, scale: f32, pt: f32, pb: f32, width: Option<f32>) -> El {
    // min_w(0) is essential: without it a long untruncated row title latches the
    // column's min-content wide and shoves the rest of the app (even the sidebar)
    // off, rather than truncating.
    let mut col = col().key("np-queue").pt(pt).pb(pb).min_h(0.0).min_w(0.0);
    if let Some(w) = width {
        col = col.w(w);
    }
    col.child(crate::views::queue::queue_section(s, p, scale, Some(0.0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_player_host::{AlbumUidRef, PlayerHandle, TrackView};

    #[test]
    fn arted_hero_requests_full_res_art_less_requests_the_thumb() {
        let mut s = State::new(PlayerHandle::offline());
        s.library = vec![
            TrackView {
                id: 1,
                album: Some(std::sync::Arc::from("A")),
                album_key: 1,
                album_ref: Some(AlbumUidRef {
                    source_uid: 7,
                    album_uid: 1,
                }),
                has_art: true, // -> AlbumCover (real art)
                ..Default::default()
            },
            TrackView {
                id: 2,
                album: Some(std::sync::Arc::from("B")),
                album_key: 2,
                has_art: false, // -> Generated (art-less)
                ..Default::default()
            },
        ];
        let (side, scale) = (400.0_f32, 2.0_f32);
        let arted = hero_decode_scale(&s, Some(1), side, scale);
        let art_less = hero_decode_scale(&s, Some(2), side, scale);
        // The fix: an arted hero asks for the FULL container resolution (AlbumCover records no
        // art-presence, so the old presence check wrongly pinned it to the 256px thumb).
        assert!(
            (arted * side - (side * scale).min(HERO_ART_MAX_PX)).abs() < 1.0,
            "arted hero requests full res, got {}px",
            arted * side
        );
        // Art-less: only the fast Thumb tier (no pointless full-size gradient render).
        assert!(
            (art_less * side - HERO_GEN_PX).abs() < 1.0,
            "art-less hero requests the thumb, got {}px",
            art_less * side
        );
        assert!(
            arted > art_less,
            "arted requests a higher resolution than art-less"
        );
    }
}
