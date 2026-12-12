//! The synced-lyrics surface: a scrolling column of the now-playing track's lyric
//! lines, Spotify-style. Big, bold type in a centred max-width column; the current
//! line is full-contrast and the rest dimmed by OPACITY only (no hover background);
//! for synced lyrics the active line auto-centres as playback advances, and every
//! timed line is a click-to-seek target. It renders in two places that share this one
//! component: the full-page view (`Route::Lyrics`, opened by the transport mic) and a
//! section at the bottom of Now Playing.
//!
//! This module is the PURE build plus the shared keys and the active-line math. The
//! auto-centre itself is issued by `state_ops::lyrics_scroll_poll`, which holds the
//! `tx` a view build lacks; it reuses [`active_line`] so the highlight and the scroll
//! always agree on which line is current.

use rune::{
    Align, Cursor, Cx, El, KeyPlatform, ScrollPos, ScrollSource, ScrollSpec, Side, TextStyle, Tx,
    WheelEvent, col, el, icon, row, text, text_input,
};
use soul_player_host::Command;
use soul_player_host::lyrics::{LyricLine, Lyrics};

use crate::State;
use crate::shortcuts::ShortcutAction;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::icons;

/// Scroll-viewport key for the full-page lyrics (`Route::Lyrics`).
pub(crate) const PAGE_SCROLL_KEY: &str = "lyrics-page-scroll";

/// Width of the top/bottom scroll fade easing lines in and out at the edges.
const FADE: f32 = 64.0;
/// Fallback viewport height (pt) before the viewport is first measured.
const VP_H_FALLBACK: f32 = 720.0;
/// Fallback viewport width (pt) before the viewport is first measured.
const VP_W_FALLBACK: f32 = 1000.0;
/// Lyric type scales with the viewport width (big, Spotify-sized), clamped.
const FONT_FACTOR: f32 = 0.037;
const FONT_MIN: f32 = 30.0;
const FONT_MAX: f32 = 52.0;

/// A `type_` token resized to `size` (keeping its weight and family), for the responsive
/// lyric type. A free fn, not an inline `TextStyle { size, ..type_::DISPLAY }` at the call
/// site: rustfmt wraps the struct-update across lines, which hides the `type_::` anchor from
/// the design-token arch test's per-line scan; a fn call keeps it on the `.font(` line.
fn resized(base: TextStyle, size: f32) -> TextStyle {
    TextStyle { size, ..base }
}
/// The text block is a centred column this fraction of the viewport wide, capped, so
/// lines wrap at a comfortable measure. The cap is generous so a big screen gets a
/// wide column (not a narrow ribbon), while a huge ultrawide still stays readable.
const TEXT_WIDTH_FRAC: f32 = 0.82;
const TEXT_WIDTH_MAX: f32 = 1200.0;
/// Line opacities (the active line is always full contrast). Already-played lines are
/// dimmest, about-to-play lines a touch brighter (read-ahead), a hovered line brighter
/// still, and when there is no active line (plain / before the first stamp) all lines
/// sit at a neutral mid.
const PAST_ALPHA: f32 = 0.3;
const FUTURE_ALPHA: f32 = 0.55;
const HOVER_ALPHA: f32 = 0.85;
const PLAIN_ALPHA: f32 = 0.6;

/// The key of lyric line `i`. Shared by both surfaces (only one is ever mounted at a
/// time, so the keys never collide) so `tx.scroll_center_in(scope, line_key(i))`
/// targets whichever surface is on screen.
pub(crate) fn line_key(i: usize) -> String {
    format!("lyric-line-{i}")
}

/// The active line index for the live playhead, applying the LRC `offset` and the user
/// sync nudge. `None` for plain lyrics or before the first timestamp. The one source of
/// truth shared by the view's highlight and the scroll poll's centring.
pub(crate) fn active_line(s: &State, lyrics: &Lyrics) -> Option<usize> {
    if !lyrics.is_synced() {
        return None;
    }
    // The line is active once `pos >= time_ms - offset`, i.e. `time_ms <= pos + offset`
    // (a positive `[offset:+ms]` shows the line that much earlier). `active_index`
    // compares against raw stamps, so fold the LRC offset AND the user sync nudge into
    // the query position. Reads the frame-interpolated playhead so the highlight is not
    // quantised to the 8 Hz tick.
    let query_ms = ((s.playhead_interp * 1000.0) as i64
        + i64::from(lyrics.offset_ms)
        + i64::from(s.lyrics_nudge_ms))
    .max(0) as u32;
    lyrics.active_index(query_ms)
}

/// Seek target (seconds) for a timed line: the audio position at which the line
/// becomes current, undoing the display offset. `None` for an untimed line.
fn line_seek_secs(time_ms: Option<u32>, offset_ms: i32) -> Option<f64> {
    let t = time_ms?;
    Some(((f64::from(t) - f64::from(offset_ms)) / 1000.0).max(0.0))
}

/// The full-page lyrics view (`Route::Lyrics`, the transport mic). The now-playing
/// track's lyrics scroll over the same ambient cover-colour backdrop Now Playing uses,
/// so the two destinations read as one place.
pub fn page(s: &State, p: &Palette, cx: &Cx<State>) -> El {
    let body = if let Some(lyrics) = s.lyrics.current() {
        lyrics_scroll(s, lyrics, p, PAGE_SCROLL_KEY, cx, true)
    } else if s.lyrics.is_loading() {
        status(p, &t!("lyrics.loading"))
    } else if s.now_playing_id.is_some() {
        status(p, &t!("lyrics.none"))
    } else {
        status(p, &t!("player.nothingPlaying"))
    };
    // A plain theme background: no ambient cover-colour gradient/grain on the lyrics
    // page (just the lyrics on the bare surface).
    col()
        .key("lyrics-root")
        .grow(1.0)
        .min_h(0.0)
        .clip_rounded(0.0)
        .fill(p.bg)
        .child(sync_control(s, p))
        .child(body.grow(1.0))
}

/// Dropdown key for the sync popover; doubles as the anchor key on the trigger button.
pub(crate) const SYNC_KEY: &str = "lyrics-sync";
/// Gap between the sync icon and its popover.
const SYNC_GAP: f32 = 6.0;

/// The sync control at the top-right of the lyrics page: a low-opacity clock icon. Its
/// tooltip names the nudge keybinds (read live from the rebindable shortcut table);
/// clicking it opens [`sync_overlay`], a popover with -, value, +, and reset buttons. The
/// icon turns accent while an offset is set.
fn sync_control(s: &State, p: &Palette) -> El {
    let has_offset = s.lyrics_nudge_ms != 0;
    let open = crate::views::dropdown::is_open(s, SYNC_KEY);
    let platform = KeyPlatform::current();
    let earlier = s
        .shortcuts
        .chords(ShortcutAction::LyricsSyncEarlier)
        .first()
        .map_or_default(|c| c.label_on(platform));
    let later = s
        .shortcuts
        .chords(ShortcutAction::LyricsSyncLater)
        .first()
        .map_or_default(|c| c.label_on(platform));
    let tip = format!("{}  ({} / {})", t!("lyrics.sync"), earlier, later);
    let tint = if has_offset || open {
        p.accent
    } else {
        p.text_secondary.alpha(0.4)
    };
    let btn = el()
        .key(SYNC_KEY)
        .role("button")
        .label(t!("lyrics.sync").to_string())
        .focusable(true)
        .size(28.0, 28.0)
        .center()
        .radius(radius::MD)
        .cursor(Cursor::Pointer)
        .help(tip)
        .on_press(|s: &mut State| crate::toggle_dropdown(s, SYNC_KEY))
        .child(icon(&icons::CLOCK, 16.0).color(tint));
    let btn = if open {
        btn.fill(p.fg.alpha(0.08))
    } else {
        btn.hover(p.fg.alpha(fx::HOVER))
            .press(p.fg.alpha(fx::PRESS))
    };
    row()
        .key("lyrics-sync-row")
        .w_full()
        .px(space::XL)
        .pt(space::MD)
        .child(el().key("lyrics-sync-spacer").grow(1.0))
        .child(btn)
}

/// The sync popover, returned as a root overlay (so it escapes the lyrics scroll clip) or
/// `None` when closed. Anchored under the sync icon, light-dismissed by a transparent
/// backdrop. Its three icon buttons share the same clamped `set_lyrics_sync` path as the
/// keybinds, and each tooltip names its binding.
pub(crate) fn sync_overlay(s: &State, p: &Palette) -> Option<El> {
    // Only while the lyrics page is up: the panel anchors to the sync button, which only
    // the lyrics page mounts, so a popover left open across a navigation must not render
    // against a missing anchor.
    if s.route != crate::Route::Lyrics || !crate::views::dropdown::is_open(s, SYNC_KEY) {
        return None;
    }
    let platform = KeyPlatform::current();
    let chord = |a: ShortcutAction| {
        s.shortcuts
            .chords(a)
            .first()
            .map_or_default(|c| c.label_on(platform))
    };
    let panel = col()
        .key("lyrics-sync-panel")
        .anchored_fit(SYNC_KEY, Side::Bottom, Align::End, SYNC_GAP)
        .focus_group()
        .focus_return(SYNC_KEY.to_string())
        .fill(p.card)
        .radius(radius::MD)
        .border_sides([1.0, 1.0, 1.0, 1.0], p.border)
        .padding(space::SM)
        .min_w(0.0)
        // A single row -- later (-) / the value (double-click to type) / earlier (+) /
        // reset. No label: the clock icon that opens it is context enough.
        .child(
            row()
                .key("lyrics-sync-steps")
                .gap(space::SM)
                .center_y()
                .child(step_btn(
                    "lyrics-sync-minus",
                    &icons::MINUS,
                    "settings.kbdLyricsLater",
                    chord(ShortcutAction::LyricsSyncLater),
                    34.0,
                    p,
                    |s: &mut State| {
                        crate::set_lyrics_sync(s, s.lyrics_nudge_ms - crate::LYRICS_SYNC_STEP_MS);
                    },
                ))
                .child(sync_value(s, p))
                .child(step_btn(
                    "lyrics-sync-plus",
                    &icons::PLUS,
                    "settings.kbdLyricsEarlier",
                    chord(ShortcutAction::LyricsSyncEarlier),
                    34.0,
                    p,
                    |s: &mut State| {
                        crate::set_lyrics_sync(s, s.lyrics_nudge_ms + crate::LYRICS_SYNC_STEP_MS);
                    },
                ))
                .child(step_btn(
                    "lyrics-sync-reset",
                    &icons::REFRESH,
                    "settings.kbdLyricsReset",
                    chord(ShortcutAction::LyricsSyncReset),
                    34.0,
                    p,
                    |s: &mut State| crate::set_lyrics_sync(s, 0),
                )),
        );
    Some(
        el().key("lyrics-sync-overlay")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .child(
                el().key("lyrics-sync-backdrop")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .fill(p.card.alpha(0.0))
                    .on_press(crate::close_dropdown)
                    .on_wheel(|s: &mut State, _ev: WheelEvent, _tx| {
                        crate::close_dropdown(s);
                        true
                    })
                    .role("group"),
            )
            .child(panel),
    )
}

/// A square icon button (`size` pt) in the sync popover: a tooltip naming its keybind,
/// and the shared clamped nudge on press.
fn step_btn<F: Fn(&mut State) + 'static>(
    key: &str,
    ic: &'static rune::Icon,
    label_key: &str,
    chord: String,
    size: f32,
    p: &Palette,
    on: F,
) -> El {
    let tip = format!("{}  ({})", t!(label_key), chord);
    el().key(key.to_string())
        .role("button")
        .label(t!(label_key).to_string())
        .focusable(true)
        .size(size, size)
        .center()
        .radius(radius::MD)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .help(tip)
        .on_press(on)
        .child(icon(ic, (size * 0.47).round()).color(p.fg))
}

/// The sync-offset value in the popover: the current offset, DOUBLE-CLICK to type a new
/// one (opens an inline field committed on Enter / blur, parsed as seconds). Rendered as
/// a subtle box so it reads as editable.
fn sync_value(s: &State, p: &Palette) -> El {
    const W: f32 = 76.0;
    if s.lyrics_sync_editing {
        text_input(&s.lyrics_sync_buf, type_::ITEM_STRONG.mono())
            .key("lyrics-sync-value")
            .single_line()
            .align(Align::Center)
            .w(W)
            .px(space::XS)
            .py(space::XXS)
            .radius(radius::SM)
            .fill(p.primary.alpha(0.16))
            .color(p.fg)
            .on_edit(|st: &mut State| &mut st.lyrics_sync_buf)
            .on_submit(|st: &mut State, _tx| crate::commit_lyrics_sync(st))
    } else {
        text(fmt_offset(s.lyrics_nudge_ms))
            .font(type_::ITEM_STRONG.mono())
            .color(p.fg)
            .align(Align::Center)
            .w(W)
            .px(space::XS)
            .py(space::XXS)
            .radius(radius::SM)
            .fill(p.fg.alpha(0.06))
            .key("lyrics-sync-value")
            .role("button")
            .label(t!("lyrics.sync").to_string())
            .focusable(true)
            .cursor(Cursor::Pointer)
            .hover(p.fg.alpha(fx::HOVER))
            .help(t!("lyrics.syncEdit").to_string())
            .on_double_press(|st: &mut State| crate::lyrics_sync_edit_start(st))
    }
}

/// The sync offset as a signed seconds label; a plain `0.0s` at zero (not `+0.0s`).
fn fmt_offset(ms: i32) -> String {
    if ms == 0 {
        "0.0s".to_string()
    } else {
        format!("{:+.1}s", ms as f32 / 1000.0)
    }
}

/// The lyric LINES as a plain, LEFT-aligned column (no inner scroll, no centring
/// spacers), for embedding directly in the Now Playing page's OWN scroll so the whole
/// page scrolls through every line to the end. Each line keeps the shared highlight
/// (active line full-contrast, others dimmed) and click-to-seek. `width` bounds the wrap
/// measure and sizes the (responsive) lyric type. `None` when the track has no lyrics.
pub(crate) fn lines_block(s: &State, p: &Palette, width: f32) -> Option<El> {
    let lyrics = s.lyrics.current()?;
    let active = active_line(s, lyrics);
    let hovered = s.lyrics_hovered;
    let font_px = (width * FONT_FACTOR).clamp(FONT_MIN, FONT_MAX);
    let gap = font_px * 0.42;
    let mut lines = col().key("np-lyrics-lines").w(width).gap(gap);
    for (i, line) in lyrics.lines.iter().enumerate() {
        lines = lines.child(line_el(
            p,
            i,
            line,
            active,
            hovered,
            lyrics.offset_ms,
            font_px,
            gap,
        ));
    }
    Some(lines)
}

/// A centred, muted status line (loading / no lyrics / nothing playing).
fn status(p: &Palette, msg: &str) -> El {
    col()
        .key("lyrics-status")
        .w_full()
        .min_h(0.0)
        .center_y()
        .padding(space::XXL)
        .child(
            row().w_full().justify_center().child(
                text(msg.to_string())
                    .font(type_::HEADING)
                    .color(p.text_secondary.alpha(0.6)),
            ),
        )
}

/// The scrolling lyric column inside its viewport, sized responsively to `vp` (the
/// previous frame's measured viewport `[w, h]`): the type scales with width, the text
/// block is a centred max-width column (symmetric padding), and top/bottom spacers are
/// half the viewport so the first and last line can reach the centre.
fn lyrics_scroll(
    s: &State,
    lyrics: &Lyrics,
    p: &Palette,
    scope: &str,
    cx: &Cx<State>,
    centered: bool,
) -> El {
    let active = active_line(s, lyrics);
    let hovered = s.lyrics_hovered;
    let vp = cx.layout_size(scope);
    let vp_w = vp.map_or(VP_W_FALLBACK, |d| d[0]);
    let vp_h = vp.map_or(VP_H_FALLBACK, |d| d[1]);
    let font_px = (vp_w * FONT_FACTOR).clamp(FONT_MIN, FONT_MAX);
    // A FIXED-width lyric column (so long lines WRAP at this measure instead of running
    // off the right edge), capped and floored, then centred in the viewport by the
    // justify-centre row below. `max(space::XL)` keeps side breathing room when narrow.
    let text_w = (vp_w * TEXT_WIDTH_FRAC)
        .min(TEXT_WIDTH_MAX)
        .min((vp_w - 2.0 * space::XL).max(200.0));
    let gap = font_px * 0.42;
    let spacer = (vp_h * 0.42).max(160.0);
    // The TOP spacer lets the first line reach the viewport centre on the full-page view
    // (`centered`); the embedded Now Playing band wants the lyrics to start near its top
    // instead (no half-screen empty gap above them), so it uses a small fixed pad.
    let top_spacer = if centered { spacer } else { space::XL };
    // Stash the scroll offset that centres the active line (summing the measured heights
    // of the lines above it) for `state_ops::lyrics_scroll_poll` to ease toward. The poll
    // owns the scrolling because backend ticks snap rune's own glide. No active line yet
    // (plain, or before the first stamp) parks at the top.
    let line_h = |j: usize| {
        if lyrics.lines[j].text.trim().is_empty() {
            gap
        } else {
            cx.layout_size(&line_key(j)).map_or(font_px * 1.3, |d| d[1])
        }
    };
    let target = match active {
        Some(ai) => {
            let mut top = top_spacer;
            for j in 0..ai {
                top += line_h(j) + gap;
            }
            (top + line_h(ai) * 0.5 - vp_h * 0.5).max(0.0)
        }
        None => 0.0,
    };
    s.lyrics_target_y.set(target);
    let mut lines = col().key(format!("{scope}-lines")).w(text_w).gap(gap);
    for (i, line) in lyrics.lines.iter().enumerate() {
        lines = lines.child(line_el(
            p,
            i,
            line,
            active,
            hovered,
            lyrics.offset_ms,
            font_px,
            gap,
        ));
    }
    let column = col()
        .key(format!("{scope}-col"))
        .w_full()
        .child(el().key(format!("{scope}-pad-top")).h(top_spacer))
        .child(row().w_full().justify_center().child(lines))
        .child(el().key(format!("{scope}-pad-bot")).h(spacer));
    col()
        .key(scope)
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .scroll_edge_fade(FADE)
        // A manual scroll (wheel, drag, scroll-bar) PAUSES the auto-follow so it stops
        // yanking back to the active line; clicking a lyric line resumes it. We read the
        // scroll SOURCE here (our own `scroll_to_y` is `Programmatic` and ignored; a
        // user's is `Direct`/`Momentum`) and route to state via the app handle, since the
        // callback itself gets no `&mut State`. Also records the offset into
        // `crate::scroll` (keyed by this viewport's own `scope`, matching
        // `PAGE_SCROLL_KEY` for the full-page surface) so navigating away and back
        // restores the scroll position, same as the list viewports.
        .on_scroll_offset({
            let ah = s.app_handle.clone();
            let record_key = scope.to_string();
            move |pos: ScrollPos| {
                crate::scroll::record(&record_key, pos.offset[1]);
                if matches!(pos.source, ScrollSource::Direct | ScrollSource::Momentum)
                    && let Some(ah) = &ah
                {
                    ah.update(|s: &mut State, _tx: &mut Tx| s.lyrics_autoscroll = false);
                }
            }
        })
        .child(column)
}

/// One lyric line, Spotify-style: OPACITY-only states (no hover/press background). The
/// active line is full contrast; already-played lines are dimmest, upcoming lines a bit
/// brighter, a hovered line brighter still. A timed line is a click-to-seek target
/// (pointer cursor the only hover affordance); an untimed line (plain lyrics) is static.
/// Keyed `line_key(i)` so the scroll poll can centre it; `w(text_w)` on the parent makes
/// the `.wrap()` wrap at the column measure.
#[allow(
    clippy::too_many_arguments,
    reason = "a lyric line's style is a flat set of scalars"
)]
fn line_el(
    p: &Palette,
    i: usize,
    line: &LyricLine,
    active: Option<usize>,
    hovered: Option<usize>,
    offset_ms: i32,
    font_px: f32,
    gap: f32,
) -> El {
    // A blank line (a stanza break in the `.lrc`) keeps a gap so the song's rhythm reads.
    let display = line.text.trim();
    if display.is_empty() {
        return el().key(format!("{}-gap", line_key(i))).h(gap);
    }
    let alpha = if active == Some(i) {
        1.0
    } else if hovered == Some(i) {
        HOVER_ALPHA
    } else {
        match active {
            Some(a) if i < a => PAST_ALPHA,
            Some(_) => FUTURE_ALPHA,
            None => PLAIN_ALPHA,
        }
    };
    // `.w_full()` ON THE TEXT (not just the cell) is what bounds it so `.wrap()` wraps
    // at the column measure instead of overflowing right (see `queue::empty`).
    let body = text(display.to_string())
        .font(resized(type_::DISPLAY, font_px).lh(font_px * 1.3))
        .color(p.fg.alpha(alpha))
        .w_full()
        .wrap();
    let mut cell = el()
        .key(line_key(i))
        .w_full()
        .min_w(0.0)
        .child(body)
        // Hover brightens the line (opacity, not a background): track which line the
        // pointer is over so the next render dims the rest relative to it.
        .on_hover_change(move |st: &mut State, hov: bool, _tx: &mut Tx| {
            if hov {
                st.lyrics_hovered = Some(i);
            } else if st.lyrics_hovered == Some(i) {
                st.lyrics_hovered = None;
            }
        });
    if let Some(secs) = line_seek_secs(line.time_ms, offset_ms) {
        cell = cell
            .cursor(rune::Cursor::Pointer)
            .on_press(move |st: &mut State| {
                st.host.send(Command::Seek { secs });
                // Clicking a line resumes auto-follow and re-centres on it.
                st.lyrics_autoscroll = true;
                st.lyrics_scroll_primed = false;
            });
    }
    cell
}
