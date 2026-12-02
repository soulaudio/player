//! Now Playing page: the current track's large cover art on the left and the
//! live play queue (now playing + up next) on the right. Opened by clicking the
//! now-playing row in the player panel; `navigate_to` back returns the previous
//! page.
//!
//! This is the full-page expansion of the sidebar `NowPlayingPanel`, mirroring
//! the old soul-player's now-playing destination. The cover and the queue are
//! the existing `player::cover` / `queue::queue_section` building blocks, so the
//! page stays in sync with the rest of the app for free.

use rune::{Cx, El, col, el, row, text};

use crate::State;
use crate::theme::Palette;
use crate::ui::{radius, space, type_};
use crate::views::player::cover;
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

/// Gaussian blur (pt) and dim for the ambient cover backdrop. The cover is
/// decoded TINY (a handful of px, see `ambient_backdrop`), so only its major
/// colour regions survive; scaled up + lightly blurred that reads as a smooth
/// colour gradient, NOT recognizable (blurred) cover art. The veil keeps it a
/// tint so the foreground stays legible.
const BACKDROP_BLUR: f32 = 40.0;
const BACKDROP_DIM: f32 = 0.55;
/// Device px the ambient backdrop decodes the cover at: tiny on purpose, so the
/// upscale is a colour wash of the art's main regions rather than its detail.
const BACKDROP_SRC_PX: f32 = 14.0;

/// The Now Playing content page. Wide panes lay the cover and queue side by
/// side; a narrow (mobile) pane stacks the cover over the queue. An ambient
/// blurred copy of the cover tints the whole page behind the content.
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
    let hero = cover_hero(s, p, scale, side);
    let queue = queue_panel(s, p, scale, top_offset, queue_pb, queue_w);
    let content = page_content(mobile, hero, queue, top_offset);
    // Ambient cover wash behind the content (clipped to the page, dimmed for
    // legibility). The content key stays on the inner node so `detail_is_mobile`
    // keeps measuring the pane.
    col()
        .key("np-root")
        .grow(1.0)
        .min_h(0.0)
        .clip_rounded(0.0)
        .child(ambient_backdrop(s, p, pane_w))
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

/// A big, heavily-blurred copy of the current cover filling the whole page as an
/// ambient wash, then a near-opaque veil of the theme background so it stays a
/// faint tint and the foreground (cover, text, queue) keeps full contrast. No
/// current track -> no wash (an inert empty node), so an idle page stays flat.
fn ambient_backdrop(s: &State, p: &Palette, pane_w: Option<f32>) -> El {
    let Some(id) = s.now_playing_id else {
        return el().key("np-backdrop-none");
    };
    // Oversize the square cover so it covers the (wider-than-tall) page and the
    // blur bleeds past the edges rather than showing a seam. Decode small (the
    // blur hides detail) regardless of that drawn size, so it stays cheap.
    let size = pane_w.unwrap_or(1200.0).max(900.0) * 1.2;
    let decode_scale = (BACKDROP_SRC_PX / size).max(0.004);
    el().key("np-backdrop")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .clip_rounded(0.0)
        .center()
        .child(cover(s, Some(id), size, 0.0, p, decode_scale).blur(BACKDROP_BLUR))
        .child(
            el().key("np-backdrop-veil")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(p.bg.alpha(BACKDROP_DIM)),
        )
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
    let id = s.now_playing_id;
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
/// instead of snapping: the cover is keyed by the track id and positioned
/// absolute in a fixed box, so on a change rune fades the old one out (exit) as
/// the new one fades in (enter), overlapping in place.
fn cover_crossfade(s: &State, id: Option<u32>, side: f32, p: &Palette, decode_scale: f32) -> El {
    el().key("np-cover-box").size(side, side).child(
        cover(s, id, side, radius::XL, p, decode_scale)
            .key(format!("np-cover-{}", id.unwrap_or(0)))
            .absolute(0.0, 0.0),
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
