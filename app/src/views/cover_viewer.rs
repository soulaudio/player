//! The full-screen cover viewer: a hero cover (`HeroArt`) blown up over a dim backdrop.
//! Opened by a press on a real album/artist/playlist cover (`crate::open_cover_viewer`; the
//! hover PENCIL opens the editor instead, since rune hit-tests the innermost target).
//! Dismissed by a backdrop click or Escape (`El::modal`). Composited over the shell by
//! `crate::view`.
#![forbid(unsafe_code)]

use rune::{Color, Cx, El, col, el};

use crate::State;
use crate::theme::Palette;
use crate::ui::{radius, space};
use crate::views::detail_page::HeroArt;
use crate::views::player::{cover_from_path_animated, cover_from_path_no_fade, cover_viewer_image};

/// The largest the blown-up cover is drawn, in points; capped below by the window so the
/// cover always fits with a margin. A smaller source only decodes up to this.
const MAX_COVER: f32 = 820.0;

/// The device-pixel resolution the viewer asks the media cache to decode, independent of the
/// fitted display size: the viewer always wants the SHARPEST tier, never the grid's thumbnail
/// blown up. Driving the decode off the display size alone would drop to the Thumb tier on a
/// small window at 1x (<= 512 px), so we force a Full-tier request this large instead (a source
/// smaller than this just decodes to its own native size).
const DECODE_PX: f32 = 1600.0;

/// The full-screen cover overlay, or `None` when the viewer is closed. Only `Cover` / `Image`
/// art ever reaches here (see [`crate::open_cover_viewer`]); generated / icon tiles never
/// open full-screen.
pub(crate) fn overlay(s: &State, p: &Palette, cx: &Cx<State>) -> Option<El> {
    let art = s.cover_viewer.as_ref()?;
    let scale = cx.env().scale;
    // Fit a square to the window (whichever side is smaller), leaving a margin, capped at
    // MAX_COVER so it never balloons past a usable size on a huge window.
    let [ww, wh] = cx.layout_size("overlay-root").unwrap_or([1000.0, 760.0]);
    let size = (ww.min(wh) - 2.0 * space::XL).clamp(160.0, MAX_COVER);
    // `cover` / `cover_from_path` decode at `px * scale` device px, so pass the scale that lands
    // the decode at DECODE_PX (never below the true DPI), while still drawing into the `size` box.
    let decode_scale = (DECODE_PX / size).max(scale);
    let img = match art {
        HeroArt::Cover { id, .. } => cover_viewer_image(s, *id, size, radius::LG, p, decode_scale),
        // An animated GIF cover plays while the viewer is open (opening a cover full-screen is
        // intent to view it). A still cover keeps the no-fade path, so the modal still appears as
        // one unit rather than fading the cover in over the dim backdrop.
        HeroArt::Image { path, .. } => {
            if s.media.path_is_animated(path) {
                cover_from_path_animated(s, path, size, radius::LG, p, decode_scale, true)
            } else {
                cover_from_path_no_fade(s, path, size, radius::LG, p, decode_scale)
            }
        }
        // `open_cover_viewer` never stores these (an avatar / gradient / icon has nothing to show
        // full-screen), but keep the match total.
        HeroArt::Avatar { .. } | HeroArt::Generated { .. } | HeroArt::Icon(_) => return None,
    };
    let panel = el()
        .key("cover-viewer-image")
        .size(size, size)
        .radius(radius::LG)
        .clip_rounded(radius::LG)
        .shadow(8.0, 32.0, Color::BLACK.alpha(0.5))
        .child(img);
    Some(
        col()
            .key("cover-viewer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .center()
            .fill(Color::BLACK.alpha(0.85))
            .instant_changes()
            .child(panel.modal(true, crate::close_cover_viewer)),
    )
}
