//! The **one** themed context menu: a popover (not the native OS menu, which shows icons on
//! macOS only and does not exist on Linux) opened by right-clicking a track row (or its hover
//! "more" ⋯ button) AND by right-clicking an album, artist, or playlist grid card. Icon + label
//! rows grouped with separators; the items and what they act on are branched by [`MenuTarget`].
//! Mounted at the window root from `main.rs`'s `view`, like `views::add_to_playlist`.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::rc::Rc;

use rune::{Align, Cursor, El, Icon, Side, col, el, icon, row, text};
use soul_player_host::{Command, TrackLocator};

use crate::covers::AlbumIdentity;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::detail_page::ArtworkTarget;
use crate::views::icons;
use crate::{AlbumRef, State};

/// One menu row: a stable `id` (also the element-key suffix and the `run_item` selector),
/// the localized `label`, and the leading `icon`.
pub(crate) struct MenuItem {
    pub id: &'static str,
    pub label: String,
    pub icon: &'static Icon,
}

/// A menu entry: a pickable item or a group separator.
pub(crate) enum Entry {
    Item(MenuItem),
    Separator,
}

fn item(id: &'static str, label: String, icon: &'static Icon) -> Entry {
    Entry::Item(MenuItem { id, label, icon })
}

/// The Play / (Shuffle) / Play next / Add to queue group every target leads with. `shuffle` adds
/// the Shuffle item, for targets with a multi-track context to shuffle (album / artist / playlist);
/// a single track has nothing to shuffle, so its menu omits it.
fn playback_group(shuffle: bool) -> Vec<Entry> {
    let mut group = vec![item("play", t!("player.play").to_string(), &icons::PLAY)];
    if shuffle {
        group.push(item(
            "shuffle",
            t!("player.shuffle").to_string(),
            &icons::SHUFFLE,
        ));
    }
    group.push(item(
        "play-next",
        t!("library.playNext").to_string(),
        &icons::LIST_START,
    ));
    group.push(item(
        "enqueue",
        t!("library.addToQueue").to_string(),
        &icons::LIST_END,
    ));
    group.push(item(
        "start-radio",
        t!("library.startRadio").to_string(),
        &icons::RADIO,
    ));
    group
}

fn add_to_playlist_item() -> Entry {
    item(
        "add-to-playlist",
        t!("playlists.addTo").to_string(),
        &icons::LIST_PLUS,
    )
}

fn go_to_artist_item() -> Entry {
    item(
        "go-to-artist",
        t!("track.goToArtist").to_string(),
        &icons::USER,
    )
}

fn open_folder_item() -> Entry {
    item("open-folder", reveal_label(), &icons::FOLDER)
}

fn edit_artwork_item() -> Entry {
    item(
        "edit-artwork",
        t!("artwork.edit").to_string(),
        &icons::PALETTE,
    )
}

/// Flatten `groups`, inserting a separator between consecutive (non-empty) groups only, so there
/// is never a leading, trailing, or doubled separator when a group is gated away.
fn flatten(groups: Vec<Vec<Entry>>) -> Vec<Entry> {
    let mut out = Vec::new();
    for group in groups.into_iter().filter(|g| !g.is_empty()) {
        if !out.is_empty() {
            out.push(Entry::Separator);
        }
        out.extend(group);
    }
    out
}

/// A track's menu: playback, Add to playlist, navigation (Go to artist / album, each only when
/// the track carries that metadata), then the file group (Open containing folder), OMITTED for a
/// remote track.
fn track_menu_items(
    remote: bool,
    has_artist: bool,
    has_album: bool,
    album_hidden: Option<bool>,
) -> Vec<Entry> {
    let mut nav = Vec::new();
    if has_artist {
        nav.push(go_to_artist_item());
    }
    if has_album {
        nav.push(item(
            "go-to-album",
            t!("track.goToAlbum").to_string(),
            &icons::DISC,
        ));
    }
    // "Hide from album" / "Show in album", only on the album detail page (where
    // `album_hidden` is `Some(..)`); its own group, between navigation and the
    // file group, mirroring Spotify's placement.
    let hide = match album_hidden {
        Some(false) => vec![item(
            "hide-from-album",
            t!("track.hideFromAlbum").to_string(),
            &icons::EYE_OFF,
        )],
        Some(true) => vec![item(
            "show-in-album",
            t!("track.showInAlbum").to_string(),
            &icons::EYE,
        )],
        None => Vec::new(),
    };
    let folder = if remote {
        Vec::new()
    } else {
        vec![open_folder_item()]
    };
    flatten(vec![
        playback_group(false),
        vec![add_to_playlist_item()],
        nav,
        hide,
        folder,
    ])
}

/// An album's menu: playback, Add to playlist, Go to artist (when known), Open folder (local
/// albums only), Edit artwork. Clicking the card itself already opens the album, so there is no
/// Go to album item.
fn album_menu_items(remote: bool, has_artist: bool, can_edit_artwork: bool) -> Vec<Entry> {
    let nav = if has_artist {
        vec![go_to_artist_item()]
    } else {
        Vec::new()
    };
    let folder = if remote {
        Vec::new()
    } else {
        vec![open_folder_item()]
    };
    // A title-only (unlocated) album is shared by every same-title album, so there is no
    // single artwork to edit.
    let artwork = if can_edit_artwork {
        vec![edit_artwork_item()]
    } else {
        Vec::new()
    };
    flatten(vec![
        playback_group(true),
        vec![add_to_playlist_item()],
        nav,
        folder,
        artwork,
    ])
}

/// An artist's menu: playback, Add to playlist, Edit artwork. No Open folder (an artist spans
/// many folders) and no Go to artist (clicking the card already opens the artist).
fn artist_menu_items() -> Vec<Entry> {
    flatten(vec![
        playback_group(true),
        vec![add_to_playlist_item()],
        vec![edit_artwork_item()],
    ])
}

/// A playlist's menu: playback plus Add to playlist (copy its tracks into another playlist).
/// Shuffle, Rename, and Delete are follow-ups that need their own labels and flows.
fn playlist_menu_items() -> Vec<Entry> {
    flatten(vec![playback_group(true), vec![add_to_playlist_item()]])
}

/// The menu entries for `target`, in canonical order.
fn menu_items(target: &MenuTarget) -> Vec<Entry> {
    match target {
        MenuTarget::Track {
            remote,
            artist,
            album,
            album_hidden,
            ..
        } => track_menu_items(*remote, artist.is_some(), album.is_some(), *album_hidden),
        MenuTarget::Album {
            remote,
            artist,
            identity,
            ..
        } => album_menu_items(*remote, artist.is_some(), identity.is_located()),
        MenuTarget::Artist { .. } => artist_menu_items(),
        MenuTarget::Playlist { .. } => playlist_menu_items(),
    }
}

/// The folder to reveal for a track: the PARENT directory of its local file, or `None` when
/// the track is remote / has no resolved local path. Pure, so it is unit-tested apart from
/// the side-effecting `open::that`.
fn containing_folder(locator: Option<TrackLocator>) -> Option<PathBuf> {
    match locator {
        // `path` is the on-disk file path as a string; its parent is the folder to reveal.
        Some(TrackLocator::Local { path }) => std::path::Path::new(&path)
            .parent()
            .map(std::path::Path::to_path_buf),
        _ => None,
    }
}

/// The platform-adapted "open containing folder" label (VS Code's convention): Windows
/// "Reveal in File Explorer", macOS "Show in Finder", Linux "Open containing folder".
fn reveal_label() -> String {
    #[cfg(target_os = "windows")]
    {
        t!("track.openFolder.windows").to_string()
    }
    #[cfg(target_os = "macos")]
    {
        t!("track.openFolder.macos").to_string()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        t!("track.openFolder.linux").to_string()
    }
}

/// Where an open menu is anchored.
pub(crate) enum MenuAnchor {
    /// Drops under an element (the ⋯ button); rune auto-flips/clamps it to the window.
    Below(String),
    /// Opens at a window point (a right-click location).
    At(f32, f32),
}

/// What an open menu acts on, captured when it opens so a row's `on_press` carries only its
/// item id. `ids` is the play context (the whole list for a track; the album/artist/playlist's
/// tracks otherwise).
#[derive(Clone)]
pub(crate) enum MenuTarget {
    Track {
        id: u32,
        ids: Rc<[u32]>,
        start: u32,
        remote: bool,
        artist: Option<String>,
        album: Option<AlbumRef>,
        /// The track's "hidden from album" state when this menu was opened from the
        /// album detail page, else `None`: `None` shows no hide/show item (every
        /// other surface), `Some(false)` shows "Hide from album", `Some(true)"`
        /// shows "Show in album". See [`crate::views::track_row::TrackRow`].
        album_hidden: Option<bool>,
    },
    Album {
        ids: Rc<[u32]>,
        artist: Option<String>,
        remote: bool,
        identity: AlbumIdentity,
    },
    Artist {
        ids: Rc<[u32]>,
        name: String,
    },
    Playlist {
        ids: Rc<[u32]>,
    },
}

impl MenuTarget {
    /// The play context: the tracks Play / Play next / Add to queue act on.
    fn ids(&self) -> &Rc<[u32]> {
        match self {
            MenuTarget::Track { ids, .. }
            | MenuTarget::Album { ids, .. }
            | MenuTarget::Artist { ids, .. }
            | MenuTarget::Playlist { ids } => ids,
        }
    }

    /// The track this menu is for, if it is a track menu (test helper).
    #[cfg(test)]
    pub(crate) fn track_id(&self) -> Option<u32> {
        match self {
            MenuTarget::Track { id, .. } => Some(*id),
            _ => None,
        }
    }
}

/// An open context menu: where it sits and what it acts on.
pub(crate) struct TrackMenu {
    pub anchor: MenuAnchor,
    pub target: MenuTarget,
}

/// Open the menu, replacing any already-open one.
pub(crate) fn open_track_menu(s: &mut State, menu: TrackMenu) {
    s.track_menu = Some(menu);
}

/// Close the menu (an item pick, an outside press / scroll, or Escape).
pub(crate) fn close_track_menu(s: &mut State) {
    s.track_menu = None;
}

/// The key of the 0-size point element [`overlay`] renders for an `At` anchor, so a single
/// `.anchored_fit` path positions and clamps both anchor kinds.
const POINT_ANCHOR: &str = "track-menu-point";

/// The root-mounted overlay: `None` when closed. Just the themed panel (dismissal is the panel's
/// own `on_any_press`, no backdrop), anchored under the ⋯ button / card or at the right-click
/// point (via a 0-size point element, so rune's `anchored_fit` flips/clamps it to the window
/// either way).
pub(crate) fn overlay(s: &State, p: &Palette) -> Option<El> {
    let menu = s.track_menu.as_ref()?;
    let (anchor_key, point): (String, Option<El>) = match &menu.anchor {
        MenuAnchor::Below(key) => (key.clone(), None),
        MenuAnchor::At(x, y) => (
            POINT_ANCHOR.to_string(),
            Some(el().key(POINT_ANCHOR).absolute(*x, *y).size(0.0, 0.0)),
        ),
    };

    let mut panel = col()
        .key("track-menu")
        .anchored_fit(anchor_key, Side::Bottom, Align::Start, 4.0)
        // Draw at WINDOW scale, not the anchor's zoom. The ⋯ button / card lives inside the
        // content pane (drawn at the content zoom), so without this the content-anchored menu
        // inflated to the content zoom while a right-click menu (anchored to a root-mounted
        // point) stayed at window scale: the same menu came out two different sizes. A context
        // menu tracks the OS/window scale, never the zoom of what it was opened from.
        .anchored_unscaled()
        // Dismiss-AND-propagate: `on_any_press` observes any button going down (before normal
        // dispatch) WITHOUT consuming it or taking the hit, so a press OUTSIDE the panel closes
        // the menu AND still reaches whatever is under it (sidebar Play, another row, a transport
        // button) in one click. A press INSIDE is left alone: items handle their own clicks and a
        // gap press is a no-op. This is the hook rune added as `El::on_any_press`
        // (anomalyco/rune#2090; we requested it as #2947), the reason for the rune pin bump.
        .on_any_press(
            |st: &mut State,
             _btn: rune::PointerButton,
             p: rune::PointerEvent,
             _tx: &mut rune::Tx| {
                if p.x < 0.0 || p.y < 0.0 || p.x > p.w || p.y > p.h {
                    close_track_menu(st);
                }
            },
        )
        .focus_group()
        .fill(p.card)
        .radius(radius::MD)
        .border_sides([1.0, 1.0, 1.0, 1.0], p.border)
        .padding(space::XXS)
        .gap(space::XXS)
        .min_w(220.0)
        .min_h(0.0);

    for (i, entry) in menu_items(&menu.target).into_iter().enumerate() {
        panel = panel.child(match entry {
            Entry::Separator => el()
                .key(format!("track-menu-sep-{i}"))
                .w_full()
                .h(1.0)
                .my(space::XXS)
                .fill(p.border),
            Entry::Item(m) => {
                let id = m.id;
                row()
                    .key(format!("track-menu-{id}"))
                    .role("button")
                    .label(m.label.clone())
                    .focusable(true)
                    .w_full()
                    .center_y()
                    .gap(space::SM)
                    .px(space::MD)
                    .py(space::SM)
                    .radius(radius::SM)
                    .cursor(Cursor::Pointer)
                    .hover(p.fg.alpha(fx::HOVER))
                    .press(p.fg.alpha(fx::PRESS))
                    .child(icon(m.icon, 16.0).color(p.text_secondary))
                    .child(text(m.label).font(type_::ITEM).color(p.fg))
                    .on_press(move |st: &mut State| {
                        run_item(st, id);
                        close_track_menu(st);
                    })
            }
        });
    }

    // NO blocking scrim: a full-window catcher on top would swallow the next click, so a
    // click could not reach (and act on) what is under it. Instead the click PROPAGATES and
    // the menu closes from what the click lands on: a row/card (left-click acts + closes,
    // right-click opens that item's menu), the sidebar / nav (closes + navigates), a menu
    // item, Escape, and, for a press on dead space that nothing else handles, the root-level
    // catch `view` mounts only while a menu is open. The wrapper has no fill and no handler,
    // so it is not a hit target and never blocks the content beneath it.
    let mut root = el()
        .key("track-menu-overlay")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full();
    if let Some(point) = point {
        root = root.child(point);
    }
    Some(root.child(panel))
}

/// Append each of `ids` to the queue (order preserved).
fn enqueue_all(st: &mut State, ids: &[u32]) {
    for &i in ids {
        st.host.send(Command::Enqueue(i));
    }
}

/// Queue each of `ids` to play next, in order: `PlayNext` inserts at the front of upcoming, so
/// send them in REVERSE and the list ends up right after the current track in `ids` order.
fn play_next_all(st: &mut State, ids: &[u32]) {
    for &i in ids.iter().rev() {
        st.host.send(Command::PlayNext(i));
    }
}

/// Dispatch the picked item against the currently-open menu, reading its [`MenuTarget`] off
/// `State::track_menu`. A no-op if the menu already closed. The target is cloned out first so the
/// rest can borrow `st` mutably.
fn run_item(st: &mut State, id: &str) {
    let Some(target) = st.track_menu.as_ref().map(|m| m.target.clone()) else {
        return;
    };
    let ids = target.ids().clone();
    match id {
        "play" => match &target {
            // A specific track: seat the exact track even under shuffle (see
            // `play_track_in_context`). An entity (album/artist/playlist): play from the top.
            MenuTarget::Track { start, .. } => st.play_track_in_context(ids.to_vec(), *start),
            _ => st.play_context(ids.to_vec(), 0),
        },
        "shuffle" => {
            st.play_shuffled(ids.to_vec());
        }
        "play-next" => {
            // Core's `play_next` only buffers onto the manual band; from a full stop it would
            // leave the song queued but silent. Start the first queued track if idle.
            let was_idle = st.now_playing_id.is_none();
            match &target {
                MenuTarget::Track { id, .. } => st.host.send(Command::PlayNext(*id)),
                _ => play_next_all(st, &ids),
            }
            if was_idle {
                st.host.send(Command::PlayUpcoming(1));
            }
        }
        "enqueue" => {
            // Same as "play-next": begin playback of the first queued track when idle, so
            // "Add to queue" from a dead stop is not silently inert.
            let was_idle = st.now_playing_id.is_none();
            match &target {
                MenuTarget::Track { id, .. } => st.host.send(Command::Enqueue(*id)),
                _ => enqueue_all(st, &ids),
            }
            if was_idle {
                st.host.send(Command::PlayUpcoming(1));
            }
        }
        "start-radio" => {
            // Seed an on-demand radio: from the clicked track itself, or from an
            // album/artist/playlist's tracks. Ends any current context + radio.
            let seed = match &target {
                MenuTarget::Track { id, .. } => vec![*id],
                _ => ids.to_vec(),
            };
            st.start_radio_from(seed);
        }
        "add-to-playlist" => match &target {
            MenuTarget::Track { id, .. } => crate::open_add_to_playlist(st, *id),
            MenuTarget::Album { .. } | MenuTarget::Artist { .. } | MenuTarget::Playlist { .. } => {
                crate::open_add_to_playlist_many(st, ids.to_vec());
            }
        },
        "go-to-artist" => {
            let artist = match &target {
                MenuTarget::Track { artist, .. } | MenuTarget::Album { artist, .. } => {
                    artist.clone()
                }
                _ => None,
            };
            if let Some(a) = artist {
                crate::navigate_to(st, crate::Route::Artist, None, Some(a), None, None);
            }
        }
        "go-to-album" => {
            if let MenuTarget::Track { album: Some(a), .. } = &target {
                let a = a.clone();
                crate::navigate_to(st, crate::Route::Album, Some(a), None, None, None);
            }
        }
        "hide-from-album" => {
            if let MenuTarget::Track { id, .. } = &target {
                st.toggle_album_hidden(*id, true);
            }
        }
        "show-in-album" => {
            if let MenuTarget::Track { id, .. } = &target {
                st.toggle_album_hidden(*id, false);
            }
        }
        "open-folder" => {
            // The track (or the album's first track) whose PARENT folder to reveal.
            let tid = match &target {
                MenuTarget::Track { id, .. } => Some(*id),
                MenuTarget::Album { .. } => ids.first().copied(),
                _ => None,
            };
            // Resolve the durable local path off the host and reveal off the UI thread
            // (launching the file manager can block), the same pattern Settings "Open logs
            // folder" uses. A remote / unresolved track yields `None` and no-ops.
            if let Some(dir) = tid.and_then(|t| containing_folder(st.host.locator_of(t))) {
                std::thread::spawn(move || {
                    if let Err(e) = open::that(&dir) {
                        tracing::error!("open containing folder failed: {e}");
                    }
                });
            }
        }
        "edit-artwork" => match &target {
            MenuTarget::Album { identity, .. } if identity.is_located() => {
                st.artwork_edit = Some(ArtworkTarget::Album(identity.clone()));
            }
            MenuTarget::Artist { name, .. } => {
                st.artwork_edit = Some(ArtworkTarget::Artist(name.clone()));
            }
            _ => {}
        },
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item_ids(entries: &[Entry]) -> Vec<&'static str> {
        entries
            .iter()
            .filter_map(|e| match e {
                Entry::Item(m) => Some(m.id),
                Entry::Separator => None,
            })
            .collect()
    }

    /// A local track with full metadata shows every item, in canonical order. Off the
    /// album detail page (`album_hidden = None`) there is no hide/show item.
    #[test]
    fn local_track_shows_the_full_menu_in_order() {
        assert_eq!(
            item_ids(&track_menu_items(false, true, true, None)),
            vec![
                "play",
                "play-next",
                "enqueue",
                "start-radio",
                "add-to-playlist",
                "go-to-artist",
                "go-to-album",
                "open-folder",
            ],
        );
    }

    /// A remote / streaming track hides the file-ops group (there is no local file).
    #[test]
    fn remote_track_hides_open_folder() {
        let items = item_ids(&track_menu_items(true, true, true, None));
        assert!(
            !items.contains(&"open-folder"),
            "no file ops on a remote track"
        );
        assert!(items.contains(&"play") && items.contains(&"add-to-playlist"));
    }

    /// Navigation items appear only when the track carries that metadata.
    #[test]
    fn navigation_items_follow_metadata() {
        assert!(!item_ids(&track_menu_items(false, false, true, None)).contains(&"go-to-artist"));
        assert!(!item_ids(&track_menu_items(false, true, false, None)).contains(&"go-to-album"));
    }

    /// Only an album-detail track menu (`album_hidden = Some(..)`) carries the
    /// hide/show item, and it is exactly one of the two: "Hide from album" for a
    /// visible row, "Show in album" for a hidden one. Every other surface (`None`)
    /// has neither.
    #[test]
    fn hide_show_item_only_on_album_detail_and_reflects_state() {
        let off_album = item_ids(&track_menu_items(false, true, true, None));
        assert!(!off_album.contains(&"hide-from-album") && !off_album.contains(&"show-in-album"));

        let visible = item_ids(&track_menu_items(false, true, true, Some(false)));
        assert!(
            visible.contains(&"hide-from-album") && !visible.contains(&"show-in-album"),
            "a visible album row offers Hide, not Show: {visible:?}"
        );

        let hidden = item_ids(&track_menu_items(false, true, true, Some(true)));
        assert!(
            hidden.contains(&"show-in-album") && !hidden.contains(&"hide-from-album"),
            "a hidden album row offers Show, not Hide: {hidden:?}"
        );
    }

    /// The album menu: playback, add-to-playlist, go-to-artist, open-folder, edit-artwork. No
    /// go-to-album (the card click already opens it).
    #[test]
    fn album_menu_has_entity_actions_and_no_go_to_album() {
        let items = item_ids(&album_menu_items(false, true, true));
        assert_eq!(
            items,
            vec![
                "play",
                "shuffle",
                "play-next",
                "enqueue",
                "start-radio",
                "add-to-playlist",
                "go-to-artist",
                "open-folder",
                "edit-artwork",
            ],
        );
        // A remote album hides Open folder; no artist hides Go to artist; an unlocated
        // (shared-title) album hides Edit artwork.
        assert!(!item_ids(&album_menu_items(true, true, true)).contains(&"open-folder"));
        assert!(!item_ids(&album_menu_items(false, false, true)).contains(&"go-to-artist"));
        assert!(!item_ids(&album_menu_items(false, true, false)).contains(&"edit-artwork"));
    }

    /// The artist menu has playback + add-to-playlist + edit-artwork, no file/nav items.
    #[test]
    fn artist_menu_has_playback_and_artwork() {
        let items = item_ids(&artist_menu_items());
        assert_eq!(
            items,
            vec![
                "play",
                "shuffle",
                "play-next",
                "enqueue",
                "start-radio",
                "add-to-playlist",
                "edit-artwork"
            ],
        );
        assert!(!items.contains(&"open-folder") && !items.contains(&"go-to-artist"));
    }

    /// The playlist menu is playback plus add-to-playlist.
    #[test]
    fn playlist_menu_has_playback_and_add_to_playlist() {
        assert_eq!(
            item_ids(&playlist_menu_items()),
            vec![
                "play",
                "shuffle",
                "play-next",
                "enqueue",
                "start-radio",
                "add-to-playlist"
            ],
        );
    }

    /// Shuffle leads the menu (right after Play) for every multi-track target, and never appears
    /// on a single track (which has nothing to shuffle).
    #[test]
    fn shuffle_is_on_entity_menus_after_play_and_not_on_tracks() {
        assert_eq!(
            &item_ids(&album_menu_items(false, true, true))[..2],
            ["play", "shuffle"]
        );
        assert_eq!(&item_ids(&artist_menu_items())[..2], ["play", "shuffle"]);
        assert_eq!(&item_ids(&playlist_menu_items())[..2], ["play", "shuffle"]);
        assert!(!item_ids(&track_menu_items(false, true, true, None)).contains(&"shuffle"));
    }

    /// Picking Shuffle on an entity menu sends `PlayShuffled` with that entity's context ids (the
    /// backend turns shuffle on and opens on a seed-chosen track).
    #[test]
    fn shuffle_item_sends_play_shuffled_with_the_context_ids() {
        let mut s = State::new(soul_player_host::PlayerHandle::recording());
        open_track_menu(
            &mut s,
            TrackMenu {
                anchor: MenuAnchor::At(0.0, 0.0),
                target: MenuTarget::Playlist {
                    ids: vec![5, 9, 7].into(),
                },
            },
        );
        run_item(&mut s, "shuffle");
        assert_eq!(
            s.host.recorded_commands(),
            // A new (shuffled) context resets the queue first, then plays shuffled.
            vec![
                Command::ClearQueue,
                Command::PlayShuffled { ids: vec![5, 9, 7] }
            ],
        );
    }

    /// "Add to queue" / "Play next" from a dead stop (nothing playing) begins playback of the
    /// first queued track instead of silently buffering it: core's enqueue only buffers, so the
    /// UI follows it with a `PlayUpcoming` when idle. With playback active it just enqueues.
    #[test]
    fn queueing_from_idle_starts_playback() {
        let track = || MenuTarget::Track {
            id: 7,
            ids: vec![7].into(),
            start: 0,
            remote: false,
            artist: None,
            album: None,
            album_hidden: None,
        };

        let mut idle = State::new(soul_player_host::PlayerHandle::recording());
        open_track_menu(
            &mut idle,
            TrackMenu {
                anchor: MenuAnchor::At(0.0, 0.0),
                target: track(),
            },
        );
        run_item(&mut idle, "enqueue");
        assert_eq!(
            idle.host.recorded_commands(),
            vec![Command::Enqueue(7), Command::PlayUpcoming(1)],
            "from a dead stop, Add to queue enqueues then plays the first queued track"
        );

        let mut live = State::new(soul_player_host::PlayerHandle::recording());
        live.now_playing_id = Some(42);
        open_track_menu(
            &mut live,
            TrackMenu {
                anchor: MenuAnchor::At(0.0, 0.0),
                target: track(),
            },
        );
        run_item(&mut live, "enqueue");
        assert_eq!(
            live.host.recorded_commands(),
            vec![Command::Enqueue(7)],
            "with playback active, Add to queue just enqueues (no auto-start)"
        );
    }

    /// Separators sit only BETWEEN non-empty groups: never leading, trailing, or doubled.
    /// A remote track with no artist/album is two groups (playback + add-to-playlist), so
    /// exactly one separator, interior.
    #[test]
    fn separators_are_only_between_groups() {
        let entries = track_menu_items(true, false, false, None);
        let sep_positions: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| matches!(e, Entry::Separator))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(sep_positions.len(), 1, "two groups -> one separator");
        assert_ne!(sep_positions[0], 0, "no leading separator");
        assert_ne!(sep_positions[0], entries.len() - 1, "no trailing separator");
    }

    /// `containing_folder` returns the file's PARENT for a local track, `None` for remote.
    #[test]
    fn containing_folder_is_the_parent_of_a_local_file() {
        let local = Some(TrackLocator::Local {
            path: "/music/album/track.flac".to_string(),
        });
        assert_eq!(
            containing_folder(local),
            Some(PathBuf::from("/music/album"))
        );
        assert_eq!(containing_folder(None), None);
    }
}
