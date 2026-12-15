//! Now Playing page: the current track's large cover art with its title, artist,
//! and album (each navigational), plus a "More from this artist" discography strip
//! and the album's "Scans" gallery. Opened by clicking the now-playing row in the
//! player panel; `navigate_to` back returns the previous page.
//!
//! This is the full-page expansion of the sidebar `NowPlayingPanel`. The cover is
//! the shared `player::cover_hero_progressive` building block and the album strip
//! reuses `media_card` + the `artist_discography` selector, so the page stays in
//! sync with the rest of the app for free.

use rune::{Cursor, Cx, El, ScrollSpec, col, el, row, text};
use soul_player_host::TrackView;

use crate::State;
use crate::media::MediaRequest;
use crate::theme::Palette;
use crate::ui::{radius, space, type_};
use crate::views::albums::Album;
use crate::views::detail_page::entity_of_album;
use crate::views::grid;
use crate::views::media_card::{CardSpec, media_card};
use crate::views::player::{
    cover_from_path_animated, cover_hero_progressive, cover_no_fade, cover_request,
};
use crate::views::track_row::detail_is_mobile;

/// The hero cover scales with the content pane so it stays big without filling
/// the whole width: `COVER_FRACTION` of the pane width, clamped to `[COVER_MIN,
/// COVER_MAX]`. A stacked (mobile) pane uses the fixed `COVER_MOBILE`, and
/// `COVER_FALLBACK` covers the first frame before the pane is measured. Component
/// dimensions, not spacing tokens, so they live here (see rune-layout rule 4).
const COVER_FRACTION: f32 = 0.50;
const COVER_MIN: f32 = 300.0;
const COVER_MAX: f32 = 720.0;
const COVER_FALLBACK: f32 = 560.0;
const COVER_MOBILE: f32 = 360.0;

/// The context column (More-from-artist + Scans) beside the cover on a wide pane: it
/// fills what's left after the cover and EQUAL side margins, but is CAPPED so the whole
/// cover+context group reads as a centred block (not stretched edge to edge), and FLOORED
/// so the card grid keeps a couple of columns.
const CONTEXT_MIN: f32 = 300.0;
const CONTEXT_MAX: f32 = 520.0;

/// Cap on the "More from {artist}" grid: a generous slice of a prolific artist's
/// discography, so the bounded context column never renders (and decodes a cover for)
/// hundreds of albums. The column scrolls within this set if it overflows.
const MORE_MAX: usize = 24;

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

/// Padding around the page content so the art and sections breathe (this is a
/// focused destination, not a dense list).
const PAGE_PAD: f32 = 48.0;
/// Tighter page padding on a phone-width (mobile) pane: the generous desktop inset would
/// eat ~96pt of a 320pt window, leaving no room for the cover. See [`page_pad`].
const PAGE_PAD_MOBILE: f32 = 20.0;

/// The page's edge padding for the current layout: generous on desktop, tight on a
/// phone-width pane so the cover + sections keep real width.
fn page_pad(mobile: bool) -> f32 {
    if mobile { PAGE_PAD_MOBILE } else { PAGE_PAD }
}

/// The Now Playing content page: the big hero cover with navigational
/// title/artist/album on the left, a "More from this artist" strip + the album's
/// "Scans" to the RIGHT (stacked under the cover on a narrow pane), and -- when the
/// current track has lyrics -- a full-height lyrics band you scroll DOWN to reach.
/// The whole page is one vertical scroll; the right-column scans use the compact
/// non-virtualized strip (the virtualized `scans::section` can't be a non-last child).
pub fn page(s: &State, p: &Palette, cx: &Cx<State>, scale: f32) -> El {
    // The outer viewport is keyed "now-playing-page", NOT "now-playing": the player
    // panel's now-playing row (sidebar) already owns "now-playing", and sharing it
    // would make `detail_is_mobile` read that narrow row's width and always fold.
    // Its measured size is the viewport (not the scrolling content), so the hero's
    // `cover_side` reads the true pane height.
    let mobile = detail_is_mobile(cx, "now-playing-page");
    let dims = cx.layout_size("now-playing-page");
    let pane_w = dims.map(|[w, _]| w);
    let pane_h = dims.map(|[_, h]| h);
    let side = cover_side(mobile, pane_w, pane_h);
    let pad = page_pad(mobile);

    // The context column's own width: capped on a wide pane (so the cover+context group
    // stays a centred block), or the full content width when it stacks under the cover.
    let ctx_w = if mobile {
        pane_w.map(|w| w - 2.0 * pad)
    } else {
        pane_w.map(|w| (w - side - space::SECTION - 2.0 * pad).clamp(CONTEXT_MIN, CONTEXT_MAX))
    };
    let context = context_column(s, p, scale, ctx_w);

    // Cover (with its navigational title/artist/album, crossfaded on a track change by
    // the poll-stepped `np_cover_fade`) on the left; the context column to the right on a
    // wide pane, or stacked beneath on a narrow one. NOT self-centred: the whole block
    // (this plus the lyrics beneath) is centred together below, so the lyrics share the
    // cover's left edge.
    let has_ctx = context.is_some();
    let hero = cover_hero(s, p, scale, side);
    let top = if mobile {
        // Stacked: the cover centred over the context column, both bounded to the content
        // width (`ctx_w`). `w_full` on the hero row centres the cover when the pane is wider
        // than it; bounding the context (like the desktop branch) stops a wide card/heading's
        // min-content from latching the whole page wider than a phone-width pane.
        let cw = ctx_w.unwrap_or(CONTEXT_MAX);
        let mut c = col().key("np-top").min_w(0.0).gap(space::SECTION).child(
            row()
                .key("np-hero-row")
                .w_full()
                .justify_center()
                .child(hero),
        );
        if let Some(ctx) = context {
            c = c.child(ctx.w(cw).min_w(0.0));
        }
        c
    } else {
        let mut r = row()
            .key("np-top")
            .min_w(0.0)
            .gap(space::SECTION)
            .child(col().key("np-hero-wrap").child(hero));
        if let Some(ctx) = context {
            r = r.child(ctx.w(ctx_w.unwrap_or(CONTEXT_MAX)).min_w(0.0));
        }
        r
    };

    // The whole block (cover + context, then the lyrics) is one centred column, so the
    // lyric lines line up with the cover's left edge. The lyrics are plain lines in the
    // PAGE scroll (no inner scroll), so scrolling the page runs through every line to the
    // end; the active line stays highlighted as the song plays.
    let block_w = if mobile {
        ctx_w.unwrap_or(CONTEXT_MAX)
    } else if has_ctx {
        side + space::SECTION + ctx_w.unwrap_or(CONTEXT_MAX)
    } else {
        side
    };
    let mut block = col()
        .key("np-block")
        .min_w(0.0)
        .gap(space::SECTION)
        .child(top);
    if let Some(lyrics) = crate::views::lyrics::lines_block(s, p, block_w) {
        block = block.child(lyrics);
    }

    // Plain theme background behind the content; the outer node keeps the measured key so
    // `detail_is_mobile` and `cover_side` read the viewport, not the scrolling content.
    // Structure mirrors the proven full-page lyrics scroll: a grow+scroll column whose
    // child is an inner column (grows to its full content height, so the page scrolls),
    // inside which a `justify_center` row centres the bounded-width block with equal
    // left/right margins.
    col()
        .key("now-playing-page")
        .grow(1.0)
        .min_h(0.0)
        .clip_rounded(0.0)
        .fill(p.bg)
        .child(
            col()
                .key("np-content")
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .on_scroll_offset(|at| crate::scroll::record("np-content", at.offset[1]))
                .scroll_edge_fade(24.0)
                .child(
                    col().key("np-inner").w_full().padding(pad).child(
                        row()
                            .key("np-center")
                            .w_full()
                            .justify_center()
                            .child(block),
                    ),
                ),
        )
}

/// The right-hand context column: "More from this artist" over the album's "Scans"
/// strip. `None` when the track has neither (so the hero fills the page alone). Natural
/// height: the PAGE scroll handles any overflow, so there is no nested inner scroll (a
/// bounded inner scroll previously hid short content like a single scan).
fn context_column(s: &State, p: &Palette, scale: f32, avail: Option<f32>) -> Option<El> {
    let more = more_from_artist(s, p, avail, scale);
    let scans = scans_strip(s, p, scale, avail);
    if more.is_none() && scans.is_none() {
        return None;
    }
    // SCANS first: they are the playing album's own art, the most relevant context, so they
    // lead; "More from {artist}" follows. A prolific artist (dozens of albums) otherwise
    // pushed the scans far below its grid.
    let mut c = col().key("np-context").min_w(0.0).gap(space::SECTION);
    if let Some(sc) = scans {
        c = c.child(sc);
    }
    if let Some(m) = more {
        c = c.child(m);
    }
    Some(c)
}

/// The album's "Scans" as a compact strip (the non-virtualized `scans::preview_strip`),
/// for the context column. `None` when the track's album has no scans (or is unresolved);
/// the model builds off-thread, so a `Pending` album shows nothing until it lands.
fn scans_strip(s: &State, p: &Palette, scale: f32, avail: Option<f32>) -> Option<El> {
    let album = s
        .now_playing_id
        .and_then(|i| s.track(i))
        .and_then(|t| t.album_ref)?;
    let crate::ScanReady::Ready(Some(model)) = s.scan_model_ready(&album) else {
        return None;
    };
    // ~4 thumbnails across the column, floored and capped so they stay legible.
    let cell_w = (avail.unwrap_or(360.0) / 4.0 - space::SM).clamp(72.0, 132.0);
    // Show EVERY scan the album has (a rich OST booklet can run to dozens): the strip wraps
    // and the page scroll carries the overflow, so no cap hides any.
    let count = model.items.len();
    Some(
        col()
            .key("np-scans")
            .min_w(0.0)
            .gap(space::SM)
            .child(
                text(t!("nowPlaying.scans").to_string())
                    .font(type_::HEADING)
                    .color(p.fg),
            )
            .child(crate::views::scans::preview_strip(
                s, p, scale, &model, cell_w, count,
            )),
    )
}

/// Smoothstep ease-in-out for the crossfade progress `t` (0..1): slow at both ends, so the cover
/// dissolve accelerates in and settles out rather than running linearly.
fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The hero cover's side (pt): a fraction of the pane WIDTH, but also bounded by
/// the pane HEIGHT (so the cover + its text + padding always fit vertically and
/// never clip), clamped to `[COVER_MIN, COVER_MAX]`. Fixed on mobile;
/// `COVER_FALLBACK` until the pane is first measured.
fn cover_side(mobile: bool, pane_w: Option<f32>, pane_h: Option<f32>) -> f32 {
    if mobile {
        // Fit the cover to the content width (pane minus the mobile padding), capped at the
        // mobile size: a phone-width pane (the 320pt window floor) must not push a fixed 360pt
        // cover off the right edge. `max(0.0)` guards a degenerate sub-padding pane.
        return pane_w.map_or(COVER_MOBILE, |w| {
            COVER_MOBILE.min(w - 2.0 * page_pad(true)).max(0.0)
        });
    }
    let by_w = pane_w.map_or(COVER_FALLBACK, |w| w * COVER_FRACTION);
    let by_h = pane_h.map_or(COVER_MAX, |h| h - COVER_TEXT_H - 2.0 * page_pad(false));
    by_w.min(by_h).clamp(COVER_MIN, COVER_MAX)
}

/// The big cover plus the title / artist / album, as a fixed-width column (the
/// cover's `side`) so the text truncates to the cover rather than stretching the
/// layout. The cover decodes at a high device-px floor so it stays sharp.
/// A one-line metadata caption for the hero's current track:
/// `year · format · duration · DR · genre`, with each part dropped when unknown (so a sparse
/// track degrades to just what it has, or to `None` when it has nothing). The year honours the
/// Settings Original|Release preference (`State.album_year`), matching the album page's logic.
fn track_meta_caption(s: &State, t: &TrackView) -> Option<String> {
    use crate::config::AlbumYearSource::Original;
    let mut parts: Vec<String> = Vec::new();
    // Packed `u32` -> year via `>> 9` (0 = unknown); preferred source, falling back to the other.
    let (first, second) = if s.album_year == Original {
        (t.original_date, t.release_date)
    } else {
        (t.release_date, t.original_date)
    };
    let date = if first != 0 { first } else { second };
    if date != 0 {
        parts.push((date >> 9).to_string());
    }
    if let Some(fmt) = t.format.as_deref().filter(|f| !f.is_empty()) {
        parts.push(fmt.to_string());
    }
    if t.duration_secs > 0.0 {
        parts.push(crate::views::library::fmt_dur(t.duration_secs));
    }
    if let Some(dr) = t
        .loudness
        .as_ref()
        .and_then(|l| l.dr.is_finite().then_some(l.dr))
    {
        parts.push(format!("DR{}", dr.round() as i32));
    }
    let genre = t
        .genre
        .as_deref()
        .filter(|g| !g.is_empty())
        .or_else(|| t.genres.first().map(AsRef::as_ref));
    if let Some(g) = genre {
        parts.push(g.to_string());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn cover_hero(s: &State, p: &Palette, scale: f32, side: f32) -> El {
    // The title/artist/album follow the LIVE current track, not the shown cover: within an album
    // the cover is held (`np_cover_shown` lags so it stays a decoded cache hit and never blinks),
    // while the song text still updates track to track. Across albums they switch together, since
    // the crossfade advances `np_cover_shown` to the current track.
    let track = s.now_playing_id.and_then(|i| s.track(i));
    // Navigation targets built from the live track: the title and the album name open
    // the album page, the artist opens the artist page. Cloned per clickable label.
    let album_nav = track.and_then(|t| {
        t.album.as_deref().map(|n| crate::AlbumRef {
            key: t.album_key,
            name: n.to_string(),
            album: t.album_ref,
        })
    });

    let title = track
        .and_then(|t| t.title.clone())
        .unwrap_or_else(|| t!("player.nothingPlaying").to_string());
    let mut title_el = text(title).font(type_::DISPLAY).color(p.fg).truncate();
    if let Some(a) = album_nav.clone() {
        title_el = title_el
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut State| {
                crate::navigate_to(st, crate::Route::Album, Some(a.clone()), None, None, None);
            });
    }
    let mut info = col().key("np-info").gap(space::XXS).child(title_el);
    if let Some(artist) = track.and_then(|t| t.artist.as_deref()) {
        // Link the artist (hover/focus underline via the shared helper); the whole-text
        // on_press approach would not underline.
        info = info.child(crate::views::track_row::link_to_artist(
            text(artist.to_string())
                .font(type_::ITEM)
                .color(p.text_secondary)
                .truncate(),
            artist,
            p,
        ));
    }
    // The album name is a link (hover/focus underline via the shared helper), matching the
    // artist line above and the track-row album column. `album_nav` is `Some` exactly when the
    // track has an album title (its `name` is that title), so this renders only with an album.
    if let Some(aref) = album_nav {
        info = info.child(crate::views::track_row::link_to_album(
            text(aref.name.clone())
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .truncate(),
            aref,
            p,
        ));
    }
    // A dimmer metadata line under the album: year · format · duration · DR · genre.
    if let Some(meta) = track.and_then(|t| track_meta_caption(s, t)) {
        info = info.child(
            text(meta)
                .font(type_::CAPTION)
                .color(p.text_secondary.alpha(0.65))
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

/// The current hero track's custom cover, but ONLY when it is an animated GIF, so the NP hero can
/// play it. A still custom cover returns `None`, keeping the normal id-based progressive path.
pub(crate) fn hero_animated_cover(s: &State, id: Option<u32>) -> Option<std::path::PathBuf> {
    let album = s.track(id?)?.album_ref?;
    let entity = entity_of_album(&crate::covers::AlbumIdentity::Uid {
        source_uid: album.source_uid,
        album_uid: album.album_uid,
    });
    let path = s.media.custom_path(&entity)?;
    s.media.path_is_animated(&path).then_some(path)
}

/// The hero cover, cross-dissolving on a TRACK change: the new cover is drawn at full opacity
/// UNDERNEATH and the old one fades out ON TOP, so the new is revealed with no dip through the
/// background. Each cover is the shared [`cover`] component (universal progressive load: ThumbHash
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
    // A current animated-GIF custom cover is rendered via its path (so it plays); it is ready
    // immediately (its still floor shows at once), so the crossfade never waits on a core tier.
    let cur_anim = hero_animated_cover(s, s.np_cover_shown);
    s.np_cover_ready.set(
        cur_anim.is_some()
            || match s.np_cover_shown {
                Some(id) => {
                    let req = cover_request(s, id);
                    matches!(req, MediaRequest::Generated(_)) || s.media.has_any_tier(&req)
                }
                None => true,
            },
    );
    let mut r#box = el().key("np-cover-box").size(side, side);
    // New cover underneath, full while an old cover fades over it; otherwise fade it in. Each is the
    // shared hero cover with its OWN rune fade disabled: the only motion is this poll-driven
    // crossfade, so the new cover is shown opaque and the old fades out on top to reveal it -- the
    // two never partially overlap onto the background (`tick_np_crossfade` also holds the fade until
    // the new cover has something to show, so the old never fades out into a blank new one).
    let cur_opacity = if s.np_cover_prev.is_some() && fading {
        1.0
    } else {
        e
    };
    // An animated GIF cover plays as the live hero (always animate: the NP hero is the focus);
    // otherwise the normal id-based progressive cover (ThumbHash blur-up to the decoded tier).
    let cur = if let Some(path) = cur_anim.as_ref() {
        cover_from_path_animated(s, path, side, radius::XL, p, scale, true)
    } else {
        cover_hero_progressive(
            s,
            s.np_cover_shown,
            side,
            radius::XL,
            p,
            hero_decode_scale(s, s.np_cover_shown, side, scale),
            ease(s.np_sharp),
        )
    };
    r#box = r#box.child(
        cur.key("np-cover-cur")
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

/// "More from {artist}": a wrapping grid of the current artist's OTHER albums (the
/// playing album excluded), each opening its album page. `None` when the track has
/// no artist or the artist has only this one album. Reuses the shared `media_card`
/// and the memoized `artist_discography` selector so it costs no per-frame grouping.
fn more_from_artist(s: &State, p: &Palette, avail: Option<f32>, scale: f32) -> Option<El> {
    let track = s.now_playing_id.and_then(|i| s.track(i))?;
    let artist_name = track
        .album_artist
        .as_deref()
        .filter(|a| !a.is_empty())
        .or(track.artist.as_deref())?
        .to_string();
    let cur_key = track.album_key;
    // O(1) name lookup (memoized index) instead of an O(artists) `.iter().find()` every frame:
    // this page re-renders ~60 Hz while playing (poll-driven crossfade + playhead), so the scan
    // ran per animated frame over every artist. See `State::artist_index_by_name`.
    let artists = s.grouped_artists();
    let artist = s.artist_index_by_name(&artist_name).map(|i| &artists[i])?;
    let discography = s.artist_discography(&artist.name, artist.ids(), s.album_year);
    // Cap the strip at `MORE_MAX`: a prolific artist can have dozens of albums, and the
    // bounded, scrollable context column shows a generous slice without rendering (and
    // decoding a cover for) the whole discography.
    let others: Vec<&Album> = discography
        .iter()
        .filter(|alb| alb.key != cur_key)
        .take(MORE_MAX)
        .collect();
    if others.is_empty() {
        return None;
    }
    // Card width from the column's own width (`avail`), the same responsive grid the
    // albums / discography grids use.
    let card_w = grid::columns(avail.unwrap_or(600.0), grid::MIN_CARD, space::GUTTER).1;
    let mut grid_el = row()
        .key("np-more-grid")
        .role("grid")
        .flex_wrap()
        .gaps(space::MD, space::GUTTER);
    for (slot, alb) in others.iter().enumerate() {
        let open = alb.open_ref();
        grid_el = grid_el.child(media_card(
            s,
            p,
            CardSpec {
                key: format!("np-more-{slot}"),
                label: alb.name.clone(),
                title: alb.name.clone(),
                subtitle: None,
                subtitle_artist: None,
                cover_id: alb.cover_id,
                album: alb.album_ref,
                cover_override: s.media.custom_path(&entity_of_album(&alb.identity)),
                circular: false,
                play_ids: s.album_play_ids(alb),
                remote_source: alb.remote_source.clone(),
            },
            card_w,
            scale,
            move |st: &mut State| {
                crate::navigate_to(
                    st,
                    crate::Route::Album,
                    Some(open.clone()),
                    None,
                    None,
                    None,
                );
            },
        ));
    }
    Some(
        col()
            .key("np-more")
            .min_w(0.0)
            .gap(space::SM)
            .child(
                text(t!("nowPlaying.moreFromArtist", artist => artist_name).to_string())
                    .font(type_::HEADING)
                    .color(p.fg),
            )
            .child(grid_el),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_player_host::{AlbumUidRef, PlayerHandle, TrackLoudness, TrackView};

    #[test]
    fn track_meta_caption_joins_present_parts_drops_unknowns_and_honours_the_year_source() {
        use crate::config::AlbumYearSource;
        let mut s = State::new(PlayerHandle::offline());
        s.album_year = AlbumYearSource::Original;
        let full = TrackView {
            original_date: 1973 << 9, // packed date: year in the high bits
            release_date: 2015 << 9,
            format: Some(std::sync::Arc::from("FLAC")),
            duration_secs: 225.0, // 3:45
            loudness: Some(TrackLoudness {
                integrated_lufs: -14.0,
                lra: 8.0,
                true_peak_dbtp: -1.0,
                plr: 13.0,
                dr: 12.4, // rounds to DR12
            }),
            genre: Some(std::sync::Arc::from("Rock")),
            ..Default::default()
        };
        assert_eq!(
            track_meta_caption(&s, &full).as_deref(),
            Some("1973 · FLAC · 3:45 · DR12 · Rock")
        );
        // The Release source preference flips which packed date supplies the year.
        s.album_year = AlbumYearSource::Release;
        assert_eq!(
            track_meta_caption(&s, &full).as_deref(),
            Some("2015 · FLAC · 3:45 · DR12 · Rock")
        );
        // A sparse track shows only what it has (here, just the duration).
        let sparse = TrackView {
            duration_secs: 60.0,
            ..Default::default()
        };
        assert_eq!(track_meta_caption(&s, &sparse).as_deref(), Some("1:00"));
        // A track with nothing to show yields no caption at all.
        assert_eq!(track_meta_caption(&s, &TrackView::default()), None);
    }

    #[test]
    fn cover_side_scales_on_desktop_and_fits_the_pane_on_mobile() {
        // Desktop: scales with the pane width, clamped into [COVER_MIN, COVER_MAX].
        let wide = cover_side(false, Some(1360.0), Some(900.0));
        assert!(
            (COVER_MIN..=COVER_MAX).contains(&wide),
            "desktop cover clamps into range, got {wide}"
        );
        // Mobile with a roomy pane keeps the full mobile cover size.
        let roomy = cover_side(true, Some(640.0), Some(900.0));
        assert!(
            (roomy - COVER_MOBILE).abs() < 1.0,
            "a roomy mobile pane keeps COVER_MOBILE, got {roomy}"
        );
        // Mobile at the 320pt window floor: the cover must FIT the content area
        // (pane - 2*PAGE_PAD_MOBILE = 280pt), never the fixed 360 that used to run off-edge.
        let narrow = cover_side(true, Some(320.0), Some(760.0));
        let content_w = 320.0 - 2.0 * PAGE_PAD_MOBILE;
        assert!(
            narrow <= content_w + 0.1 && narrow > 0.0,
            "narrow mobile cover fits the {content_w}pt content area, got {narrow}"
        );
        assert!(
            narrow < COVER_MOBILE,
            "the narrow cover is smaller than the fixed mobile size, got {narrow}"
        );
    }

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
