//! Now Playing page: the current track's large cover art on the left and the
//! live play queue (now playing + up next) on the right. Opened by clicking the
//! now-playing row in the player panel; `navigate_to` back returns the previous
//! page.
//!
//! This is the full-page expansion of the sidebar `NowPlayingPanel`, mirroring
//! the old soul-player's now-playing destination. The cover and the queue are
//! the existing `player::cover` / `queue::queue_section` building blocks, so the
//! page stays in sync with the rest of the app for free.

use rune::{Color, Cx, El, Transition, col, el, row, text};

use crate::State;
use crate::media::{CoverPalette, DisplaySize, MediaKey};
use crate::theme::Palette;
use crate::ui::{radius, space, type_};
use crate::views::player::{cover, generated_seed_for_track};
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
const COVER_DECODE_PX: f32 = 1800.0;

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

/// Fixed gradient angle (radians) and radial-glow centre (fractions of the pane). Constant across
/// tracks ON PURPOSE: only the stop COLOURS differ, so the keyed colour layer cross-dissolves
/// cleanly; seeding the angle/blob per track would rotate/shift the gradient and read as a jump.
const BACKDROP_ANGLE: f32 = 2.26;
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
    // Hold the hero cover + backdrop on the current track only once its FULL cover has decoded;
    // until then keep the previous track, so a change crossfades the sharp old cover into the sharp
    // new one (and the backdrop springs between palettes) rather than flashing the low-res thumb or
    // an empty state. `image` here also SCHEDULES the current cover's full decode.
    let now_id = s.now_playing_id;
    let now_key = now_id.map(|id| MediaKey::TrackEmbedded {
        id,
        seed: generated_seed_for_track(s, id),
    });
    let want = DisplaySize {
        px: side,
        scale: (COVER_DECODE_PX / side).max(scale),
    };
    let full_ready = now_key.as_ref().is_some_and(|k| {
        s.media
            .image(k.clone(), &s.host, s.app_handle.clone(), want)
            .full
            .as_ref()
            .is_some_and(|i| i.error().is_none())
    });
    let (display_id, backdrop_pal) = s.media.np_display(now_id, now_key.as_ref(), full_ready);

    let hero = cover_hero(s, p, scale, side, display_id);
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
        .child(ambient_backdrop(
            s,
            p,
            pane_w,
            pane_h,
            scale,
            display_id,
            backdrop_pal,
        ))
        .child(content)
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

/// An ambient gradient filling the page, built from the displayed cover's THREE DOMINANT COLOURS
/// (`pal`, held in step with the hero cover): a multi-stop gradient plus a soft colour blob. It's
/// the album's palette as an abstract gradient, NOT the cover's shape. The COLOUR layer is keyed by
/// the displayed track and carries an opacity transition, so a change cross-dissolves the old
/// colours into the new instead of hard-swapping; a FIXED angle/blob keeps everything but the
/// colours still. `pal` is `None` only before the very first palette lands (a flat theme wash).
fn ambient_backdrop(
    s: &State,
    p: &Palette,
    pane_w: Option<f32>,
    pane_h: Option<f32>,
    scale: f32,
    display_id: Option<u32>,
    pal: Option<CoverPalette>,
) -> El {
    // Each stop: the theme background mixed `extra` beyond `BACKDROP_TINT` toward the cover colour
    // (anchored to `p.bg` to stay theme-aligned and high-contrast). No palette yet -> flat `p.bg`.
    let tint = |i: usize, extra: f32| match pal {
        Some(pal) => p.bg.mix(srgb8(pal[i]), (BACKDROP_TINT + extra).min(0.9)),
        None => p.bg,
    };
    // FIXED angle + blob (not seeded per track) so only the COLOURS differ between tracks.
    let radius = pane_w.unwrap_or(1400.0) * 0.9;
    // The colour layer is KEYED by the displayed track (and whether its palette has landed) and
    // given an opacity transition, so a change CROSSFADES the old colours out while the new fade in
    // (rune transitions are opt-in; a stable key would just hard-swap). The base `p.bg` fill and the
    // grain stay stable underneath/on top, so only the colours cross-dissolve.
    let colours = el()
        .key(format!(
            "np-bg-{}-{}",
            display_id.unwrap_or(0),
            pal.is_some() as u8
        ))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .linear_gradient(
            BACKDROP_ANGLE,
            [
                (0.0, tint(0, 0.0)),
                (0.5, tint(1, 0.05)),
                (1.0, tint(2, 0.0)),
            ],
        )
        // A soft off-centre colour glow (the strongest cover colour, fading to clear) gives the
        // flat gradient some depth without a hard shape.
        .child(
            el().key("np-backdrop-blob")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .radial_gradient(
                    BACKDROP_BLOB,
                    radius,
                    [(0.0, tint(2, 0.14)), (1.0, Color::TRANSPARENT)],
                ),
        )
        .transition(Transition::opacity());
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
        .child(colours)
        // Film grain on top: a device-resolution BLUE-NOISE tile (high-passed white noise, so it's
        // an even fine stipple not clumpy, theme-adaptive polarity), drawn ~1:1 so it stays a fine,
        // crisp grain rather than a stretched, soft one.
        .child(
            el().key("np-grain")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .pixels_fit(&grain, rune::SurfaceFit::Fill)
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
fn cover_hero(s: &State, p: &Palette, scale: f32, side: f32, id: Option<u32>) -> El {
    // `id` is the HELD display track (page's `np_display`): the title/artist switch in step with
    // the cover crossfade so the whole hero changes together, not the text ahead of the art.
    let track = id.and_then(|i| s.track(i));
    // Request COVER_DECODE_PX device px into the `side` box (never below the true
    // DPI), so a big cover is a sharp decode, not the grid thumbnail upscaled.
    let decode_scale = (COVER_DECODE_PX / side).max(scale);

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
        .child(cover_crossfade(s, id, side, p, decode_scale))
        .child(info)
}

/// The hero cover wrapped so a track change CROSSFADES between the two images
/// instead of snapping: the cover is keyed by the track id, positioned absolute in
/// a fixed box, and given an `opacity` transition, so on a key change rune fades the
/// old one out (exit) as the new one fades in (enter), overlapping in place.
/// Transitions are opt-in in rune, so WITHOUT `.transition(..)` a keyed swap is an
/// instant cut, not a crossfade.
fn cover_crossfade(s: &State, id: Option<u32>, side: f32, p: &Palette, decode_scale: f32) -> El {
    el().key("np-cover-box").size(side, side).child(
        cover(s, id, side, radius::XL, p, decode_scale)
            .key(format!("np-cover-{}", id.unwrap_or(0)))
            .absolute(0.0, 0.0)
            .transition(Transition::opacity()),
    )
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
