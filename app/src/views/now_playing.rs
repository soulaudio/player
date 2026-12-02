//! Now Playing page: the current track's large cover art on the left and the
//! live play queue (now playing + up next) on the right. Opened by clicking the
//! now-playing row in the player panel; `navigate_to` back returns the previous
//! page.
//!
//! This is the full-page expansion of the sidebar `NowPlayingPanel`, mirroring
//! the old soul-player's now-playing destination. The cover and the queue are
//! the existing `player::cover` / `queue::queue_section` building blocks, so the
//! page stays in sync with the rest of the app for free.

use rune::{Cx, El, col, row, text};

use crate::State;
use crate::theme::Palette;
use crate::ui::{radius, space, type_};
use crate::views::player::cover;
use crate::views::track_row::detail_is_mobile;

/// The large cover's side (pt) on a desktop-width pane; mobile uses a smaller
/// cap so the stacked queue below still gets room. Component dimensions, not
/// spacing tokens, so they live here (see rune-layout rule 4).
const COVER_DESKTOP: f32 = 460.0;
const COVER_MOBILE: f32 = 300.0;

/// Generous padding around the whole page so the cover and queue breathe (this
/// is a focused destination, not a dense list), and the max width the
/// side-by-side group centres within: past it the group gains side margins
/// instead of stretching the cover to one edge and the queue to the other.
const PAGE_PAD: f32 = 48.0;
/// The queue column caps here so the side-by-side pair stays a centred group on a
/// wide pane instead of the queue stretching all the way to the right edge; the
/// leftover width becomes side margins via `justify_center`.
const QUEUE_MAX: f32 = 420.0;

/// The Now Playing content page. Wide panes lay the cover and queue side by
/// side; a narrow (mobile) pane stacks the cover over the queue.
pub fn page(s: &State, p: &Palette, cx: &Cx<State>, scale: f32) -> El {
    // Key is "now-playing-page", NOT "now-playing": the player panel's
    // now-playing row (sidebar) already owns "now-playing", and sharing it would
    // make `detail_is_mobile` read that narrow row's width and always fold.
    let mobile = detail_is_mobile(cx, "now-playing-page");
    let hero = cover_hero(s, p, scale, mobile);
    let queue = queue_panel(s, p, scale);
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
        // Side by side, centred as one group: the cover keeps its size, the queue
        // grows only to QUEUE_MAX, and `justify_center` splits the leftover pane
        // width into side margins so the pair sits in the middle with room around.
        row()
            .key("now-playing-page")
            .grow(1.0)
            .min_h(0.0)
            .padding(PAGE_PAD)
            .gap(space::SECTION)
            .justify_center()
            .child(hero)
            .child(queue.grow(1.0).max_w(QUEUE_MAX).min_w(0.0))
    }
}

/// The big cover plus the title / artist / album, as a fixed-width column so the
/// text truncates to the cover's width rather than stretching the layout.
fn cover_hero(s: &State, p: &Palette, scale: f32, mobile: bool) -> El {
    let id = s.now_playing_id;
    let track = id.and_then(|i| s.track(i));
    let side = if mobile { COVER_MOBILE } else { COVER_DESKTOP };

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

    let hero = col()
        .key("np-hero")
        .w(side)
        .gap(space::LG)
        .child(cover(s, id, side, radius::XL, p, scale))
        .child(info);
    if mobile {
        hero
    } else {
        // Beside the full-height queue, centre the cover + text vertically so the
        // column sits balanced rather than pinned to the top with dead space below.
        hero.justify_center()
    }
}

/// The live play queue: the shared `queue_section` (`up_next` + `context_ids`),
/// the same queue the sidebar rail shows on other routes (the rail hides itself
/// here, so only this instance renders). No header of its own: the section
/// already labels its bands ("Up Next" / "Next in queue"), so an outer title
/// would just repeat "Up Next". The `np-queue` wrapper carries a unique key (the
/// section's own root key is "queue") and the grow/min sizing that lets the
/// virtualized list fill the column.
fn queue_panel(s: &State, p: &Palette, scale: f32) -> El {
    // No grow / width here: the caller sizes it per layout (a capped, growing
    // column beside the cover on desktop; a full-width block when stacked).
    col()
        .key("np-queue")
        .min_h(0.0)
        .child(crate::views::queue::queue_section(s, p, scale))
}
