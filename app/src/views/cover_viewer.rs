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
use crate::views::player::{cover, cover_from_path};

/// The largest the blown-up cover is drawn, in points; capped below by the window so the
/// cover always fits with a margin. A smaller source only decodes up to this.
const MAX_COVER: f32 = 820.0;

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
    let img = match art {
        HeroArt::Cover { id, .. } => cover(s, Some(*id), size, radius::LG, p, scale),
        HeroArt::Image { path, .. } => cover_from_path(s, path, size, radius::LG, p, scale),
        // `open_cover_viewer` never stores these, but keep the match total.
        HeroArt::Generated { .. } | HeroArt::Icon(_) => return None,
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
