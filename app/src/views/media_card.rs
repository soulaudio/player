//! The shared library card, the original Soul Audio Player's `MediaCard`. A cover tile
//! (square for albums, circular for artists) with a hover play-overlay, a
//! truncating title, and an optional muted subtitle. Clicking the card body runs
//! `on_open` (navigate); only the overlay button plays. Album and artist cards are
//! thin wrappers over this.
#![forbid(unsafe_code)]

use rune::{Align, Color, Cursor, El, col, el, icon, row, text};
use soul_player_host::{AlbumUidRef, Command};

use crate::State;
use crate::theme::Palette;
use crate::ui::{radius, space, type_};
use crate::views::grid;
use crate::views::icons;
use crate::views::player::{
    artist_cover, cover, cover_from_path_animated, remote_album_cover, remote_badge_for,
    should_animate_cover,
};

/// The hover play-overlay button, the old app's `w-14 h-14 rounded-xl` (56 px).
const PLAY_BTN: f32 = 56.0;

#[cfg(test)]
thread_local! {
    /// Counts actual card BUILDS (each `memo` MISS), so a test can assert the grid's memo
    /// holds: a steady scroll-remount commit over an unchanged library/theme/playback reuses
    /// every mounted card and must not advance this. Test-only, so the shipped binary carries
    /// no counter. Mirrors `views::queue::ROW_BUILDS`.
    static CARD_BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Number of card builds since the last [`reset_card_builds`]. Test-only probe for the
/// "a steady re-render does not rebuild the cards" assertion (the grid's memo holding).
#[cfg(test)]
pub(crate) fn card_builds() -> u64 {
    CARD_BUILDS.with(std::cell::Cell::get)
}

/// Reset the card-build probe (see [`card_builds`]).
#[cfg(test)]
pub(crate) fn reset_card_builds() {
    CARD_BUILDS.with(|c| c.set(0));
}

/// Bump the card-build probe from inside a card's `memo` closure (a cache miss = a real
/// build).
#[inline]
fn note_card_build() {
    #[cfg(test)]
    CARD_BUILDS.with(|c| c.set(c.get() + 1));
}

/// The command a card's play-overlay issues (the old app's MediaCard
/// `handlePlayPause`): toggle pause/resume when a track of this card is the one
/// playing, else start this card's context from the top. Pure: view and test
/// share one rule. "Active" = the now-playing track belongs to this card.
pub(crate) fn card_play_command(now_playing: Option<u32>, ids: &[u32]) -> Command {
    if now_playing.is_some_and(|id| ids.contains(&id)) {
        Command::TogglePlay
    } else {
        Command::PlayContext {
            ids: ids.to_vec(),
            start: 0,
        }
    }
}

/// How many lines a square (album) card's title may wrap to before it is clamped.
pub(crate) const TITLE_LINES: usize = 2;

/// What a card renders: identity, artwork, and the ids its play-overlay acts on.
pub(crate) struct CardSpec {
    /// The card body's element key (e.g. `"album-0"`), unique within its grid.
    pub(crate) key: String,
    /// The accessible label (the title).
    pub(crate) label: String,
    /// The bold card title (album/artist name).
    pub(crate) title: String,
    /// An optional muted subtitle under the title (album → artist; artist → count).
    pub(crate) subtitle: Option<String>,
    /// When the subtitle BEGINS with an artist name (album cards: `"Artist · year"`),
    /// this is that artist, so the leading name becomes a link to its page. `None` leaves
    /// the subtitle inert (artist cards, whose subtitle is a count).
    pub(crate) subtitle_artist: Option<String>,
    /// A member track id to draw the cover from.
    pub(crate) cover_id: u32,
    /// `Some(ref)` for an album card whose album has a durable `(source_uid, album_uid)`.
    /// A REMOTE album card (this plus `remote_source`) draws the server-rendered cover
    /// thumbnail (`MediaKey::AlbumCover`) instead of the `cover_id`-embedded path, since a
    /// remote track has no local file for `host.art` to read. `None` for an artist card, or
    /// an album with no durable ref (an ephemeral source), which keep the `cover_id` path.
    pub(crate) album: Option<AlbumUidRef>,
    /// A user-uploaded custom cover file (the old app's "Edit Artwork"), which
    /// wins over the `cover_id`-derived art when set: the album/artist's own
    /// custom image is drawn instead (see `crate::covers::CoverStore`). `None`
    /// (the common case) keeps the generated/embedded art.
    pub(crate) cover_override: Option<std::path::PathBuf>,
    /// Circular artwork (artists) vs a square `radius::MD` tile (albums).
    pub(crate) circular: bool,
    /// Every track id the play-overlay plays, in order.
    pub(crate) play_ids: Vec<u32>,
    /// `Some(host)` when every track behind this card streams from that same
    /// remote host (see `views::player::group_remote_source`), shows a cloud
    /// badge next to the title. `None` (a local or mixed-source card) shows
    /// nothing, the unremarked default.
    pub(crate) remote_source: Option<String>,
}

/// One library card, memoized. Artwork (square or circular) with a hover play-overlay, a
/// title, and an optional subtitle. The card body runs `on_open`; only the overlay button
/// plays/pauses this card's context. Mirrors the original's MediaCard split of button = play,
/// body = navigate.
///
/// Memoized because `virtual_grid` re-runs its build closure for every mounted card on every
/// scroll-remount commit (and the whole view re-runs each playback tick); without this, every
/// mounted card rebuilt its artwork subtree + text + overlay closures each time. The version
/// tuple captures everything a card's appearance and its play/open closures depend on; when
/// unchanged, `memo` reuses the mounted card. The id is `spec.key` (unique within the grid),
/// which `memo` also applies as the built card's key, so the inner build sets none. The tuple
/// is nested because `Hash` is only implemented for tuples up to arity 12.
pub(crate) fn media_card(
    s: &State,
    p: &Palette,
    spec: CardSpec,
    card_w: f32,
    scale: f32,
    on_open: impl Fn(&mut State) + 'static,
) -> El {
    use crate::views::queue::theme_token;
    // When this card is the active, playing context the overlay shows a pause glyph.
    let show_pause = s
        .now_playing_id
        .is_some_and(|id| spec.play_ids.contains(&id))
        && s.playing;
    // This card's custom cover animates only while it is the hovered one. Fold it into the memo
    // version so the hovered card rebuilds (swapping the still for the animating image) and reverts
    // on leave; the memo otherwise keys only on static spec fields and would hold the still tile.
    let animate = spec
        .cover_override
        .as_deref()
        .is_some_and(|pp| should_animate_cover(s.hovered_cover.as_deref(), pp));
    let version = (
        (spec.cover_id, spec.play_ids.len(), s.media.art_generation()),
        (theme_token(p), scale.to_bits(), card_w.to_bits()),
        (show_pause, spec.circular, animate),
        (
            spec.title.clone(),
            spec.label.clone(),
            spec.subtitle.clone(),
            spec.subtitle_artist.clone(),
            spec.cover_override.clone(),
            spec.remote_source.clone(),
        ),
        // `AlbumUidRef` is not `Hash`; fold its fields. It only changes a REMOTE card's cover
        // source, but version it anyway so a durable-ref change never serves a stale tile.
        spec.album.map(|a| (a.source_uid, a.album_uid)),
    );
    let key = spec.key.clone();
    rune::memo(key, version, move || {
        media_card_inner(s, p, spec, card_w, scale, show_pause, animate, on_open)
    })
}

/// A card's real build (a `memo` MISS): see [`media_card`] for the memoization and the
/// `spec.key` that keys the result.
#[allow(clippy::too_many_arguments)]
fn media_card_inner(
    s: &State,
    p: &Palette,
    spec: CardSpec,
    card_w: f32,
    scale: f32,
    show_pause: bool,
    animate: bool,
    on_open: impl Fn(&mut State) + 'static,
) -> El {
    note_card_build();
    // Clone the custom-cover path (if any) so the card root can flip `hovered_cover` on hover.
    let hover_path = spec.cover_override.clone();
    // Circular artwork is just a cover with a half-side corner radius.
    let corner = if spec.circular {
        card_w * 0.5
    } else {
        radius::MD
    };
    let overlay_ids = spec.play_ids.clone();

    // The base artwork: a user-uploaded custom cover wins over everything (the
    // old app's "Edit Artwork"); else an artist card draws its avatar and an
    // album card its cover-track art. A circular card blurs its base art either
    // way, so the person silhouette + scrim overlay below still reads on top.
    let base_art = if let Some(path) = &spec.cover_override {
        // A user-uploaded cover is the real photo: show it crisp, clipped to the
        // card shape. No blur + no silhouette overlay (those dress up the seeded
        // avatar); once a real image is set the card reads as a plain photo.
        cover_from_path_animated(s, path, card_w, corner, p, scale, animate)
    } else if spec.circular {
        // Artist avatar: real art, else the artist-seeded generated cover, drawn SOFT so the person
        // silhouette + scrim read on top of it (the look the original's artist cards got from a blur).
        // `artist_cover` bakes the softness into a small UPSCALED texture rather than a live `.blur()`:
        // a per-element blur composites the card to an offscreen render target + blur scratch, and in
        // the VIRTUALIZED grid (100+ cards churned on scroll and exit transitions) Rune's layer-target
        // pool grows to the peak concurrent blur count and never shrinks - ~1 GB of GPU-shared memory
        // per Artists visit (measured: 1.4 GB / 570 MB GPU-shared with the blur, far less without).
        // The upscale IS the blur, with no render target and a fraction of the texture bytes. Guarded
        // by `artists::tests::artist_grid_cards_do_not_live_blur`.
        artist_cover(s, spec.cover_id, &spec.title, card_w, corner, p, scale)
    } else if let Some(album) = spec.album.filter(|_| spec.remote_source.is_some()) {
        // A REMOTE album card: `host.art` has no local file to read for a remote track, so
        // the server renders the album's cover thumbnail, resolved through the same async
        // module (off the UI thread) as every other tile.
        remote_album_cover(s, album, card_w, corner, p, scale)
    } else {
        cover(s, Some(spec.cover_id), card_w, corner, p, scale)
    };
    let mut cover_area = el()
        .key("cover-area")
        .size(card_w, card_w)
        .radius(corner)
        // Clip children to the rounded shape so the blurred artist avatar keeps a
        // crisp circle edge (the blur would otherwise bleed past the circle).
        .clip_rounded(corner)
        .shadow(2.0, 8.0, Color::BLACK.alpha(0.15))
        .child(base_art);
    // Artist cards (circular) overlay a person silhouette over a subtle scrim, so
    // the avatar reads as a profile the way the original's artist cards do; the
    // artwork stays faintly visible behind the glyph. A user-set custom cover is a
    // real photo, so it drops the silhouette + scrim and shows the image cleanly.
    if spec.circular && spec.cover_override.is_none() {
        cover_area = cover_area.child(
            el().key("artist-glyph")
                .size(card_w, card_w)
                .absolute(0.0, 0.0)
                .radius(corner)
                .center()
                .fill(Color::BLACK.alpha(0.35))
                .child(icon(&icons::USER, (card_w * 0.42).round()).color(Color::WHITE.alpha(0.9))),
        );
    }
    let cover_area = cover_area.child(
        // The old app's `opacity-0 group-hover:opacity-100` overlay: ONLY this
        // button plays/pauses; the card body navigates.
        el().key("play-overlay")
            .size(card_w, card_w)
            .absolute(0.0, 0.0)
            .center()
            .group_opacity(0.0, 1.0)
            .child(
                el().key("play-btn")
                    .role("button")
                    .label(t!("player.play").to_string())
                    .focusable(true)
                    .size(PLAY_BTN, PLAY_BTN)
                    .radius(radius::LG)
                    .fill(Color::BLACK.alpha(0.5))
                    .hover(Color::BLACK.alpha(0.3))
                    .cursor(Cursor::Pointer)
                    .center()
                    .on_press(move |st: &mut State| {
                        st.dispatch_play(card_play_command(st.now_playing_id, &overlay_ids));
                    })
                    .child(
                        icon(
                            if show_pause {
                                &icons::PAUSE
                            } else {
                                &icons::PLAY
                            },
                            32.0,
                        )
                        .color(Color::WHITE),
                    ),
            ),
    );

    // Artist (circular) cards center their caption under the avatar, like the
    // original; album (square) cards keep the title left-aligned under the cover.
    let text_align = if spec.circular {
        Align::Center
    } else {
        Align::Start
    };
    let title_el = text(spec.title)
        .font(type_::CARD_TITLE)
        .color(p.fg)
        .align(text_align)
        .group_opacity(1.0, 0.8);
    // An album title wraps up to [`TITLE_LINES`] lines (a shared prefix like
    // "Genshin Impact - ..." must stay distinguishable), then clamps. It takes its
    // NATURAL height, not a reserved two-line box: a one-line title must sit
    // directly above the subtitle with no empty second line between them. The
    // uniform tile height is held by the text column's `min_h` instead (below), so
    // the slack from a short title falls beneath the subtitle. An artist name stays
    // one line.
    let title_el = if spec.circular {
        title_el.truncate()
    } else {
        title_el.max_lines(TITLE_LINES)
    };
    // A local/mixed-source card (the common case) keeps the plain title; only a
    // card whose tracks all stream from one remote host gains the badge, same
    // "local is unremarked" rule as the track-row badge.
    let title_row: El = if let Some(host) = &spec.remote_source {
        row()
            .key("card-title")
            .gap(space::XS)
            .center_y()
            .min_w(0.0)
            .child(title_el.grow(1.0))
            .child(remote_badge_for(&format!("{}-remote", spec.key), host, p))
    } else {
        title_el
    };
    let mut text_col = col()
        .key("card-text")
        .gap(space::XXS)
        .min_w(0.0)
        .child(title_row);
    // Square (album) cards reserve a uniform caption height (two title lines + the
    // subtitle) so every tile in the virtual grid is the same height, whether a
    // title is one line or two. Reserving it here on the whole text block (rather
    // than on the title) is what keeps a one-line title's subtitle tucked right
    // beneath it. Matches `albums::ALBUM_CAPTION_H` (minus the cover→text gap).
    if !spec.circular {
        // Reserve a uniform caption height so tiles in a grid align whether a title is one line or
        // two. Reserve the subtitle line ONLY when there is a subtitle: a grid whose cards carry
        // none (the "More from artist" strip, every card the same artist) would otherwise leave an
        // empty subtitle-sized gap under every title.
        let title_h = TITLE_LINES as f32 * type_::CARD_TITLE.line_height;
        text_col = text_col.min_h(if spec.subtitle.is_some() {
            title_h + space::XXS + type_::CARD_SUBTITLE.line_height
        } else {
            title_h
        });
    }
    if let Some(sub) = spec.subtitle {
        let sub_el = text(sub)
            .font(type_::CARD_SUBTITLE)
            .color(p.text_secondary)
            .truncate()
            .align(text_align);
        // Album cards: link the leading artist name (the subtitle is "Artist · year")
        // to its page; the rest of the card still opens the album. Artist cards leave
        // `subtitle_artist` None (their subtitle is a count), so it stays inert.
        let sub_el = match &spec.subtitle_artist {
            Some(artist) if !artist.is_empty() => {
                crate::views::track_row::link_to_artist(sub_el, artist, p)
            }
            _ => sub_el,
        };
        text_col = text_col.child(sub_el);
    }

    col()
        // No `.key(...)`: the `media_card` wrapper's `memo` applies `spec.key` as this card's
        // key (it would otherwise be replaced anyway).
        .role("button")
        .label(spec.label)
        .focusable(true)
        // A flex item, not a fixed fractional width: wrap at [`MIN_CARD`] (the same
        // threshold `responsive_grid` counts columns by, so the column count agrees),
        // then grow to fill the row. A fixed `card_w` is a float that can't tile the
        // integer container, it rounds a hair too wide and wraps the last column, or
        // too narrow and leaves a thin gap; growing lets the engine distribute the
        // remainder so every window width fills exactly. Capped at `card_w + FILL_SLOP`
        // so a partial last row stays aligned with the full rows above.
        .min_w(grid::MIN_CARD)
        .max_w(card_w + grid::FILL_SLOP)
        .grow(1.0)
        // Cover→text gap only. No bottom padding: it used to stack on top of the
        // grid's row gap, making the space between rows visibly larger than the
        // gap between columns. The grid's own gap now spaces rows and columns alike.
        .gap(space::SM)
        .cursor(Cursor::Pointer)
        .hover_group()
        // Only a card with a custom cover tracks hover (to animate a GIF); others are a no-op.
        .on_hover_change(move |st: &mut State, hov: bool, _tx: &mut rune::Tx| {
            if let Some(path) = hover_path.as_deref() {
                if hov {
                    st.hovered_cover = Some(path.to_path_buf());
                } else if st.hovered_cover.as_deref() == Some(path) {
                    st.hovered_cover = None;
                    st.media.clear_animated();
                }
            }
        })
        .child(cover_area)
        .child(text_col)
        .on_press(on_open)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_active_card_toggles_play_pause_otherwise_plays_from_the_start() {
        assert_eq!(
            card_play_command(Some(6), &[5, 6, 7]),
            Command::TogglePlay,
            "a track of this card is playing → toggle"
        );
        assert_eq!(
            card_play_command(Some(9), &[5, 6, 7]),
            Command::PlayContext {
                ids: vec![5, 6, 7],
                start: 0
            },
            "a different context is playing → play this one from the top"
        );
        assert_eq!(
            card_play_command(None, &[5, 6, 7]),
            Command::PlayContext {
                ids: vec![5, 6, 7],
                start: 0
            },
            "nothing playing → play from the top"
        );
    }
}
