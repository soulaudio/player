//! Sidebar "Up Next" queue, the banded play queue the backend projects (not
//! synthesized from library order). Two bands: the manual queue ("Next in
//! queue", reorderable + removable) and the real upcoming context ("Next from
//! <album>"). Rows are click-to-play-this-row (consuming those above), the
//! manual band drag-reorders and hover-removes, and a Clear empties it. Mirrors
//! the researched Spotify/Apple model; see `crates/soul-player-backend` for the
//! projection and `soul-audio-queue::play_upcoming` for the click semantics.
#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::rc::Rc;

use rune::{
    Align, Cursor, Drag, El, GrowthSpec, Live, Phase, PointerPress, PopupItem, PopupMenu,
    ScrollSpec, Tx, col, el, icon, memo, row, text,
};
use soul_player_host::Command;

use crate::State;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::icons;
use crate::views::player::{QUEUE_COVER, cover_inline};
use crate::views::scrollbar;

thread_local! {
    /// Per-render-thread thumb geometry for the sidebar queue scroll viewport.
    static QUEUE_SCROLL_THUMB: Live<[f32; 4]> = Live::new([0.0; 4]);
    /// A SEPARATE thumb for the Now Playing PAGE queue: it renders at the same time as the sidebar
    /// rail, and the thumb `Live` + the scrollbar's global geom/visibility are keyed per scrollbar,
    /// so sharing one would make scrolling one move the other's scrollbar. See `queue_section`.
    static QUEUE_SCROLL_THUMB_PAGE: Live<[f32; 4]> = Live::new([0.0; 4]);
}

/// Width of the scroll-edge fade that eases rows into the nav above (Rune
/// suggests 16–32 pt).
const FADE_H: f32 = 32.0;
/// Nominal queue-row height (cover + vertical padding): the grip's height, the virtual-list
/// per-row estimate ([`QUEUE_ROW_EST_H`]), and the slot count the drag e2e test drives. The LIVE
/// drag instead uses the row's ACTUAL measured height (from the drag event) so the drop line
/// tracks the pointer 1:1 (see [`drop_index`]). `pub(crate)` for the e2e test.
pub(crate) const QUEUE_ROW_H: f32 = 44.0;

/// The most context ("Up next") rows ever laid out at once. A deep queue (a
/// thousand-track playlist or an all-library shuffle) is bounded to the nearest
/// `CONTEXT_CAP` soonest-to-play rows plus a muted "+N more" summary, so the
/// sidebar's layout cost stays flat however long the real upcoming context is.
/// The manual band isn't capped (it's a small, user-curated list).
pub(crate) const CONTEXT_CAP: usize = 150;

/// The virtual list's per-row height estimate (unvisited rows use it until measured); a queue
/// row is a cover plus padding, like [`QUEUE_ROW_H`].
const QUEUE_ROW_EST_H: f32 = QUEUE_ROW_H;

/// Side of the inline radio badge, matching `views::player::REMOTE_BADGE_PX`'s
/// "small enough to read as a marker next to a title" sizing. A separate
/// constant rather than a shared import: `player`'s is module-private, scoped
/// to its own cloud badge.
const RADIO_BADGE_PX: f32 = 12.0;

#[cfg(test)]
thread_local! {
    /// Counts actual [`context_row`] / [`manual_row`] BUILDS (each `memo` MISS), so a test can
    /// assert the rail's memo holds: a steady playback tick over an unchanged queue reuses every
    /// mounted row and must not advance this. Test-only, so the shipped binary carries no counter.
    static ROW_BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Number of context/manual row builds since the last [`reset_row_builds`]. Test-only probe for
/// the "a steady tick does not rebuild the rows" assertion (the rail's memo holding).
#[cfg(test)]
pub(crate) fn row_builds() -> u64 {
    ROW_BUILDS.with(std::cell::Cell::get)
}

/// Reset the row-build probe (see [`row_builds`]).
#[cfg(test)]
pub(crate) fn reset_row_builds() {
    ROW_BUILDS.with(|c| c.set(0));
}

/// Bump the row-build probe from inside a row's `memo` closure (a cache miss = a real build).
#[inline]
fn note_row_build() {
    #[cfg(test)]
    ROW_BUILDS.with(|c| c.set(c.get() + 1));
}

/// One flattened virtual-row of the rail, in top-to-bottom layout order. The rail is a single
/// `El::virtual_rows` list over this model, so only the rows in (and just around) the scroll
/// viewport are ever built, however deep the context runs; a playback tick reuses the built rows
/// via each row's `memo`. The two band headers, the "+N more" summary and the drag drop-line are
/// rows too, so the whole rail is one window.
#[derive(Clone)]
enum Row {
    /// The "Up next" context-band eyebrow.
    ContextHeader,
    /// The muted "+N more" summary for the context rows beyond [`CONTEXT_CAP`].
    More(usize),
    /// A context ("Next from") row: upcoming slot `k`, playing track `id`.
    Context { id: u32, k: u32 },
    /// The "Next in queue" manual-band eyebrow (carries Clear).
    ManualHeader,
    /// The accent drop-indicator shown at the drag target slot.
    DropLine,
    /// A manual-queue row: backend index `i`, track `id`, upcoming slot `k`, `dragged` while lifted.
    Manual {
        i: usize,
        id: u32,
        k: u32,
        dragged: bool,
    },
    /// The "Recently played" history-band eyebrow (Now Playing page only).
    HistoryHeader,
    /// A recently-played row (newest first): track `id` at natural context
    /// position `pos`; `h` is its 1-based slot (a stable key). Greyed; clicking
    /// rewinds there via `Command::Goto(pos)`. Page-only.
    History { id: u32, pos: u32, h: u32 },
    /// The CURRENT track, as the accent anchor between "Previously played" and the
    /// future bands (the seam of the timeline, and the jump-to-now target). Page-only.
    NowPlaying { id: u32 },
}

/// Build the flattened row model, top to bottom: the context band (its header, an optional
/// "+N more", then the nearest [`CONTEXT_CAP`] upcoming rows furthest-future -> soonest) over the
/// manual band (its header, then the manual rows soonest-at-the-bottom with the drag drop-line at
/// its target). Pure and cheap (a small `Vec` of ids/indices, never any `El`), so it can run each
/// frame; the windowing + per-row `memo` keep the actual build bounded.
fn build_model(s: &State, top_anchored: bool) -> Vec<Row> {
    let manual_len = s.up_next.len();
    let total = s.context_ids.len();
    let shown = total.min(CONTEXT_CAP);
    // Drag state (target / source / dragged) is resolved per-row inside `push_manual_rows`.
    let mut rows = Vec::new();

    if top_anchored {
        // Page (full-page Now Playing): top-down. "Recently played" (the past, greyed and
        // click-to-rewind) sits at the TOP, so scrolling up through the list reads back in time;
        // below it the actionable future bands, the manual band ("Next in queue", plays next) over
        // the context band ("Up next"), each soonest-at-the-top. Page only (the sidebar rail,
        // bottom-anchored, never builds the history band).
        if !s.previously_played.is_empty() {
            rows.push(Row::HistoryHeader);
            // `s.previously_played` is the context tracks BEHIND the current position,
            // OLDEST-played first (projected from position, so it un-greys on rewind). Show
            // in that order so the list reads as a forward timeline down into "Up next".
            // Keyed by natural position (stable, unique per context track).
            //
            // Cap the band at CONTEXT_CAP like the context band: a deep fully-played context
            // would otherwise build an O(previously_played) model every frame. Keep the MOST
            // RECENT entries (the tail, nearest the current track); the older head is dropped
            // (who scrolls 150 played tracks back), bounding the per-frame build.
            let hidden = s.previously_played.len().saturating_sub(CONTEXT_CAP);
            for &(id, pos) in s.previously_played.iter().skip(hidden) {
                rows.push(Row::History { id, pos, h: pos });
            }
        }
        // The current track anchors the seam between past and future (accent, the jump-to-now row).
        if let Some(id) = s.now_playing_id {
            rows.push(Row::NowPlaying { id });
        }
        if s.radio_session {
            // A radio is ONE queue: its generated tracks sit in BOTH the manual band
            // (topped-up) and the context band (batch remainder), so show them under a
            // single "Radio" eyebrow instead of split headers. Play order top-down:
            // the manual band plays first, then the context remainder.
            if manual_len > 0 || total > 0 {
                rows.push(Row::ContextHeader);
                push_manual_rows(&mut rows, s, true);
                push_context_rows(&mut rows, s, manual_len, shown, total, true);
            }
        } else {
            if manual_len > 0 {
                rows.push(Row::ManualHeader);
                push_manual_rows(&mut rows, s, true);
            }
            if total > 0 {
                rows.push(Row::ContextHeader);
                push_context_rows(&mut rows, s, manual_len, shown, total, true);
            }
        }
    } else {
        // Sidebar rail: bottom-up, SOONEST at the bottom (hugging the now-playing
        // panel below). Context band over manual band, each furthest-future first.
        if s.radio_session {
            // One "Radio" band: the context remainder (furthest, top) over the manual
            // top-ups (soonest, bottom), under a single eyebrow, not two headers.
            if manual_len > 0 || total > 0 {
                rows.push(Row::ContextHeader);
                push_context_rows(&mut rows, s, manual_len, shown, total, false);
                push_manual_rows(&mut rows, s, false);
            }
        } else {
            if total > 0 {
                rows.push(Row::ContextHeader);
                push_context_rows(&mut rows, s, manual_len, shown, total, false);
            }
            if manual_len > 0 {
                rows.push(Row::ManualHeader);
                push_manual_rows(&mut rows, s, false);
            }
        }
    }

    rows
}

/// Push the manual ("Next in queue") rows with their drag drop-line. `top_down` is the
/// page layout (soonest at the top, index 0 first); `false` is the sidebar rail (bottom-up,
/// soonest at the bottom, so the rows and the drop-line sides are reversed). Shared by the
/// plain manual band and the unified radio band.
fn push_manual_rows(rows: &mut Vec<Row>, s: &State, top_down: bool) {
    let manual_len = s.up_next.len();
    let target = s.queue_drag.map(|(_, to)| to);
    let from = s.queue_drag.map(|(f, _)| f);
    let dragged = |i: usize| s.queue_drag.is_some_and(|(f, _)| f == i);
    let order: Vec<usize> = if top_down {
        (0..manual_len).collect()
    } else {
        (0..manual_len).rev().collect()
    };
    for i in order {
        // The drop line sits ABOVE the target when the dragged row is travelling toward
        // the list's start and BELOW it when travelling toward the end, so it reaches the
        // very top and bottom. "Start" flips between the layouts (top vs bottom).
        let above = if top_down {
            from.is_some_and(|f| i < f)
        } else {
            from.is_some_and(|f| i > f)
        };
        let below = if top_down {
            from.is_some_and(|f| i > f)
        } else {
            from.is_some_and(|f| i < f)
        };
        if target == Some(i) && above {
            rows.push(Row::DropLine);
        }
        rows.push(Row::Manual {
            i,
            id: s.up_next[i],
            k: (i + 1) as u32,
            dragged: dragged(i),
        });
        if target == Some(i) && below {
            rows.push(Row::DropLine);
        }
    }
}

/// Push the context ("Next from…") rows. `top_down` is the page layout (soonest first,
/// then the "+N more" summary); `false` is the sidebar (furthest-future first, with the
/// "+N more" summary at the top). Shared by the plain context band and the unified radio
/// band; `manual_len` offsets the row keys so manual and context keys never collide.
fn push_context_rows(
    rows: &mut Vec<Row>,
    s: &State,
    manual_len: usize,
    shown: usize,
    total: usize,
    top_down: bool,
) {
    if top_down {
        for (j, &id) in s.context_ids.iter().take(shown).enumerate() {
            rows.push(Row::Context {
                id,
                k: (manual_len + j + 1) as u32,
            });
        }
        if total > CONTEXT_CAP {
            rows.push(Row::More(total - CONTEXT_CAP));
        }
    } else {
        if total > CONTEXT_CAP {
            rows.push(Row::More(total - CONTEXT_CAP));
        }
        for j in (0..shown).rev() {
            rows.push(Row::Context {
                id: s.context_ids[j],
                k: (manual_len + j + 1) as u32,
            });
        }
    }
}

/// The stable key for a model row, matching the `El`'s own key so finders/tests resolve a row by
/// the same key as before virtualization (`queue-context-{k}`, `queue-manual-{i}`, the headers).
fn row_key(row: &Row) -> Cow<'static, str> {
    match row {
        Row::ContextHeader => Cow::Borrowed("queue-next-from"),
        Row::More(_) => Cow::Borrowed("queue-context-more"),
        Row::Context { k, .. } => Cow::Owned(format!("queue-context-{k}")),
        Row::ManualHeader => Cow::Borrowed("queue-next-in-queue"),
        Row::DropLine => Cow::Borrowed("drop-line"),
        Row::Manual { i, .. } => Cow::Owned(format!("queue-manual-{i}")),
        Row::HistoryHeader => Cow::Borrowed("queue-recently-played"),
        Row::History { h, .. } => Cow::Owned(format!("queue-history-{h}")),
        Row::NowPlaying { .. } => Cow::Borrowed("queue-now-playing"),
    }
}

/// A theme token for the row/card `memo` version: the palette is fully determined by the active
/// theme, which a user preference (or a live custom-theme edit) can change WITHOUT the window's
/// environment (`system_dark`) changing, so it must join the version or a reused row would keep
/// stale colours. Hashes ALL 13 palette colours across ALL channels: rows/cards render many tokens
/// (`text_secondary`, `muted`, `format_*`, ...), and an earlier version folded only the red channel
/// of `bg`/`fg`/`accent`, so editing any other token (or only the green/blue of those three) in the
/// theme editor left every memoized row/card painting the old colour until an unrelated bump.
pub(crate) fn theme_token(p: &Palette) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for c in [
        p.bg,
        p.fg,
        p.card,
        p.primary,
        p.accent,
        p.muted,
        p.border,
        p.text_secondary,
        p.online,
        p.warning,
        p.danger,
        p.format_lossless,
        p.format_dsd,
    ] {
        c.r.to_bits().hash(&mut h);
        c.g.to_bits().hash(&mut h);
        c.b.to_bits().hash(&mut h);
        c.a.to_bits().hash(&mut h);
    }
    h.finish()
}

/// Build one model row into its `El`. The two heavy rows (context/manual, each a cover + two
/// shaped texts) are wrapped in `memo` keyed by their stable key and versioned by everything the
/// build reads that can change: the track `id` at that slot, the drag state, the theme, the
/// media `generation` (so a cover that decodes AFTER the row was built still streams in, since a
/// `MediaFrame` is a snapshot), the display `scale` (folded in as `to_bits()`, since `cover()`
/// requests its texture at `DisplaySize { px, scale }` and a row dragged to a different-DPI
/// monitor must re-request at the new tier rather than stay pinned to the old one), and, for
/// each row's radio-set membership (in `State::radio_context`) that gates its badge.
/// A steady tick leaves all of these unchanged, so every mounted row is reused with no rebuild.
fn build_row(
    s: &State,
    row: &Row,
    p: &Palette,
    scale: f32,
    media_gen: u64,
    theme: u64,
    memoize: bool,
) -> El {
    match row {
        // The context band is a plain eyebrow ("Next from X" / "Up next"): no
        // trailing control. The radio-autoplay switch lived here but read as an
        // unexplained mystery button next to the label, so it was removed; the
        // setting lives in Settings -> Radio, and radio also starts from the
        // track menu's "Start radio" and the transport Next at a queue's end.
        Row::ContextHeader => band_header("queue-next-from", context_band_title(s), None, p),
        Row::More(n) => more_row(*n, p),
        Row::Context { id, k } => {
            let (id, k) = (*id, *k);
            // The page queue (which renders in the SAME frame as the sidebar rail)
            // skips memo: the row memo ids are global, so a second memoized instance
            // would collide. Its rows are few + virtualized, so a direct build is cheap.
            if !memoize {
                return context_row(s, p, scale, id, k);
            }
            let pal = *p;
            // The row's radio-set membership rides the memo key alongside its
            // other inputs: without it, a track entering or leaving the generated
            // radio with everything else held fixed (same id/theme/media_gen/
            // scale) would serve the PREVIOUS frame's memoized row (badge or no
            // badge) instead of rebuilding.
            let in_radio = s
                .radio_context
                .as_ref()
                .is_some_and(|set| set.contains(&id));
            memo(
                format!("queue-context-{k}"),
                (id, theme, media_gen, scale.to_bits(), in_radio),
                move || {
                    note_row_build();
                    context_row(s, &pal, scale, id, k)
                },
            )
        }
        Row::ManualHeader => band_header(
            "queue-next-in-queue",
            t!("queue.nextInQueue").to_string(),
            Some(clear_button(p)),
            p,
        )
        // Restore the old `gap MD` separation between the context band above and this band (the
        // flattened stack's uniform `gap XXS` is tighter); harmless when the manual band stands
        // alone, since the flex spacer sits above it.
        .mt(space::SM),
        Row::DropLine => drop_line(p),
        Row::Manual { i, id, k, dragged } => {
            let (i, id, k, dragged) = (*i, *id, *k, *dragged);
            if !memoize {
                return manual_row(s, p, scale, i, id, k, dragged);
            }
            let pal = *p;
            // Membership rides the manual row's memo key too: a topped-up radio
            // track lands here and must gain/lose its badge when it joins/leaves
            // the generated set, even with id/dragged/theme/media_gen/scale fixed.
            let in_radio = s
                .radio_context
                .as_ref()
                .is_some_and(|set| set.contains(&id));
            memo(
                format!("queue-manual-{i}"),
                (id, dragged, theme, media_gen, scale.to_bits(), in_radio),
                move || {
                    note_row_build();
                    manual_row(s, &pal, scale, i, id, k, dragged)
                },
            )
        }
        // History rows only ever appear in the page (top-anchored, non-memoized)
        // model, so they always direct-build, like the other page rows.
        Row::HistoryHeader => band_header(
            "queue-recently-played",
            t!("queue.recentlyPlayed").to_string(),
            None,
            p,
        )
        .mt(space::SM),
        Row::History { id, pos, h } => history_row(s, p, scale, *id, *pos, *h),
        Row::NowPlaying { id } => now_playing_row(s, p, scale, *id),
    }
}

/// Where a dragged row lands: its own index plus one slot per `row_h` of vertical travel, clamped
/// into the band. `row_h` is the dragged row's ACTUAL rendered height (from the drag event), not a
/// nominal constant, so `dy / row_h` is an exact "rows travelled": the drop line tracks the pointer
/// 1:1 at any scale and the error never accumulates over a long drag. Pure, so the handler and its
/// test share one rule.
fn drop_index(from: usize, dy: f32, row_h: f32, len: usize) -> usize {
    if len == 0 || row_h <= 0.0 {
        return 0;
    }
    let steps = (dy / row_h).round() as i64;
    (from as i64 + steps).clamp(0, len as i64 - 1) as usize
}

/// Title + artist, the two-line text block shared by both bands' rows.
fn row_text(s: &State, p: &Palette, id: u32) -> El {
    let (title, artist) = match s.track(id) {
        Some(t) => (
            t.title
                .clone()
                .unwrap_or_else(|| t!("library.unknown").to_string()),
            t.artist.as_deref().unwrap_or_default().to_string(),
        ),
        None => (t!("library.unknown").to_string(), String::new()),
    };
    col()
        .key("qrow-text")
        .gap(space::XXS)
        .grow(1.0)
        .min_w(0.0)
        .child(text(title).font(type_::ITEM).color(p.fg).truncate())
        .child(crate::views::track_row::link_to_artist(
            text(artist.clone())
                .font(type_::CAPTION)
                .color(p.text_secondary.alpha(0.7))
                .truncate(),
            &artist,
            p,
        ))
}

/// The context band's eyebrow text. Names the source the upcoming queue came from, like
/// Spotify's "Next from <playlist>": when the current + upcoming context tracks all share
/// one album it reads "Next from <Album>", else if they all share one artist "Next from
/// <Artist>", else the generic "Up next" (a mixed source, e.g. a playlist, a genre, or the
/// Tracks list). Derived from the live context, so it works from every play entry point with
/// no label plumbed through the many `play_context` callers. Cheap: the context band is
/// capped (`UPCOMING_CONTEXT_CAP`), and the header is not memoized.
fn context_band_title(s: &State) -> String {
    // A radio is presented as ONE queue under a single "Radio" eyebrow: its generated
    // tracks live across both the manual band (topped-up) and the context band (the
    // batch remainder), but the user should see one radio list, not "Next in queue"
    // split from "Next from <seed artist>".
    if s.radio_session {
        return t!("queue.radio").to_string();
    }
    let mut ids: Vec<u32> = Vec::new();
    if let Some(cur) = s.now_playing_id {
        ids.push(cur);
    }
    ids.extend(s.context_ids.iter().copied());
    let tracks: Vec<_> = ids.iter().filter_map(|&id| s.track(id)).collect();
    let Some(first) = tracks.first() else {
        return t!("queue.upNext").to_string();
    };
    let named = |name: &str| t!("queue.nextFrom", name => name).to_string();
    // All one album (by identity) with a real name.
    let album_key = first.album_key;
    if tracks.iter().all(|t| t.album_key == album_key)
        && let Some(name) = first.album.as_deref().filter(|a| !a.is_empty())
    {
        return named(name);
    }
    // Else all one artist.
    if let Some(artist) = first.artist.as_deref().filter(|a| !a.is_empty())
        && tracks.iter().all(|t| t.artist.as_deref() == Some(artist))
    {
        return named(artist);
    }
    t!("queue.upNext").to_string()
}

/// A band's eyebrow label, with an optional trailing control (the manual band
/// carries Clear).
fn band_header(key: &str, label: String, trailing: Option<El>, p: &Palette) -> El {
    let mut r = row()
        .key(key.to_string())
        .w_full()
        .center_y()
        // Match the pane inset (the now-playing panel's `p-4`, the nav's `px-4`)
        // so the eyebrow left-aligns with everything else in the sidebar.
        .px(space::LG)
        .child(
            // `truncate` (ellipsis + shrink-to-0) so a long "Next from <album>"
            // or a longer-locale eyebrow ellipsizes instead of overflowing the
            // rail and squeezing the trailing Clear off.
            text(label)
                .font(type_::SECTION)
                .color(p.text_secondary)
                .grow(1.0)
                .truncate(),
        );
    if let Some(t) = trailing {
        r = r.child(t);
    }
    r
}

/// The thin accent drop-indicator shown at the target slot while dragging.
fn drop_line(p: &Palette) -> El {
    el().key("drop-line")
        .w_full()
        .h(2.0)
        .radius(radius::FULL)
        .fill(p.accent)
}

/// The muted "+N more" summary at the top of a context band longer than
/// [`CONTEXT_CAP`]: the furthest upcoming rows aren't laid out, so the sidebar's
/// cost stays bounded; this line stands in for them. Non-interactive.
fn more_row(n: usize, p: &Palette) -> El {
    row()
        .key("queue-context-more")
        .w_full()
        .center_y()
        .px(space::LG)
        .py(space::XS)
        .child(
            text(t!("queue.andMore", count => n).to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary.alpha(0.7)),
        )
}

/// One manual-queue row: grip (drag-reorder) + cover + title/artist + remove ✕.
/// Clicking the row body plays this row now (consuming those above); right-click
/// opens Play / Remove. `i` is the backend manual-queue index; `k` the 1-based
/// upcoming offset for `PlayUpcoming`.
fn manual_row(s: &State, p: &Palette, scale: f32, i: usize, id: u32, k: u32, dragged: bool) -> El {
    // A visual drag affordance beside the cover. The DRAG handler is on the WHOLE row (`r`
    // below), so you can grab anywhere on the track to reorder it, not just this grip. Hidden
    // until the row is hovered; the row's `pl` insets it from the app's left border.
    let grip = el()
        .key(format!("grip-{i}"))
        // Match the COVER height (not the whole row), so placing the grip inside the body does
        // not stack with the body's vertical padding and inflate the row.
        .size(space::SM, QUEUE_COVER)
        .center()
        .group_opacity(0.0, 1.0)
        .child(icon(&icons::GRIP, 12.0).color(p.text_secondary.alpha(0.6)));

    let remove = el()
        .key(format!("remove-{i}"))
        .role("button")
        .label(t!("queue.remove").to_string())
        .focusable(true)
        .padding(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        // Reveal on hover, alongside the grip.
        .group_opacity(0.0, 1.0)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .child(icon(&icons::X, 14.0).color(p.text_secondary))
        .on_press(move |st: &mut State| st.host.send(Command::RemoveFromQueue(i as u32)));

    // The hover "pill" lives on this inner body (grip + cover + text + remove), not the whole
    // row, so the highlight is an inset rounded pill rather than an odd edge-to-edge bar. The
    // grip is the pill's FIRST child, right beside the cover; the row's `pl` is the left inset
    // before it, so the grip sits just left of the cover (not flush with the app edge) and the
    // cover still lands at the 16 pt pane inset (row `pl` 8 + grip 8), aligned with now-playing.
    // `mut` because a topped-up radio track gets a per-track badge appended below.
    let mut body = row()
        .key(format!("queue-manual-body-{i}"))
        .grow(1.0)
        .min_w(0.0)
        .gap(space::NONE)
        .center_y()
        .py(space::XS)
        .radius(radius::SM)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .child(grip)
        .child(
            cover_inline(s, Some(id), QUEUE_COVER, radius::XS, p, scale)
                .key(format!("qcover-m-{i}")),
        )
        .child(row_text(s, p, id).pl(space::COZY).grow(1.0));
    // A topped-up radio track lands in the MANUAL band, so badge it per-track
    // the same way the context rows are (membership in the generated set).
    if s.radio_context
        .as_ref()
        .is_some_and(|set| set.contains(&id))
    {
        let reason = s.radio_reasons.get(&id).map(String::as_str);
        body = body.child(radio_badge(k, reason, p));
    }
    let body = body.child(remove);

    let row_name = s
        .track(id)
        .and_then(|t| t.title.clone())
        .unwrap_or_else(|| t!("library.unknown").to_string());
    let r = row()
        // Keyed by position `i`, not track id: the same track can sit in the
        // queue more than once, which would collide an id key.
        .key(format!("queue-manual-{i}"))
        .role("button")
        .label(row_name)
        .focusable(true)
        // `pl`/`pr` inset the pill from the pane edges; the grip (inside the body, just before
        // the cover) then sits left of the cover rather than flush with the app's left border.
        // `hover_group` reveals the grip + remove on hover.
        .gap(space::NONE)
        .center_y()
        .pl(space::SM)
        .pr(space::SM)
        .cursor(Cursor::Pointer)
        .hover_group()
        // Drag the WHOLE row to reorder it (not just the grip). Down caches the current index,
        // Move tracks the target (drives the drop line), Up commits via `MoveInQueue`. The list
        // is unchanged until release, so `from` stays valid for the gesture; a press WITHOUT
        // movement is a click, so `on_press` below still plays the row.
        .on_drag(move |st: &mut State, d: &mut Drag, _tx| match d.phase {
            Phase::Down => {
                // The row's own index is the drag origin; a search by track id would find the
                // FIRST copy, so a track queued more than once would move the wrong row.
                st.queue_drag = Some((i, i));
            }
            Phase::Move => {
                if let Some((from, _)) = st.queue_drag {
                    // Index 0 is drawn at the BOTTOM (the list reads bottom-up), so dragging
                    // DOWN moves toward the front of the queue: negate dy.
                    let to = drop_index(from, -d.dy, d.h, st.up_next.len());
                    st.queue_drag = Some((from, to));
                }
            }
            Phase::Up => {
                // Abort on Escape / a cancelled gesture rather than committing the move.
                if let Some((from, to)) = st.queue_drag.take()
                    && from != to
                    && !d.cancelled()
                {
                    st.host.send(Command::MoveInQueue {
                        from: from as u32,
                        to: to as u32,
                    });
                }
            }
        })
        .child(body)
        .on_secondary_press(move |_st: &mut State, press: PointerPress, tx: &mut Tx| {
            tx.popup_menu(
                PopupMenu::new()
                    .item(PopupItem::new("play", t!("player.play").to_string()))
                    .item(PopupItem::new("remove", t!("queue.remove").to_string())),
                press,
                move |st: &mut State, picked, _tx: &mut Tx| match picked {
                    Some("play") => st.host.send(Command::PlayUpcoming(k)),
                    Some("remove") => st.host.send(Command::RemoveFromQueue(i as u32)),
                    _ => {}
                },
            );
        })
        .on_press(move |st: &mut State| st.host.send(Command::PlayUpcoming(k)));
    // The lifted row dims while it's being dragged.
    if dragged { r.opacity(0.4) } else { r }
}

/// The small broadcast-glyph badge marking a row (context OR manual band) whose
/// track belongs to the live generated radio set (`State::radio_context`),
/// mirroring `views::player::remote_badge_for`'s inline-badge shape (role "img",
/// a label for assistive tech, nothing else interactive). `reason` threads the
/// per-track "why it was picked" phrase into a `.help` hover tooltip when known.
/// Keyed by the row's upcoming-slot `k`, not the track id: the same track can
/// appear more than once in a context (see [`context_row`]'s own keying), so an
/// id key would collide; manual and context `k` ranges are disjoint.
fn radio_badge(k: u32, reason: Option<&str>, p: &Palette) -> El {
    let mut badge = el()
        .key(format!("qrow-radio-badge-{k}"))
        .role("img")
        .label(t!("queue.radioBadge").to_string())
        .child(icon(&icons::RADIO, RADIO_BADGE_PX).color(p.text_secondary));
    // The "why this track is in the radio" hover tooltip, when we have a reason.
    if let Some(reason) = reason {
        badge = badge.help(t!("queue.radioBadgeReason", reason => reason).to_string());
    }
    badge
}

/// One context ("Next from") row: cover + title/artist, click to jump there.
/// Not reorderable/removable: it's the source remainder, not a user list.
fn context_row(s: &State, p: &Palette, scale: f32, id: u32, k: u32) -> El {
    // Inset hover pill on the body, matching the manual rows (minus the grip):
    // an 8 pt `pl` for the highlight's left breathing room.
    let mut body = row()
        .key(format!("queue-context-body-{k}"))
        .grow(1.0)
        .min_w(0.0)
        .gap(space::NONE)
        .center_y()
        .pl(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .child(
            cover_inline(s, Some(id), QUEUE_COVER, radius::XS, p, scale)
                .key(format!("qcover-c-{k}")),
        )
        .child(row_text(s, p, id).pl(space::COZY).grow(1.0));
    // A radio badge after the text column, PER TRACK: this row is badged iff its
    // id belongs to the generated radio set, so a radio track shows the badge
    // whether it rode in on the context band or was topped up into the manual
    // band, while a normal album/playlist row never does.
    if s.radio_context
        .as_ref()
        .is_some_and(|set| set.contains(&id))
    {
        let reason = s.radio_reasons.get(&id).map(String::as_str);
        body = body.child(radio_badge(k, reason, p));
    }
    let row_name = s
        .track(id)
        .and_then(|t| t.title.clone())
        .unwrap_or_else(|| t!("library.unknown").to_string());
    row()
        // Keyed by the upcoming-slot position `k`, not the track id: the same
        // track can appear more than once in the context (the same recording in
        // several formats), so an id key would collide. `k` is unique per row.
        .key(format!("queue-context-{k}"))
        .role("button")
        .label(row_name)
        .focusable(true)
        .gap(space::NONE)
        .center_y()
        .pr(space::SM)
        .cursor(Cursor::Pointer)
        // An 8 pt leading spacer mirrors the manual rows' grip gutter, so both
        // bands' covers land at the pane inset (8 gutter + 8 body `pl` = 16),
        // aligned with the now-playing cover. Keyed by `k` (no id collisions).
        .child(el().key(format!("ctx-indent-{k}")).w(space::SM))
        .child(body)
        .on_press(move |st: &mut State| st.host.send(Command::PlayUpcoming(k)))
}

/// One "Recently played" row: cover + title/artist, GREYED (it's in the past),
/// click to rewind straight to it (`Command::Goto(pos)`, its natural context
/// position). Mirrors [`context_row`] minus the forward semantics; `h` is the
/// 1-based history slot (stable key, since a track can recur in the history).
fn history_row(s: &State, p: &Palette, scale: f32, id: u32, pos: u32, h: u32) -> El {
    let body = row()
        .key(format!("queue-history-body-{h}"))
        .grow(1.0)
        .min_w(0.0)
        .gap(space::NONE)
        .center_y()
        .pl(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .child(
            cover_inline(s, Some(id), QUEUE_COVER, radius::XS, p, scale)
                .key(format!("qcover-h-{h}")),
        )
        .child(row_text(s, p, id).pl(space::COZY).grow(1.0));
    let row_name = s
        .track(id)
        .and_then(|t| t.title.clone())
        .unwrap_or_else(|| t!("library.unknown").to_string());
    row()
        .key(format!("queue-history-{h}"))
        .role("button")
        .label(row_name)
        .focusable(true)
        .gap(space::NONE)
        .center_y()
        .pr(space::SM)
        .cursor(Cursor::Pointer)
        // Greyed: this track already played. The whole row dims so the band reads
        // as the past; hover still washes the pill so it's clearly clickable.
        .opacity(fx::DISABLED)
        .child(el().key(format!("hist-indent-{h}")).w(space::SM))
        .child(body)
        .on_press(move |st: &mut State| st.host.send(Command::Goto(pos)))
}

/// The current track as the accent anchor at the seam between "Previously played"
/// (above) and the upcoming bands (below): a full row (cover + title/artist) washed
/// in the accent colour with a play/pause state glyph, so the page queue reads as one
/// continuous past -> NOW -> up-next timeline and gives the page scroll a rest point.
/// Clicking toggles pause/resume (it is already the current track). Page only.
fn now_playing_row(s: &State, p: &Palette, scale: f32, id: u32) -> El {
    let (title, artist) = match s.track(id) {
        Some(t) => (
            t.title
                .clone()
                .unwrap_or_else(|| t!("library.unknown").to_string()),
            t.artist.as_deref().unwrap_or_default().to_string(),
        ),
        None => (t!("library.unknown").to_string(), String::new()),
    };
    // The accent state glyph (pause while playing, play when paused), mirroring the
    // shared track row's now-playing control; it sits on the right like the ✕.
    let glyph = text(if s.playing { "⏸" } else { "▶" })
        .key("queue-now-glyph")
        .font(type_::ITEM)
        .color(p.accent)
        .align(Align::Center)
        .w(20.0);
    // The persistent accent wash marks the current track, as the shared track row's
    // `bg-accent/20`; the title takes the accent colour to match.
    let body = row()
        .key("queue-now-body")
        .grow(1.0)
        .min_w(0.0)
        .gap(space::NONE)
        .center_y()
        .pl(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .fill(p.accent.alpha(0.2))
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .child(cover_inline(s, Some(id), QUEUE_COVER, radius::XS, p, scale).key("qcover-now"))
        .child(
            col()
                .key("qrow-text-now")
                .gap(space::XXS)
                .grow(1.0)
                .min_w(0.0)
                .pl(space::COZY)
                .child(
                    text(title.clone())
                        .font(type_::ITEM)
                        .color(p.accent)
                        .truncate(),
                )
                .child(crate::views::track_row::link_to_artist(
                    text(artist.clone())
                        .font(type_::CAPTION)
                        .color(p.text_secondary.alpha(0.7))
                        .truncate(),
                    &artist,
                    p,
                )),
        )
        .child(glyph);
    row()
        .key("queue-now-playing")
        .role("button")
        .label(format!("{}: {}", t!("player.nowPlaying"), title))
        .focusable(true)
        // Match the other page rows: an 8 pt leading spacer (mirrors the manual rows'
        // grip gutter) so this cover lands at the 16 pt pane inset, aligned with the
        // history/context covers above and below.
        .gap(space::NONE)
        .center_y()
        .pr(space::SM)
        .cursor(Cursor::Pointer)
        .child(el().key("now-indent").w(space::SM))
        .child(body)
        .on_press(move |st: &mut State| st.host.send(Command::TogglePlay))
}

/// Clear the manual queue (sits beside the "Next in queue" eyebrow).
fn clear_button(p: &Palette) -> El {
    el().key("clear-queue")
        .role("button")
        .label(t!("queue.clear").to_string())
        .focusable(true)
        .px(space::SNUG)
        .py(space::XXS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .child(
            text(t!("queue.clear").to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
        .on_press(|st: &mut State| st.host.send(Command::ClearQueue))
}

/// The empty state: nothing queued and nothing upcoming.
fn empty_state(p: &Palette) -> El {
    col()
        .key("queue-empty")
        .grow(1.0)
        .min_h(0.0)
        .center()
        .gap(space::XS)
        .px(space::MD)
        // `w_full` + `wrap` bound the lines to the sidebar width and let a longer
        // locale wrap onto a second line instead of overflowing the rail (it is
        // only ~288 pt wide); centre the wrapped lines to match the empty state.
        .child(
            text(t!("queue.empty").to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .w_full()
                .wrap()
                .align(Align::Center),
        )
        .child(
            text(t!("queue.emptyHint").to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary.alpha(0.6))
                .w_full()
                .wrap()
                .align(Align::Center),
        )
}

/// The sidebar queue: the manual "Next in queue" band over the "Next from
/// <context>" band, both projected from the player, in a scroll viewport between
/// the nav and the now-playing panel. Empty when nothing is queued or upcoming.
/// Rendered in exactly one place at a time: the sidebar rail on every route
/// except Now Playing, and the Now Playing page on that route (the sidebar hides
/// its rail there). Keeping it single-instance avoids colliding row `memo` ids in
/// rune's global memo registry.
///
/// `top_inset` picks the layout: the sidebar rail passes `None` (bottom-up,
/// soonest-at-the-bottom, hugging the now-playing panel beneath it); the Now
/// Playing page passes `Some(inset)` (top-down, soonest-first, the rows resting
/// `inset` pt below the top, no bottom-hugging spacer) so the queue reads like a
/// normal list down the page. The inset lives inside the scroll viewport, so the
/// list still scrolls up to the very top; it only sets the resting position.
pub fn queue_section(s: &State, p: &Palette, scale: f32, top_inset: Option<f32>) -> El {
    let top_anchored = top_inset.is_some();
    // The sidebar rail memoizes its rows; the page queue (rendered in the same
    // frame) skips memo to avoid colliding on the global row memo ids.
    let memoize = !top_anchored;
    // On the page, the "Previously played" band OR the accent now-playing row alone
    // can carry the view when nothing is queued or upcoming (a track playing with an
    // empty queue, or the last track just finished): showing "your queue is empty"
    // while a track plays would contradict itself. The sidebar rail never builds
    // either, so there it still reads empty on the same emptiness.
    let empty = s.up_next.is_empty()
        && s.context_ids.is_empty()
        && (!top_anchored || (s.previously_played.is_empty() && s.now_playing_id.is_none()));
    if empty {
        let queue_box = col()
            .key(if top_anchored {
                "np-queue-box"
            } else {
                "queue"
            })
            .grow(1.0)
            .min_h(0.0);
        // The Now Playing PAGE shows the "nothing queued" copy; the sidebar rail
        // stays blank. Pinned just above the now-playing panel, the "your queue is
        // empty" line was only noise, so the rail now simply reserves the flex space
        // between the nav and the panel below it (no text).
        return if top_anchored {
            queue_box.child(empty_state(p))
        } else {
            queue_box
        };
    }

    // The rail reads BOTTOM-UP into the now-playing panel below it: the very next track sits at
    // the bottom (adjacent to now playing) and later tracks stack upward. The flattened model
    // ([`build_model`]) lays the context band (plays last) ABOVE the manual band (plays first),
    // each furthest-future -> soonest, so the whole rail is one virtualized window.
    let model: Rc<[Row]> = Rc::from(build_model(s, top_anchored));
    let count = model.len();
    let media_gen = s.media.art_generation();
    let theme = theme_token(p);
    let pal = *p;

    // The key closure only needs the model's SHAPE (positions), so it borrows the shared `Rc`;
    // the build closure needs it too.
    let key_model = model.clone();
    let build_model_rc = model;

    // One virtual list over the model: layout builds only the rows in (and just around) the
    // viewport, so a deep context no longer lays out ~150 rows every frame. `virtual_rows_version`
    // keys off the queue's SHAPE (manual length, capped context length, the "+N more" flag and the
    // drag target) so a steady tick skips re-keying every row; a row's own `memo` (in `build_row`)
    // skips rebuilding it.
    let rows = col()
        .key("queue-rows")
        // The band row gap (was each band's `gap XXS`); the extra separation the old `gap MD`
        // between bands gave is restored by the manual header's own top margin in `build_row`.
        .gap(space::XXS)
        .growth(GrowthSpec::default())
        .virtual_rows(
            count,
            QUEUE_ROW_EST_H,
            move |_s: &State, i: usize| row_key(&key_model[i]),
            move |st: &State, i: usize| {
                build_row(
                    st,
                    &build_model_rc[i],
                    &pal,
                    scale,
                    media_gen,
                    theme,
                    memoize,
                )
            },
        )
        .virtual_rows_version((
            s.up_next.len(),
            s.context_ids.len().min(CONTEXT_CAP),
            s.context_ids.len() > CONTEXT_CAP,
            s.queue_drag,
        ));

    // A leading flex-grow spacer INSIDE the scroll pushes a short queue to the BOTTOM of the rail
    // (hugging the now-playing panel) and collapses to zero once the queue overflows, so a deep
    // queue fills the rail and the `stick_bottom` scroll takes over, exactly as the old banded
    // rail did. The virtual growth stack must be the scroll's LAST child (nothing below it), but a
    // sibling ABOVE it is fine, so the spacer sits before it. The scroll keeps `grow(1.0)` so it
    // fills the rail and gives the virtual list a BOUNDED viewport to window against (a size-to-
    // content scroll would collapse onto the mounted window and never overflow).
    // No horizontal padding on the viewport: the band headers (`px LG`) and rows
    // (grip/spacer gutter + `pr LG`) own their own insets so covers line up and
    // the scrollbar (overlaid at the viewport's right edge) sits flush to the edge.
    // The page queue and the sidebar rail render at the SAME time, so their scroll viewport key,
    // scrollbar key and thumb `Live` must be DISTINCT: the thumb `Live` and the scrollbar's global
    // geom/visibility are keyed per scrollbar, so sharing them makes scrolling one move the other's
    // scrollbar (and drag-to-scroll target the wrong list).
    let content_key = if top_anchored {
        "np-queue-content"
    } else {
        "queue-content"
    };
    let bar_key = if top_anchored {
        "np-queue-scrollbar"
    } else {
        "queue-scrollbar"
    };
    let thumb = if top_anchored {
        QUEUE_SCROLL_THUMB_PAGE.with(|t| t.clone())
    } else {
        QUEUE_SCROLL_THUMB.with(|t| t.clone())
    };
    let mut content = col()
        .key(content_key)
        .scroll(ScrollSpec {
            stick_bottom: !top_anchored,
        })
        .scroll_edge_fade(FADE_H)
        .grow(1.0)
        .min_h(0.0)
        .pb(space::SM);
    if top_anchored {
        // Page queue: keep the first visible row where it is when the bands reshuffle around the
        // now-playing seam (playing a row moves tracks between Previously-played / Up-next), so
        // clicking a row doesn't lurch the whole list under the pointer. CSS `overflow-anchor`.
        content = content.scroll_anchor();
    }
    let content = if let Some(inset) = top_inset {
        // Page: rows rest `inset` pt below the top (centred with the cover), read
        // top-down from the first header. No leading spacer (the rail's trick).
        content.pt(inset).child(rows)
    } else {
        // Sidebar rail: a leading flex-grow spacer pushes a short queue to the
        // BOTTOM (hugging the now-playing panel), collapsing once it overflows. Its
        // bottom margin restores the old banded rail's `gap MD` to the first header.
        content
            .pt(space::SM)
            .child(
                el().key("queue-top-spacer")
                    .grow(1.0)
                    .min_h(0.0)
                    .mb(space::MD),
            )
            .child(rows)
    };

    col()
        .key(if top_anchored {
            "np-queue-box"
        } else {
            "queue"
        })
        .grow(1.0)
        .min_h(0.0)
        .child(scrollbar::attach(content, content_key, &thumb, bar_key, p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_index_moves_one_slot_per_row_height_and_clamps() {
        let h = QUEUE_ROW_H;
        // No travel: stays put.
        assert_eq!(drop_index(2, 0.0, h, 5), 2);
        // Down one+ row heights: moves down one/two, clamped to the last index.
        assert_eq!(drop_index(0, h * 1.2, h, 5), 1);
        assert_eq!(drop_index(1, h * 2.0, h, 5), 3);
        assert_eq!(drop_index(3, h * 9.0, h, 5), 4); // clamps to len-1
        // Up: negative travel moves toward the front, clamped at 0.
        assert_eq!(drop_index(3, -h * 2.0, h, 5), 1);
        assert_eq!(drop_index(1, -h * 9.0, h, 5), 0);
        // Travel is in ROW units: the same pixel travel over a TALLER row moves fewer slots.
        assert_eq!(drop_index(0, 60.0, 30.0, 5), 2);
        assert_eq!(drop_index(0, 60.0, 60.0, 5), 1);
        // Degenerate: empty band or a non-positive height both no-op.
        assert_eq!(drop_index(0, 100.0, h, 0), 0);
        assert_eq!(drop_index(0, 100.0, 0.0, 5), 0);
    }

    fn model_keys(s: &State) -> Vec<String> {
        build_model(s, false)
            .iter()
            .map(|r| row_key(r).into_owned())
            .collect()
    }

    /// Row keys for the top-anchored page model (soonest-first, top-down).
    fn page_model_keys(s: &State) -> Vec<String> {
        build_model(s, true)
            .iter()
            .map(|r| row_key(r).into_owned())
            .collect()
    }

    fn queue_state() -> State {
        State::new(soul_player_host::PlayerHandle::offline())
    }

    /// The context band names its source: one album -> "Next from <Album>", one artist
    /// across albums -> "Next from <Artist>", a genuinely mixed source -> generic "Up next".
    /// Derived from the current + upcoming context tracks (ADR: no label plumbed through play).
    #[test]
    fn context_band_title_names_the_source() {
        use crate::perf::generators::atv;
        let _locale = crate::config::use_test_locale("en");
        let mut s = queue_state();

        // A single-album context: current (1) + upcoming (2,3) all on "My Album".
        s.library = vec![
            atv(1, "Artist", "My Album"),
            atv(2, "Artist", "My Album"),
            atv(3, "Artist", "My Album"),
        ];
        s.now_playing_id = Some(1);
        s.context_ids = vec![2, 3];
        assert_eq!(context_band_title(&s), "Next from My Album");

        // Two albums, one artist -> falls back to the shared artist.
        s.library = vec![atv(1, "Artist", "A"), atv(2, "Artist", "B")];
        s.now_playing_id = Some(1);
        s.context_ids = vec![2];
        assert_eq!(context_band_title(&s), "Next from Artist");

        // Mixed artists and albums (e.g. the Tracks list) -> generic.
        s.library = vec![atv(1, "X", "A"), atv(2, "Y", "B")];
        s.now_playing_id = Some(1);
        s.context_ids = vec![2];
        assert_eq!(context_band_title(&s), "Up next");

        // No tracks resolvable -> generic, never a crash.
        s.library = vec![];
        s.now_playing_id = None;
        s.context_ids = vec![];
        assert_eq!(context_band_title(&s), "Up next");
    }

    #[test]
    fn the_model_lays_the_context_band_over_the_manual_band_bottom_up() {
        let mut s = queue_state();
        s.up_next = vec![10, 20]; // manual rows i=0,1
        s.context_ids = vec![30, 40, 50]; // context rows
        // Context k = manual_len(2) + j + 1; rows run furthest-future (top) -> soonest (bottom),
        // then the manual band soonest-at-the-bottom. Keys match the pre-virtualization element
        // keys exactly, so finders still resolve a row the same way.
        assert_eq!(
            model_keys(&s),
            vec![
                "queue-next-from",
                "queue-context-5", // j=2
                "queue-context-4", // j=1
                "queue-context-3", // j=0 (soonest context)
                "queue-next-in-queue",
                "queue-manual-1", // furthest manual (top)
                "queue-manual-0", // soonest manual (bottom, against now playing)
            ]
        );
    }

    #[test]
    fn the_page_model_lays_the_manual_band_over_the_context_band_top_down() {
        let mut s = queue_state();
        s.up_next = vec![10, 20]; // manual rows i=0,1
        s.context_ids = vec![30, 40, 50]; // context rows
        // Page (top-anchored): soonest-first, top-down, the reverse of the rail.
        // The manual band ("Next in queue", plays next) sits ABOVE the context
        // band ("Up next"), each read soonest-at-the-top. `k` (the play-to slot) is
        // unchanged, so a row's click semantics match the rail's.
        assert_eq!(
            page_model_keys(&s),
            vec![
                "queue-next-in-queue",
                "queue-manual-0", // soonest manual (top)
                "queue-manual-1",
                "queue-next-from",
                "queue-context-3", // j=0 (soonest context)
                "queue-context-4", // j=1
                "queue-context-5", // j=2
            ]
        );
    }

    #[test]
    fn the_page_model_puts_previously_played_at_the_top_oldest_first_but_the_rail_never_does() {
        let mut s = queue_state();
        s.now_playing_id = Some(99);
        s.up_next = vec![10];
        s.context_ids = vec![30, 40];
        // `previously_played` is the context behind the cursor, OLDEST-first `(id, natural pos)`. The
        // page puts the "Previously played" band at the TOP in that order (a forward timeline into
        // "Up next"), keyed by natural position, then the accent now-playing row at the seam, then
        // the future bands.
        s.previously_played = vec![(70, 6), (80, 7), (90, 8)];
        assert_eq!(
            page_model_keys(&s),
            vec![
                "queue-recently-played",
                "queue-history-6",   // oldest played (70 @ pos 6)
                "queue-history-7",   // (80 @ pos 7)
                "queue-history-8",   // most-recently played (90 @ pos 8)
                "queue-now-playing", // the current track, the seam between past and future
                "queue-next-in-queue",
                "queue-manual-0",
                "queue-next-from",
                "queue-context-2", // j=0 (soonest context)
                "queue-context-3", // j=1
            ]
        );
        // The sidebar rail (bottom-up) must NOT build the history band nor the now-playing row.
        assert!(
            !model_keys(&s).iter().any(|k| k.starts_with("queue-history")
                || k == "queue-recently-played"
                || k == "queue-now-playing"),
            "history and the now-playing anchor are Now Playing page bands, never the sidebar rail"
        );
    }

    #[test]
    fn the_now_playing_row_anchors_the_page_at_the_seam_and_only_when_a_track_plays() {
        let mut s = queue_state();
        s.up_next = vec![10];
        s.context_ids = vec![30];
        // No current track (stopped, empty library): no seam row, even on the page.
        assert!(
            !page_model_keys(&s).iter().any(|k| k == "queue-now-playing"),
            "no now-playing anchor when nothing is playing"
        );
        // With a current track, exactly one accent anchor sits directly above the first
        // future band (here "Next in queue"), with no history yet.
        s.now_playing_id = Some(99);
        let keys = page_model_keys(&s);
        assert_eq!(
            keys.iter().filter(|k| *k == "queue-now-playing").count(),
            1,
            "exactly one now-playing anchor"
        );
        let now = keys.iter().position(|k| k == "queue-now-playing").unwrap();
        assert_eq!(
            keys[now + 1],
            "queue-next-in-queue",
            "the anchor sits directly above the first future band"
        );
    }

    #[test]
    fn a_drag_target_inserts_a_single_drop_line_before_its_row() {
        let mut s = queue_state();
        s.up_next = vec![10, 20, 30];
        // Dragging row 0 to target index 1: a drop-line sits before the manual row at i=1, and
        // the lifted row (i=0) is marked dragged.
        s.queue_drag = Some((0, 1));
        assert_eq!(
            model_keys(&s),
            vec![
                "queue-next-in-queue",
                "queue-manual-2",
                "drop-line",
                "queue-manual-1",
                "queue-manual-0",
            ]
        );
        let dragged = build_model(&s, false).into_iter().find_map(|r| match r {
            Row::Manual { i, dragged, .. } => Some((i, dragged)),
            _ => None,
        });
        assert_eq!(
            dragged,
            Some((2, false)),
            "the top manual row is not the lifted one"
        );
        assert!(
            build_model(&s, false).iter().any(|r| matches!(
                r,
                Row::Manual {
                    i: 0,
                    dragged: true,
                    ..
                }
            )),
            "the lifted row (i=0) is marked dragged"
        );
    }

    #[test]
    fn a_deep_context_caps_the_model_at_the_window_cap_plus_a_more_row() {
        let mut s = queue_state();
        s.context_ids = vec![7; 1000];
        let model = build_model(&s, false);
        // header + "+N more" + CONTEXT_CAP context rows.
        assert_eq!(model.len(), CONTEXT_CAP + 2);
        assert!(matches!(model[0], Row::ContextHeader));
        assert!(
            matches!(model[1], Row::More(n) if n == 1000 - CONTEXT_CAP),
            "the dropped rows are summarised"
        );
        let context_rows = model
            .iter()
            .filter(|r| matches!(r, Row::Context { .. }))
            .count();
        assert_eq!(context_rows, CONTEXT_CAP);
    }

    #[test]
    fn a_deep_played_history_caps_the_history_band() {
        // A long, fully-played context: `previously_played` carries far more than CONTEXT_CAP
        // entries. The NowPlaying page builds the history band every frame, so an uncapped band
        // is an O(previously_played) model build per frame; cap it like the context band.
        let mut s = queue_state();
        s.previously_played = (0..(CONTEXT_CAP as u32 + 50)).map(|p| (p, p)).collect();
        s.now_playing_id = Some(9_999);
        let model = build_model(&s, true); // page (top-anchored) builds the history band
        let history_rows = model
            .iter()
            .filter(|r| matches!(r, Row::History { .. }))
            .count();
        assert!(
            history_rows <= CONTEXT_CAP,
            "the history band is capped so a deep played-history stays bounded, got {history_rows}",
        );
    }

    /// A live radio collapses the two upcoming bands into ONE "Radio" list: no separate
    /// "Next in queue" header. Its generated tracks live in both the manual band (topped
    /// up) and the context band (batch remainder), but the user sees a single radio queue.
    #[test]
    fn a_live_radio_shows_one_unified_queue_band() {
        let _locale = crate::config::use_test_locale("en");
        let mut s = queue_state();
        s.radio_session = true;
        s.up_next = vec![101, 102]; // topped-up radio tracks (manual band)
        s.context_ids = vec![201, 202]; // batch remainder (context band)

        for keys in [model_keys(&s), page_model_keys(&s)] {
            assert_eq!(
                keys.iter().filter(|k| *k == "queue-next-from").count(),
                1,
                "exactly one radio header"
            );
            assert!(
                !keys.iter().any(|k| k == "queue-next-in-queue"),
                "no separate 'Next in queue' header during a radio"
            );
            let track_rows = keys
                .iter()
                .filter(|k| k.starts_with("queue-manual-") || k.starts_with("queue-context-"))
                .count();
            assert_eq!(
                track_rows, 4,
                "both the manual and context radio tracks show under the one header"
            );
        }
        // The single eyebrow reads "Radio", not "Next in queue" / "Next from X".
        assert_eq!(context_band_title(&s), "Radio");
    }

    /// The radio badge is PER TRACK across BOTH bands: a row is badged iff its id
    /// is in the generated radio set (`State::radio_context`), so a topped-up
    /// radio track in the MANUAL band is badged just like a radio track in the
    /// context band, while foreign rows in either band are not. Renders through
    /// the REAL sidebar rail (`queue_section`) and drives the toggle on a SINGLE
    /// `Runtime`, mirroring `a_landed_cover_rebuilds_the_memoized_rows_then_holds`'s
    /// "same runtime, re-framed, `row_builds()` probe" pattern rather than two
    /// fresh runtimes: a fresh runtime's first frame cold-builds every mounted
    /// row regardless of memo deps, so two separate runtimes would pass even if
    /// the membership input were missing from a row's `memo` key and would NOT
    /// catch a regression there. Toggling through `rt.update` and re-framing
    /// forces a REAL commit, so the memoized rows pick up the new badge state
    /// ONLY because per-track membership rides BOTH the `Row::Context` and
    /// `Row::Manual` memo keys; dropping it from either would leave that band's
    /// row stale and this test failing.
    #[test]
    fn radio_badge_is_per_track_across_context_and_manual_bands() {
        use rune::{Cx, Env, Runtime};

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            let scale = cx.env().scale;
            queue_section(s, &p, scale, None)
        }

        fn badge_keys(rt: &Runtime<State>) -> std::collections::HashSet<String> {
            rt.elements()
                .iter()
                .filter_map(|e| e.key.as_deref())
                .filter(|k| k.starts_with("qrow-radio-badge-"))
                .map(str::to_string)
                .collect()
        }

        let _locale = crate::config::use_test_locale("en");
        use crate::perf::generators::atv;
        let mut s = queue_state();
        // Four tracks; ids 1 and 2 belong to the radio, 3 and 4 do not.
        s.library = vec![
            atv(1, "Radiohead", "OK Computer"),
            atv(2, "Radiohead", "OK Computer"),
            atv(3, "Pixies", "Doolittle"),
            atv(4, "Pixies", "Doolittle"),
        ];
        // A radio track (1) and a foreign track (3) in the context band; a radio
        // track (2) and a foreign track (4) in the manual band.
        s.context_ids = vec![1, 3];
        s.up_next = vec![2, 4];
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (1100.0, 720.0), env);
        rt.frame(0.0);
        rt.frame(1.0); // settle the virtual window
        assert!(
            badge_keys(&rt).is_empty(),
            "no radio set, no badge on any row"
        );

        // Turn the radio on through a real commit so the per-track memo keys are
        // exercised (both bands must rebuild only the rows whose membership flips).
        reset_row_builds();
        rt.update(|s: &mut State, _tx: &mut Tx| {
            s.radio_session = true;
            s.radio_context = Some(std::collections::HashSet::from([1, 2]));
            s.radio_reasons
                .insert(1, "similar to Radiohead".to_string());
            s.radio_reasons
                .insert(2, "similar to Radiohead".to_string());
        });
        rt.frame(2.0);
        assert!(
            row_builds() > 0,
            "entering the radio set rebuilds the memoized rows whose membership changed"
        );
        let keys = badge_keys(&rt);
        // Manual band: i=0 -> id 2 (radio) -> k=1; i=1 -> id 4 -> k=2.
        // Context band: j=0 -> id 1 (radio) -> k=manual_len(2)+0+1=3; j=1 -> id 3 -> k=4.
        assert!(
            keys.contains("qrow-radio-badge-1"),
            "the manual-band radio track is badged"
        );
        assert!(
            keys.contains("qrow-radio-badge-3"),
            "the context-band radio track is badged"
        );
        assert!(
            !keys.contains("qrow-radio-badge-2"),
            "a foreign manual-band track is not badged"
        );
        assert!(
            !keys.contains("qrow-radio-badge-4"),
            "a foreign context-band track is not badged"
        );
        assert_eq!(
            keys.len(),
            2,
            "exactly the two radio-set rows carry a badge"
        );
    }
}
