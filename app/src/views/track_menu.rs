//! The **one** track context menu: a themed popover (not the native OS menu, which shows
//! icons on macOS only and does not exist on Linux) opened by the row's hover "more" (⋯)
//! button and by right-clicking the row. Icon + label rows, grouped with separators, and
//! branched by track source: a remote / streaming track has no local file, so the file-ops
//! group (Open containing folder) is hidden, not greyed. Mounted at the window root from
//! `main.rs`'s `view`, like `views::add_to_playlist`.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use rune::{Align, Cursor, El, Icon, Side, col, el, icon, row, text};
use soul_player_host::{Command, TrackLocator};

use crate::State;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::icons;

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

/// The menu's entries in canonical order, branched by source. Playback (Play / Play next /
/// Add to queue), then Add to playlist, then navigation (Go to artist / album, each only
/// when the track carries that metadata), then the file group (Open containing folder),
/// which is OMITTED for a remote track. Separators sit only between non-empty groups, so
/// there is never a leading, trailing, or doubled separator when a group is gated away.
pub(crate) fn menu_items(remote: bool, has_artist: bool, has_album: bool) -> Vec<Entry> {
    let item = |id, label: String, icon| Entry::Item(MenuItem { id, label, icon });
    let mut groups: Vec<Vec<Entry>> = Vec::new();

    groups.push(vec![
        item("play", t!("player.play").to_string(), &icons::PLAY),
        item(
            "play-next",
            t!("library.playNext").to_string(),
            &icons::LIST_START,
        ),
        item(
            "enqueue",
            t!("library.addToQueue").to_string(),
            &icons::LIST_END,
        ),
    ]);
    groups.push(vec![item(
        "add-to-playlist",
        t!("playlists.addTo").to_string(),
        &icons::LIST_PLUS,
    )]);

    let mut nav = Vec::new();
    if has_artist {
        nav.push(item(
            "go-to-artist",
            t!("track.goToArtist").to_string(),
            &icons::USER,
        ));
    }
    if has_album {
        nav.push(item(
            "go-to-album",
            t!("track.goToAlbum").to_string(),
            &icons::DISC,
        ));
    }
    if !nav.is_empty() {
        groups.push(nav);
    }

    if !remote {
        groups.push(vec![item("open-folder", reveal_label(), &icons::FOLDER)]);
    }

    // Flatten, inserting a separator between consecutive (non-empty) groups only.
    let mut out = Vec::new();
    for (i, mut group) in groups.into_iter().enumerate() {
        if i > 0 {
            out.push(Entry::Separator);
        }
        out.append(&mut group);
    }
    out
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

/// An open track context menu: which track it acts on, its play context, and where it sits.
/// `artist`/`album` drive the navigation items (and whether they show); `remote` hides the
/// file group. Captured when the menu opens so a row's `on_press` carries only its item id.
pub(crate) struct TrackMenu {
    pub id: u32,
    pub ids: std::rc::Rc<[u32]>,
    pub start: u32,
    pub anchor: MenuAnchor,
    pub remote: bool,
    pub artist: Option<String>,
    pub album: Option<crate::AlbumRef>,
}

/// Open the menu for a track, replacing any already-open one.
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
/// own `on_any_press`, no backdrop), anchored under the ⋯ button or at the right-click point (via
/// a 0-size point element, so rune's `anchored_fit` flips/clamps it to the window either way).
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
        // Draw at WINDOW scale, not the anchor's zoom. The ⋯ button lives inside the content
        // pane (drawn at the content zoom), so without this the ⋯-opened menu inflated to the
        // content zoom while the right-click menu (anchored to a root-mounted point) stayed at
        // window scale: the same menu came out two different sizes. A context menu tracks the
        // OS/window scale like the right-click one, never the zoom of what it was opened from.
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

    let has_artist = menu.artist.is_some();
    let has_album = menu.album.is_some();
    for (i, entry) in menu_items(menu.remote, has_artist, has_album)
        .into_iter()
        .enumerate()
    {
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
    // the menu closes from what the click lands on: a track row (left-click plays + closes,
    // right-click opens that row's menu), the sidebar / nav (closes + navigates), a menu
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

/// Dispatch the picked item against the currently-open menu, reading its context (ids,
/// start, navigation targets) off `State::track_menu`. A no-op if the menu already closed.
fn run_item(st: &mut State, id: &str) {
    let Some(menu) = st.track_menu.as_ref() else {
        return;
    };
    let tid = menu.id;
    match id {
        "play" => st.host.send(Command::PlayContext {
            ids: menu.ids.to_vec(),
            start: menu.start,
        }),
        "play-next" => st.host.send(Command::PlayNext(tid)),
        "enqueue" => st.host.send(Command::Enqueue(tid)),
        "go-to-artist" => {
            if let Some(a) = menu.artist.clone() {
                crate::navigate_to(st, crate::Route::Artist, None, Some(a), None, None);
            }
        }
        "go-to-album" => {
            if let Some(a) = menu.album.clone() {
                crate::navigate_to(st, crate::Route::Album, Some(a), None, None, None);
            }
        }
        "add-to-playlist" => crate::open_add_to_playlist(st, tid),
        "open-folder" => {
            // Resolve the durable local path off the host and reveal its PARENT folder off
            // the UI thread (launching the file manager can block), the same pattern Settings
            // "Open logs folder" uses. A remote / unresolved track yields `None` and no-ops.
            if let Some(dir) = containing_folder(st.host.locator_of(tid)) {
                std::thread::spawn(move || {
                    if let Err(e) = open::that(&dir) {
                        tracing::error!("open containing folder failed: {e}");
                    }
                });
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(remote: bool, has_artist: bool, has_album: bool) -> Vec<&'static str> {
        menu_items(remote, has_artist, has_album)
            .iter()
            .filter_map(|e| match e {
                Entry::Item(m) => Some(m.id),
                Entry::Separator => None,
            })
            .collect()
    }

    /// A local track with full metadata shows every item, in canonical order.
    #[test]
    fn local_track_shows_the_full_menu_in_order() {
        assert_eq!(
            ids(false, true, true),
            vec![
                "play",
                "play-next",
                "enqueue",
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
        let items = ids(true, true, true);
        assert!(
            !items.contains(&"open-folder"),
            "no file ops on a remote track",
        );
        assert!(items.contains(&"play") && items.contains(&"add-to-playlist"));
    }

    /// Navigation items appear only when the track carries that metadata.
    #[test]
    fn navigation_items_follow_metadata() {
        assert!(!ids(false, false, true).contains(&"go-to-artist"));
        assert!(!ids(false, true, false).contains(&"go-to-album"));
    }

    /// Separators sit only BETWEEN non-empty groups: never leading, trailing, or doubled.
    /// A remote track with no artist/album is two groups (playback + add-to-playlist), so
    /// exactly one separator, interior.
    #[test]
    fn separators_are_only_between_groups() {
        let entries = menu_items(true, false, false);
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
