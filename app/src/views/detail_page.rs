//! The shared detail-page hero + Play-All pill, the original Soul Audio Player's
//! `DetailPageLayout` header. Album/artist/genre detail pages all build their
//! header from `detail_hero` (artwork left, eyebrow/title/subtitle/meta/actions
//! right, reflowing to stacked on a narrow pane) and their primary action from
//! `play_all_pill`, so the three pages share one grammar.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use rune::{Color, Cursor, El, Icon, col, el, icon, row, text};
use soul_player_host::Command;

use crate::State;
use crate::covers;
use crate::media::MediaEntity;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::icons;
use crate::views::player::{
    cover, cover_from_path_animated, remote_badge_for, should_animate_cover,
};

/// Large cover on a detail hero (the old app's `w-44`).
pub(crate) const DETAIL_COVER: f32 = 176.0;
/// The genre hero's icon tile (no artwork → a glyph in a muted square).
const ICON_TILE: f32 = 120.0;

/// A hero's artwork: a square album cover, a circular artist avatar, an
/// on-disk image file (a playlist's custom cover), or a muted icon tile
/// (genres carry no art). `Clone` so a cover click can stash the art in
/// `State::cover_viewer` to re-render it full-screen (see `views::cover_viewer`).
#[derive(Clone)]
pub(crate) enum HeroArt {
    /// A cover drawn from a member track id; `circular` clips it to a circle.
    Cover { id: u32, circular: bool },
    /// A circular ARTIST avatar: the cover track's real art if any, else a gradient seeded by the
    /// ARTIST name (`seed`), rendered through the same `ArtistAvatar` request the grid card uses so
    /// an art-less artist shows ONE look on both. Not pressable (no full-screen viewer for an
    /// avatar), but still carries the Edit-Artwork overlay.
    Avatar { cover_id: u32, seed: Option<u64> },
    /// A cover drawn from an image file on disk (a custom artist/album/playlist
    /// cover), rendered via the same path-keyed cache the Playlists list page
    /// uses. `circular` clips it to a circle (a custom artist avatar) so an
    /// overridden artist hero matches its circular grid card.
    Image { path: PathBuf, circular: bool },
    /// A deterministic generated cover from a `seed` (the same seed-art path an art-less
    /// album / artist falls back to), for a page whose subject has no real artwork but is
    /// not a user-settable cover, the Genre detail: a genre is a computed grouping, so its
    /// art is always derived from its name, never stored. Rendered as a full `DETAIL_COVER`
    /// square, unlike the muted [`Icon`](HeroArt::Icon) tile it replaces.
    Generated { seed: u64 },
    /// A centered glyph in a muted `radius::MD` tile.
    Icon(&'static Icon),
}

fn hero_artwork(
    s: &State,
    p: &Palette,
    scale: f32,
    prefix: &str,
    art: HeroArt,
    artwork: Option<ArtworkTarget>,
) -> El {
    match art {
        HeroArt::Cover { id, circular } => {
            let corner = if circular {
                DETAIL_COVER * 0.5
            } else {
                radius::MD
            };
            with_artwork_overlay(
                // Pressing the cover opens it full-screen (`cover_viewer`); the hover PENCIL,
                // a nested button, still opens the editor since rune hit-tests the innermost
                // target. Labeled/focusable so the a11y sweep and keyboard users reach it.
                el().key(format!("{prefix}-cover"))
                    .role("button")
                    .label(t!("artwork.viewCover").to_string())
                    .focusable(true)
                    .size(DETAIL_COVER, DETAIL_COVER)
                    .radius(corner)
                    .clip_rounded(corner)
                    .shadow(4.0, 16.0, Color::BLACK.alpha(0.22))
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State| {
                        crate::open_cover_viewer(s, HeroArt::Cover { id, circular });
                    })
                    .child(cover(s, Some(id), DETAIL_COVER, corner, p, scale)),
                p,
                corner,
                artwork,
            )
        }
        HeroArt::Avatar { cover_id, seed } => {
            // Circular; rendered through the shared `ArtistAvatar` path so it matches the grid card
            // (real art else artist-seeded gradient). No `on_press`/viewer (an avatar gradient has
            // nothing to show full-screen), but it keeps the Edit-Artwork hover overlay.
            let corner = DETAIL_COVER * 0.5;
            with_artwork_overlay(
                el().key(format!("{prefix}-cover"))
                    .size(DETAIL_COVER, DETAIL_COVER)
                    .radius(corner)
                    .clip_rounded(corner)
                    .shadow(4.0, 16.0, Color::BLACK.alpha(0.22))
                    .child(crate::views::player::artist_avatar(
                        s,
                        cover_id,
                        seed,
                        DETAIL_COVER,
                        corner,
                        p,
                        scale,
                    )),
                p,
                corner,
                artwork,
            )
        }
        HeroArt::Image { path, circular } => {
            let corner = if circular {
                DETAIL_COVER * 0.5
            } else {
                radius::MD
            };
            let viewer_path = path.clone();
            let hover_path = path.clone();
            let animate = should_animate_cover(s.hovered_cover.as_deref(), path.as_path());
            with_artwork_overlay(
                el().key(format!("{prefix}-hero-image"))
                    .role("button")
                    .label(t!("artwork.viewCover").to_string())
                    .focusable(true)
                    .size(DETAIL_COVER, DETAIL_COVER)
                    .radius(corner)
                    .clip_rounded(corner)
                    .shadow(4.0, 16.0, Color::BLACK.alpha(0.22))
                    .cursor(Cursor::Pointer)
                    .on_hover_change(move |st: &mut State, hov: bool, _tx: &mut rune::Tx| {
                        if hov {
                            st.hovered_cover = Some(hover_path.clone());
                        } else if st.hovered_cover.as_deref() == Some(hover_path.as_path()) {
                            st.hovered_cover = None;
                            st.media.clear_animated();
                        }
                    })
                    .on_press(move |s: &mut State| {
                        crate::open_cover_viewer(
                            s,
                            HeroArt::Image {
                                path: viewer_path.clone(),
                                circular,
                            },
                        );
                    })
                    .child(cover_from_path_animated(
                        s,
                        &path,
                        DETAIL_COVER,
                        corner,
                        p,
                        scale,
                        animate,
                    )),
                p,
                corner,
                artwork,
            )
        }
        HeroArt::Generated { seed } => with_artwork_overlay(
            el().key(format!("{prefix}-cover"))
                .size(DETAIL_COVER, DETAIL_COVER)
                .radius(radius::MD)
                .clip_rounded(radius::MD)
                .shadow(4.0, 16.0, Color::BLACK.alpha(0.22))
                .child(crate::views::player::generated(
                    s,
                    seed,
                    DETAIL_COVER,
                    radius::MD,
                    p,
                    scale,
                )),
            p,
            radius::MD,
            artwork,
        ),
        HeroArt::Icon(glyph) => el()
            .key(format!("{prefix}-cover"))
            .size(ICON_TILE, ICON_TILE)
            .radius(radius::MD)
            .fill(p.muted)
            .center()
            .child(icon(glyph, (ICON_TILE * 0.5).round()).color(p.text_secondary)),
    }
}

/// Add the Edit/Remove-Artwork hover overlay to a hero cover when the page has an
/// artwork `target` (album + artist pages); a no-op otherwise (genre/playlist). The
/// old Soul Audio Player reveals its "Edit Artwork" affordance ON HOVER over the cover art
/// rather than parking a button in the actions row, so the controls ride a scrim that
/// fades in on hover ([`El::group_opacity`]) while staying keyboard-reachable.
fn with_artwork_overlay(
    container: El,
    p: &Palette,
    corner: f32,
    artwork: Option<ArtworkTarget>,
) -> El {
    match artwork {
        // `.hover_group()` makes the cover track hover so the overlay's
        // `group_opacity` fades in when the pointer is over the cover (the same
        // pattern a grid card uses for its play-overlay); without it the overlay
        // would never leave its rest opacity of 0.
        Some(target) => container
            .hover_group()
            .child(artwork_hover_overlay(p, corner, target)),
        None => container,
    }
}

/// The hover scrim over a hero cover carrying the single Edit-Artwork control
/// (a pencil). Hidden at rest and revealed when the cover is hovered; the control
/// keeps its role/label/focus so the a11y sweep and keyboard users reach it
/// regardless of hover state (same pattern as a card's play-overlay). Removing a
/// cover lives inside the edit dialogue (a trash control), not here, so the hover
/// affordance stays a single clear action.
fn artwork_hover_overlay(p: &Palette, corner: f32, target: ArtworkTarget) -> El {
    el().key(format!("{}-artwork-overlay", target.key_prefix()))
        .size(DETAIL_COVER, DETAIL_COVER)
        .absolute(0.0, 0.0)
        .radius(corner)
        .center()
        .fill(Color::BLACK.alpha(0.5))
        .group_opacity(0.0, 1.0)
        .child(
            row()
                .key(format!("{}-artwork-controls", target.key_prefix()))
                .center()
                .child(edit_artwork_control(p, target)),
        )
}

/// The shared detail header: artwork left, a text block right (eyebrow, title,
/// optional subtitle, a meta line, then `actions`). Reflows to stacked when the
/// pane is too narrow (`flex_wrap`). `prefix` keys the row/cover/meta so each page
/// keeps stable keys (`album-header`, `artist-cover`, …).
///
/// `remote_source` is `Some(host)` when the viewed album/artist/genre's tracks
/// all stream from that same remote host (`views::player::group_remote_source`,
/// read straight off the already-grouped struct), it puts the same cloud badge
/// and "streams from {host}" tooltip the grid cards and track rows show next
/// to the title. `None` (a local or mixed-source group) shows nothing.
#[allow(clippy::too_many_arguments)]
pub(crate) fn detail_hero(
    s: &State,
    p: &Palette,
    scale: f32,
    prefix: &str,
    art: HeroArt,
    eyebrow: String,
    title: String,
    remote_source: Option<String>,
    subtitle: Option<String>,
    // When the subtitle starts with an artist name (the album hero's "Artist . year"), the
    // leading glyphs become a link to that artist. `None` leaves the subtitle plain.
    subtitle_artist: Option<String>,
    meta: String,
    meta_icon: Option<&'static Icon>,
    actions: El,
    artwork: Option<ArtworkTarget>,
    // On a mobile-width pane stack the artwork over the text block (a `col`) instead
    // of side-by-side, so the title/meta get the full narrow width.
    mobile: bool,
) -> El {
    let title_el = text(title).font(type_::DISPLAY).color(p.fg).truncate();
    // A local/mixed-source group (the common case) keeps the plain title; only a
    // group whose tracks all stream from one remote host gains the badge, same
    // "local is unremarked" rule as the grid cards and track rows.
    let title_row: El = if let Some(host) = &remote_source {
        row()
            .key(format!("{prefix}-title"))
            .gap(space::XS)
            .center_y()
            .min_w(0.0)
            .child(title_el.grow(1.0))
            .child(remote_badge_for(&format!("{prefix}-remote"), host, p))
    } else {
        title_el
    };
    let mut info = col()
        .key(format!("{prefix}-meta"))
        .gap(space::XS)
        .grow(1.0)
        .min_w(0.0)
        // Left-align the heading block (eyebrow/title/subtitle/meta/actions) hard
        // against the cover, like the original's detail hero. `center_y()` here was
        // `align-items: center` on a COLUMN, i.e. the CROSS (horizontal) axis, which
        // floated the whole block into the middle of the pane.
        .items_start()
        .child(text(eyebrow).font(type_::SECTION).color(p.text_secondary))
        .child(title_row);
    if let Some(sub) = subtitle {
        let sub_el = text(sub)
            .font(type_::CARD_TITLE)
            .color(p.text_secondary)
            .truncate();
        // Link the leading artist glyphs (the album subtitle is "Artist . year"), leaving
        // the rest plain, so the hero matches the album card's linked artist.
        let sub_el = match &subtitle_artist {
            Some(a) if !a.is_empty() => crate::views::track_row::link_to_artist(sub_el, a, p),
            _ => sub_el,
        };
        info = info.child(sub_el);
    }
    // The meta line (track/duration counts). A `meta_icon` (the clock on
    // duration-bearing pages) sits before the text, like the original's hero.
    let meta_text = text(meta).font(type_::CAPTION).color(p.text_secondary);
    let meta_el: El = match meta_icon {
        Some(ic) => row()
            .key(format!("{prefix}-meta-line"))
            .center_y()
            .gap(space::XS)
            .child(icon(ic, 14.0).color(p.text_secondary))
            .child(meta_text),
        None => meta_text,
    };
    info = info.child(meta_el).child(actions);

    // Desktop: artwork left, text right, reflowing via `flex_wrap`. Mobile: an
    // explicit column (stacked) so the text block always gets the full width
    // rather than being squeezed beside the cover.
    let container = if mobile {
        col()
            .key(format!("{prefix}-header"))
            .gap(space::LG)
            .pb(space::SECTION)
    } else {
        row()
            .key(format!("{prefix}-header"))
            .flex_wrap()
            .gap(space::XL)
            .pb(space::SECTION)
    };
    container
        .child(hero_artwork(s, p, scale, prefix, art, artwork))
        .child(info)
}

/// The "Play All" pill (the old app's `rounded-full px-6 py-3` filled Play
/// button), plays `ids` from the top. `key` keeps each page's stable key
/// (`album-play-all`, `artist-play-all`, `genre-play-all`).
pub(crate) fn play_all_pill(key: &str, ids: Vec<u32>, p: &Palette) -> El {
    el().key(key.to_string())
        .role("button")
        .label(t!("album.playAll").to_string())
        .focusable(true)
        .px(space::XL)
        .py(space::MD)
        .radius(radius::FULL)
        .fill(p.primary)
        .cursor(Cursor::Pointer)
        .hover(p.bg.alpha(fx::HOVER_FILL))
        .press(p.bg.alpha(fx::PRESS_FILL))
        .on_press(move |st: &mut State| {
            st.play_context(ids.clone(), 0);
        })
        .child(
            row()
                .gap(space::SM)
                .center_y()
                .child(icon(&icons::PLAY, 20.0).color(p.bg))
                .child(text(t!("album.playAll").to_string()).color(p.bg)),
        )
}

/// The size of the circular [`enqueue_all_button`] (roughly the old app's
/// secondary icon button, matched to sit comfortably beside the Play All pill).
const ENQUEUE_ALL_BTN: f32 = 44.0;

/// The secondary "add to queue" icon button beside Play All (the old app's
/// muted circular button next to its Play button): enqueues every one of
/// `ids`, in order, onto the override queue (the same queue the `+` button on
/// a Tracks row sends a single track to), just for a whole
/// album/artist/genre/playlist at once. `key` keeps each call site's stable
/// key.
pub(crate) fn enqueue_all_button(key: &str, ids: Vec<u32>, p: &Palette) -> El {
    el().key(key.to_string())
        .role("button")
        .label(t!("library.addToQueue").to_string())
        .focusable(true)
        .size(ENQUEUE_ALL_BTN, ENQUEUE_ALL_BTN)
        .center()
        .radius(radius::FULL)
        .fill(p.muted)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .child(icon(&icons::LIST_PLUS, 18.0).color(p.text_secondary))
        .on_press(move |st: &mut State| {
            for &id in &ids {
                st.host.send(Command::Enqueue(id));
            }
        })
}

/// Play All plus the secondary "add to queue" button beside it: the shared
/// hero actions row for the album/artist/genre detail pages (the playlist
/// page builds its own richer action row, since it also carries rename/
/// delete/cover controls, but includes the same [`enqueue_all_button`]).
/// `play_key` is the page's stable Play All key (`album-play-all`, …); the
/// enqueue button shares one key (`detail-enqueue-all`) across pages, since
/// only one detail page is ever on screen at a time.
pub(crate) fn detail_actions(play_key: &str, ids: Vec<u32>, p: &Palette) -> El {
    row()
        .key(format!("{play_key}-actions"))
        .gap(space::SM)
        .center_y()
        // Wrap the Enqueue-All button below the Play-All pill when the hero's text column
        // is pinched narrow (a short-named subject, e.g. a genre, doesn't widen the column
        // enough to push the whole block below the artwork on a mobile pane), so the row
        // never runs off-window. On a roomy pane both sit on one line, unchanged.
        .flex_wrap()
        .child(play_all_pill(play_key, ids.clone(), p))
        .child(enqueue_all_button("detail-enqueue-all", ids, p))
}

/// Side of the circular Edit/Remove-Artwork icon buttons (matches
/// [`ENQUEUE_ALL_BTN`] so they sit evenly beside it in the hero actions row).
const ARTWORK_BTN: f32 = ENQUEUE_ALL_BTN;

/// Which entity an "Edit Artwork" control sets a custom cover for: an album by
/// its durable identity ([`crate::covers::AlbumIdentity`], so two same-title
/// editions keep separate covers), an artist by name. Both survive the track-id
/// re-mint every rescan does.
#[derive(Clone)]
pub(crate) enum ArtworkTarget {
    Album(crate::covers::AlbumIdentity),
    Artist(String),
    /// A playlist's custom cover, stored by the `PlaylistStore` (not the `CoverStore`), so
    /// a playlist edits its artwork through the same hover-pencil + crop flow as an album.
    Playlist(crate::playlists::PlaylistId),
}

impl ArtworkTarget {
    /// This target's current custom-cover path, if one is set and the file
    /// still exists ([`crate::covers::CoverStore`] returns `None` for a
    /// vanished file). `pub(crate)` so the crop dialogue
    /// (`views::artwork_crop`) can invalidate the art cache for the same
    /// old/new paths this control does.
    pub(crate) fn cover_path(&self, s: &State) -> Option<PathBuf> {
        match self {
            ArtworkTarget::Album(id) => s.media.custom_path(&entity_of_album(id)),
            ArtworkTarget::Artist(name) => s.media.custom_path(&MediaEntity::Artist(name.clone())),
            ArtworkTarget::Playlist(id) => s.playlists.custom_cover_path(*id),
        }
    }

    /// Apply `src` as this target's custom cover (validated + copied by the
    /// store). Returns whether it applied. `pub(crate)` so the crop dialogue
    /// (`views::artwork_crop`) can store the CROPPED temp PNG the same way.
    pub(crate) fn set_cover(&self, s: &mut State, src: &Path) -> bool {
        match self {
            ArtworkTarget::Album(id) => s.media.set_custom(entity_of_album(id), src),
            ArtworkTarget::Artist(name) => {
                s.media.set_custom(MediaEntity::Artist(name.clone()), src)
            }
            ArtworkTarget::Playlist(id) => s.playlists.set_custom_cover(*id, src),
        }
    }

    /// Clear this target's custom cover.
    pub(crate) fn clear_cover(&self, s: &mut State) {
        match self {
            ArtworkTarget::Album(id) => s.media.clear_custom(entity_of_album(id)),
            ArtworkTarget::Artist(name) => {
                s.media.clear_custom(MediaEntity::Artist(name.clone()));
            }
            ArtworkTarget::Playlist(id) => s.playlists.clear_custom_cover(*id),
        }
    }

    /// The element-key prefix (`"album"`/`"artist"`/`"playlist"`) its controls key under,
    /// so each page keeps a stable key (`album-edit-artwork`, …).
    fn key_prefix(&self) -> &'static str {
        match self {
            ArtworkTarget::Album(_) => "album",
            ArtworkTarget::Artist(_) => "artist",
            ArtworkTarget::Playlist(_) => "playlist",
        }
    }

    /// Whether this target's crop frame is a CIRCLE (an artist avatar) rather
    /// than a SQUARE (an album cover), matches how each kind renders
    /// everywhere else (artist heroes/cards clip to a circle, albums to a
    /// rounded square).
    pub(crate) fn is_circular(&self) -> bool {
        matches!(self, ArtworkTarget::Artist(_))
    }
}

/// Map the app's album identity (durable uid, or an ephemeral path key) to core's `AlbumKey`.
pub(crate) fn entity_of_album(id: &covers::AlbumIdentity) -> soul_player_host::media::MediaEntity {
    use soul_player_host::media::{AlbumKey, MediaEntity};
    let key = match id {
        covers::AlbumIdentity::Uid {
            source_uid,
            album_uid,
        } => AlbumKey::Uid {
            source_uid: *source_uid,
            album_uid: *album_uid,
        },
        covers::AlbumIdentity::Path(k) => AlbumKey::Path(k.clone()),
    };
    MediaEntity::Album(key)
}

/// An in-progress "Edit Artwork" crop (the old Soul Audio Player's cover-crop step):
/// the picked source image plus the live pan/zoom the user is applying to it
/// behind the fixed frame. `Some` in [`crate::State::artwork_crop`] opens the
/// crop dialogue ([`crate::views::artwork_crop::overlay`]); confirming crops the
/// source to a square and stores it (non-destructively) as `target`'s custom
/// cover, cancelling drops it. `scale` maps source pixels to displayed points
/// (`disp = src * scale`) and `offset` pans the image within the frame, in
/// points, clamped so the image always covers the frame.
pub(crate) struct ArtworkCrop {
    /// Which album/artist this crop sets the cover for.
    pub target: ArtworkTarget,
    /// The absolute path to the picked source image (any decodable format).
    pub source: PathBuf,
    /// The source image's pixel dimensions (read once, cheaply, at pick time
    /// via `image::image_dimensions`).
    pub src_w: u32,
    pub src_h: u32,
    /// Source-pixels → displayed-points factor. Starts at the cover scale
    /// (`FRAME / min(src_w, src_h)`) so the image fills the frame; the zoom
    /// buttons multiply/divide it.
    pub scale: f32,
    /// Pan of the image's centre from the frame's centre, in points. Clamped so
    /// the displayed image always covers the frame on both axes.
    pub offset: (f32, f32),
}

/// A circular icon button in the hero actions row, [`ARTWORK_BTN`] wide, muted
/// like [`enqueue_all_button`]. Shared shape for the Edit/Remove-Artwork
/// controls.
fn artwork_btn(key: String, label: String, glyph: &'static Icon, p: &Palette) -> El {
    el().key(key)
        .role("button")
        .label(label.clone())
        .help(label)
        .focusable(true)
        .size(ARTWORK_BTN, ARTWORK_BTN)
        .center()
        .radius(radius::FULL)
        .fill(p.muted)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .child(icon(glyph, 18.0).color(p.text_secondary))
}

/// The hero's "Edit Artwork" control (a pencil): opens the MANAGE dialogue
/// ([`crate::views::artwork_crop::overlay`]'s select state) for `target`, where
/// the user can Change the cover (pick an image, then the crop step) or, when one
/// is already set, Delete it. The file pick, crop, and non-destructive store all
/// live in the dialogue, not here.
fn edit_artwork_control(p: &Palette, target: ArtworkTarget) -> El {
    artwork_btn(
        format!("{}-edit-artwork", target.key_prefix()),
        t!("artwork.edit").to_string(),
        &icons::PENCIL,
        p,
    )
    .on_press(move |s: &mut State| {
        s.artwork_edit = Some(target.clone());
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn album_identity_maps_to_core_album_key() {
        use soul_player_host::media::{AlbumKey, MediaEntity};
        let uid = covers::AlbumIdentity::Uid {
            source_uid: 0xABCD,
            album_uid: 7,
        };
        assert_eq!(
            entity_of_album(&uid),
            MediaEntity::Album(AlbumKey::Uid {
                source_uid: 0xABCD,
                album_uid: 7
            })
        );
        let path = covers::AlbumIdentity::new("Artist/Album".into());
        match entity_of_album(&path) {
            MediaEntity::Album(AlbumKey::Path(k)) => assert_eq!(k, "Artist/Album"),
            _ => panic!("ephemeral identity must map to AlbumKey::Path"),
        }
    }
}
