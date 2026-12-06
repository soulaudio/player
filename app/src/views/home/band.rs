//! The Home featured band: a big Time-Capsule tile beside four small
//! Recently-Played/Random tiles on desktop, or stacked below it on mobile. Falls
//! back to a random album when there is no capsule hit for today, and nudges the
//! user to enable listening history (under the big tile) when it is off.
#![forbid(unsafe_code)]

use rune::{Cursor, El, col, el, row, text};
use soul_player_host::{Command, TrackView};

use crate::State;
use crate::theme::Palette;
use crate::ui::{Viewport, space, type_};
use crate::views::albums::{Album, album_card};
use crate::views::grid;
use crate::views::media_card::{CardSpec, media_card};

/// How many days either side of today the Time Capsule's query spans, across
/// every past year (see [`State::time_capsule`]).
const CAPSULE_SPAN_DAYS: u32 = 3;
/// How many small tiles the band shows: up to all of them Recently-Played
/// (preferred), topped up with random albums when history doesn't cover every
/// slot. `pub(crate)` (not `pub(super)`): re-exported crate-wide from
/// `views::home` so [`State::home_picks`](crate::State::home_picks) can size its
/// band pick pool without reaching into this module directly; a re-export
/// cannot widen an item's own visibility, so the item itself must already be
/// `pub(crate)`.
pub(crate) const SMALL_TILES: usize = 4;

/// The big tile's `album_card` slot: `album_card`'s element key is fixed as
/// `"album-{slot}"`, so a duplicate slot number within one view build would
/// collide with a small's key and crash Rune (same reason `discography_body`
/// namespaces its own keys). One past the smalls' own `0..SMALL_TILES` range
/// keeps the big tile's slot distinct from every small's.
const BIG_ALBUM_SLOT: usize = SMALL_TILES;

/// The big tile's content: today's Time Capsule hit, or (when there isn't one) a
/// random album, or nothing when the library has neither.
#[derive(Debug, Clone, Copy)]
pub(super) enum Big {
    /// Render today's Time Capsule track (the resolved list's first hit).
    Capsule,
    /// No capsule hit: a random album, this index into the ready album grouping.
    FallbackAlbum(usize),
    /// Neither a capsule hit nor an album to fall back to (an empty/ungrouped
    /// library): the band renders only the nudge, if any.
    Empty,
}

/// One small tile's content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Small {
    /// The k-th Recently-Played track (0-indexed into that resolved list).
    Recent(usize),
    /// A random album, this index into the ready album grouping.
    RandomAlbum(usize),
}

/// The band's deterministic pick, independent of the view: which big tile to
/// show, which small tiles to show, and whether to nudge the user to enable
/// history. See [`band_plan`].
#[derive(Debug)]
pub(super) struct BandPlan {
    pub(super) big: Big,
    pub(super) smalls: Vec<Small>,
    pub(super) nudge: bool,
}

/// The featured band's pure PICK: which tiles to show and whether to nudge the
/// user to enable history, as a function of counts/picks the view already
/// resolved (never the live library/history itself), so this is trivially
/// testable. `fallback_big` and `small_randoms` are the already-sampled album
/// indices from [`State::home_picks`](crate::State::home_picks) (memoized, so a
/// re-render never re-picks); this function only DECIDES which tiles to show
/// and in what order, it never samples.
///
/// `nudge` is set whenever history is off: an off history means no Time Capsule
/// and no Recently-Played, so the band would otherwise read as broken rather
/// than empty by choice. The big tile prefers today's Time Capsule; absent one,
/// `fallback_big`; absent that too (nothing to show at all), [`Big::Empty`].
/// The smalls PREFER Recently-Played for every one of the [`SMALL_TILES`]
/// slots (only when history is on): history is stable regardless of the Home
/// re-roll seed, so these slots never reshuffle on their own. Random is only a
/// FALLBACK, filling whatever slots history didn't cover, from `small_randoms`.
pub(super) fn band_plan(
    history_on: bool,
    capsule_len: usize,
    recent_len: usize,
    fallback_big: Option<usize>,
    small_randoms: &[usize],
) -> BandPlan {
    let nudge = !history_on;

    let big = if capsule_len > 0 {
        Big::Capsule
    } else if let Some(i) = fallback_big {
        Big::FallbackAlbum(i)
    } else {
        Big::Empty
    };

    let mut smalls = Vec::with_capacity(SMALL_TILES);
    if history_on {
        for k in 0..recent_len.min(SMALL_TILES) {
            smalls.push(Small::Recent(k));
        }
    }
    // `small_randoms` may hold fewer than `needed` (a tiny library), in which case
    // `take` just yields fewer tiles rather than panicking.
    let needed = SMALL_TILES - smalls.len();
    for &i in small_randoms.iter().take(needed) {
        smalls.push(Small::RandomAlbum(i));
    }

    BandPlan { big, smalls, nudge }
}

/// The data every band tile needs beyond its own content: bundled so the
/// resolve/render helpers below take one context argument instead of
/// `(state, palette, scale)` apiece.
struct TileCtx<'a> {
    s: &'a State,
    p: &'a Palette,
    scale: f32,
}

/// A track tile (the Time-Capsule big tile, or a Recently-Played small): the
/// track's cover, title, and artist. Unlike an album tile there is no track
/// detail page, so the body press plays it directly, same as the hover overlay.
fn track_tile(ctx: &TileCtx, key: String, t: &TrackView, card_w: f32) -> El {
    let title = t.title.clone().unwrap_or_default();
    let subtitle = t.artist.as_deref().map(str::to_string);
    let play_id = t.id;
    media_card(
        ctx.s,
        ctx.p,
        CardSpec {
            key,
            label: title.clone(),
            title,
            subtitle,
            subtitle_artist: None,
            cover_id: t.id,
            album: t.album_ref,
            cover_override: None,
            circular: false,
            play_ids: vec![t.id],
            remote_source: t.remote_source.clone(),
        },
        card_w,
        ctx.scale,
        move |st: &mut State| {
            st.host.send(Command::PlayContext {
                ids: vec![play_id],
                start: 0,
            });
        },
    )
}

/// The big tile's element, resolved against the live data the plan was built
/// from. `None` for [`Big::Empty`], or defensively if an index somehow fails to
/// resolve (it never should: [`band_plan`] only ever indexes within the same
/// `capsule`/`albums` the view resolved first).
fn resolve_big(
    ctx: &TileCtx,
    big: &Big,
    capsule: &[&TrackView],
    albums: Option<&[Album]>,
    card_w: f32,
) -> Option<El> {
    match *big {
        Big::Capsule => capsule
            .first()
            .map(|t| track_tile(ctx, "home-band-capsule".to_string(), t, card_w)),
        Big::FallbackAlbum(i) => albums
            .and_then(|a| a.get(i))
            .map(|a| album_card(ctx.s, ctx.p, BIG_ALBUM_SLOT, a, card_w, ctx.scale)),
        Big::Empty => None,
    }
}

/// A small tile's element, resolved the same way as [`resolve_big`]. `slot` is
/// this small's position in the band, for a stable, unique element key.
fn resolve_small(
    ctx: &TileCtx,
    slot: usize,
    small: &Small,
    recent: &[&TrackView],
    albums: Option<&[Album]>,
    card_w: f32,
) -> Option<El> {
    match *small {
        Small::Recent(k) => recent
            .get(k)
            .copied()
            .map(|t| track_tile(ctx, format!("home-band-recent-{slot}"), t, card_w)),
        Small::RandomAlbum(i) => albums
            .and_then(|a| a.get(i))
            .map(|a| album_card(ctx.s, ctx.p, slot, a, card_w, ctx.scale)),
    }
}

/// The big tile's eyebrow caption: "On this day" above today's Time Capsule
/// hit, "Jump back in" above the fallback random album. No caption when there
/// is no big tile to caption ([`Big::Empty`]), and never over a small tile.
fn big_tile_eyebrow(big: &Big, p: &Palette) -> Option<El> {
    let label = match big {
        Big::Capsule => t!("home.onThisDay"),
        Big::FallbackAlbum(_) => t!("home.jumpBackIn"),
        Big::Empty => return None,
    };
    Some(
        text(label.to_string())
            .key("home-band-big-eyebrow")
            .font(type_::CAPTION)
            .color(p.text_secondary),
    )
}

/// The subtle "enable history" line under the big tile: pressing it opens
/// Settings on the Music Data tab, where the history toggle lives. Mirrors the
/// Library page's empty-state "go to sources" link (`navigate_to` then
/// `set_settings_tab`, in that order).
fn history_nudge(p: &Palette) -> El {
    el().key("home-band-nudge")
        .role("button")
        .label(t!("home.historyNudge").to_string())
        .focusable(true)
        .cursor(Cursor::Pointer)
        .child(
            text(t!("home.historyNudge").to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
        .on_press(|s: &mut State| {
            crate::navigate_to(s, crate::Route::Settings, None, None, None, None);
            crate::set_settings_tab(s, crate::SettingsTab::MusicData);
        })
}

/// Mobile layout: the big tile full-width, the nudge under it, then the smalls
/// wrapping below (narrowest pane first; there's no room for a side-by-side
/// big+2x2).
fn mobile_band(big_el: Option<El>, small_els: Vec<El>, nudge: bool, p: &Palette) -> El {
    let mut band = col().key("home-band").gap(space::GUTTER);
    if let Some(big_el) = big_el {
        band = band.child(big_el);
    }
    if nudge {
        band = band.child(history_nudge(p));
    }
    if !small_els.is_empty() {
        let mut wrap = row()
            .key("home-band-smalls")
            .flex_wrap()
            .gaps(space::MD, space::GUTTER);
        for el in small_els {
            wrap = wrap.child(el);
        }
        band = band.child(wrap);
    }
    band
}

/// Desktop layout: a single flat, wrapping row so the big tile (spanning
/// exactly two columns) and the smalls all fall on the same column lines as
/// the genres/crate grids below. The nudge rides along under the big tile,
/// inside that one slot, rather than as a row child of its own.
fn desktop_band(big_el: Option<El>, small_els: Vec<El>, nudge: bool, p: &Palette) -> El {
    let mut big_col = col().key("home-band-big").gap(space::SM);
    if let Some(big_el) = big_el {
        big_col = big_col.child(big_el);
    }
    if nudge {
        big_col = big_col.child(history_nudge(p));
    }

    let mut band = row()
        .key("home-band")
        .flex_wrap()
        .gaps(space::MD, space::GUTTER)
        .child(big_col);
    for el in small_els {
        band = band.child(el);
    }
    band
}

/// Howard Hinnant's civil-from-days algorithm (pure integer math): the
/// (month, day) for a day count since the Unix epoch. `soul-audio-history` has
/// the same algorithm for its own date-window query, but it is private to that
/// crate, so this is a small local copy rather than a cross-crate reach.
fn civil_month_day(days_since_epoch: i64) -> (u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (m, d)
}

/// Today's (month, day), a display-only clock read kept out of [`band_plan`]
/// (pure) so the plan stays a function of counts, not wall-clock time. Reads
/// the same UTC day the history engine timestamps plays with, so "today" here
/// agrees with what it actually matched against.
fn today_month_day() -> (u32, u32) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    civil_month_day((secs / 86_400) as i64)
}

/// The featured bento band: resolves a [`BandPlan`] against the live library,
/// history, and Home re-roll seed, and lays it out (big beside a 2x2 of smalls
/// on desktop, big-then-wrap on mobile).
pub(super) fn featured_band(s: &State, p: &Palette, pane_w: f32, scale: f32) -> El {
    let history_on = s.history.enabled();
    let (month, day) = today_month_day();
    let capsule = s.time_capsule(month, day, CAPSULE_SPAN_DAYS, 1);
    // Now-playing first so playing something shows in recents immediately (a play
    // only enters the history log on advance). See `State::home_recents`.
    let recent = s.home_recents(SMALL_TILES);
    let albums = s.grouped_albums_ready();
    let home_picks = s.home_picks();
    let plan = band_plan(
        history_on,
        capsule.len(),
        recent.len(),
        home_picks.fallback_big,
        &home_picks.small_randoms,
    );

    let mobile = Viewport::from_width(pane_w).is_mobile();
    let avail = pane_w - 2.0 * space::PANE;
    let (_, small_w) = grid::columns(avail, grid::MIN_CARD, space::GUTTER);
    let big_w = if mobile {
        avail
    } else {
        2.0 * small_w + space::GUTTER
    };

    let ctx = TileCtx { s, p, scale };
    let albums_ref = albums.as_deref();
    let big_el =
        resolve_big(&ctx, &plan.big, &capsule, albums_ref, big_w).map(
            |tile| match big_tile_eyebrow(&plan.big, p) {
                Some(eyebrow) => col()
                    .key("home-band-big-tile")
                    .gap(space::XS)
                    .child(eyebrow)
                    .child(tile),
                None => tile,
            },
        );
    let small_els: Vec<El> = plan
        .smalls
        .iter()
        .enumerate()
        .filter_map(|(slot, small)| resolve_small(&ctx, slot, small, &recent, albums_ref, small_w))
        .collect();

    let band = if mobile {
        mobile_band(big_el, small_els, plan.nudge, p)
    } else {
        desktop_band(big_el, small_els, plan.nudge, p)
    };

    col()
        .key("home-band-section")
        .gap(space::MD)
        .child(super::section_header(&t!("home.forYou"), None, p))
        .child(band)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn with_history_big_is_capsule_and_smalls_include_recent() {
        // recent_len (1) is short of SMALL_TILES (4), so the remaining slots
        // still fall back to random.
        let plan = band_plan(true, 1, 1, Some(7), &[10, 20, 30, 40]);
        assert!(matches!(plan.big, Big::Capsule));
        assert!(!plan.nudge);
        assert!(plan.smalls.iter().any(|x| matches!(x, Small::Recent(_))));
        assert!(
            plan.smalls
                .iter()
                .any(|x| matches!(x, Small::RandomAlbum(_)))
        );
    }
    /// The small tiles PREFER history over random for every slot: when
    /// `recent_len` covers all of [`SMALL_TILES`], every small is
    /// `Small::Recent` and none falls back to random.
    #[test]
    fn recent_fills_every_small_slot_when_history_covers_them_all() {
        let plan = band_plan(true, 0, 10, Some(7), &[10, 20, 30, 40]);
        assert_eq!(plan.smalls.len(), SMALL_TILES);
        assert!(
            plan.smalls
                .iter()
                .enumerate()
                .all(|(k, x)| matches!(x, Small::Recent(rk) if *rk == k)),
            "expected every small to be Small::Recent(k) in order, got {:?}",
            plan.smalls
        );
        assert!(
            !plan
                .smalls
                .iter()
                .any(|x| matches!(x, Small::RandomAlbum(_)))
        );
    }
    /// A Home seed bump (a different `small_randoms` pick) must never disturb
    /// the history-backed small slots: only the random-fallback slots may
    /// reshuffle.
    #[test]
    fn a_seed_bump_leaves_recent_smalls_unchanged_only_randoms_reshuffle() {
        let recent_len = 1; // short of SMALL_TILES, so 3 slots fall back to random
        let before = band_plan(true, 0, recent_len, Some(7), &[10, 20, 30]);
        let after = band_plan(true, 0, recent_len, Some(7), &[99, 98, 97]);
        assert_eq!(before.smalls.len(), after.smalls.len());
        let recent_count = before
            .smalls
            .iter()
            .filter(|x| matches!(x, Small::Recent(_)))
            .count();
        assert_eq!(recent_count, recent_len);
        for (b, a) in before.smalls.iter().zip(after.smalls.iter()) {
            match (b, a) {
                (Small::Recent(bk), Small::Recent(ak)) => assert_eq!(
                    bk, ak,
                    "a seed bump must not change a history-backed small slot"
                ),
                (Small::RandomAlbum(_), Small::RandomAlbum(_)) => {} // the fallback slots may reshuffle
                _ => panic!("slot kind changed across a seed bump: {b:?} vs {a:?}"),
            }
        }
        // the random-fallback slots actually differ, proving the seed bump took effect
        assert_ne!(before.smalls, after.smalls);
    }
    #[test]
    fn no_capsule_falls_back_to_an_album() {
        let plan = band_plan(true, 0, 0, Some(37), &[10, 20, 30, 40]);
        assert!(matches!(plan.big, Big::FallbackAlbum(37)));
    }
    #[test]
    fn history_off_sets_nudge_and_all_random() {
        let plan = band_plan(false, 0, 0, Some(37), &[10, 20, 30, 40]);
        assert!(plan.nudge);
        assert!(matches!(plan.big, Big::FallbackAlbum(_)));
        assert!(
            plan.smalls
                .iter()
                .all(|x| matches!(x, Small::RandomAlbum(_)))
        );
        // history off, no recent fill, so all SMALL_TILES (4) slots are random.
        assert_eq!(plan.smalls.len(), 4);
    }
    #[test]
    fn tiny_library_never_panics() {
        let _ = band_plan(true, 0, 0, None, &[]); // empty album library
        let _ = band_plan(false, 0, 0, Some(0), &[]);
    }
    #[test]
    fn history_off_suppresses_recent_even_when_recent_exists() {
        // recent_len > 0 but history_on = false: NO Small::Recent may appear.
        let plan = band_plan(false, 0, 5, Some(37), &[10, 20, 30, 40]);
        assert!(plan.nudge);
        assert!(
            plan.smalls
                .iter()
                .all(|x| matches!(x, Small::RandomAlbum(_)))
        );
        assert!(!plan.smalls.iter().any(|x| matches!(x, Small::Recent(_))));
    }
}
