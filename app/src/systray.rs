//! System-tray icon with quick playback controls (`rune::Tray`), so the player
//! can be driven while its window is hidden or backgrounded. Menu picks route to
//! player [`Command`]s or window actions; the primary click brings the window up.
#![forbid(unsafe_code)]
// On macOS this module is compiled for its tests only (no tray backend there).
#![cfg_attr(all(target_os = "macos", test), allow(dead_code))]

use rune::{AppHandle, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec};
use soul_player_host::{Command, PlayerHandle};

use crate::State;

// Menu item ids (stable; returned in `TrayEvent::Menu`).
/// A disabled header showing the now-playing title; never acted on.
const HEADER: &str = "tray-now-playing";
const PLAY_PAUSE: &str = "tray-play-pause";
const NEXT: &str = "tray-next";
const PREV: &str = "tray-prev";
const SHOW: &str = "tray-show";
const QUIT: &str = "tray-quit";

/// What a tray menu pick resolves to.
#[derive(Debug, PartialEq)]
pub(crate) enum TrayAction {
    Command(Command),
    /// Bring the window to the front.
    Show,
    /// Quit the app.
    Quit,
}

/// Map a tray menu id to an action (`None` for an unknown id).
pub(crate) fn menu_action(id: &str) -> Option<TrayAction> {
    match id {
        PLAY_PAUSE => Some(TrayAction::Command(Command::TogglePlay)),
        NEXT => Some(TrayAction::Command(Command::Next)),
        PREV => Some(TrayAction::Command(Command::Prev)),
        SHOW => Some(TrayAction::Show),
        QUIT => Some(TrayAction::Quit),
        _ => None,
    }
}

/// The pixel size the tray icon is handed over at. rune builds the Windows `HICON` at
/// exactly the pixels we provide (`CreateIcon`), and the notification area then draws it
/// with a LOW-QUALITY scaler, so a 512px source came out pixelated. Resizing to the common
/// small-icon size ourselves (with a good filter) fixes it: Windows draws it 1:1 at 200%
/// DPI (where the slot is 32px) and a clean minor downscale below, and the Linux
/// StatusNotifier host scales this crisp pixmap as it needs. 32 (not a per-DPI
/// `GetSystemMetrics` query) keeps this cross-platform and `unsafe`-free.
const ICON_PX: u32 = 32;

/// Decode the bundled app icon (PNG) to RGBA for the tray, in the variant that
/// contrasts the taskbar theme (`dark` → white-bodied mark; light → dark-bodied), so
/// the tray mark stays legible, resized to [`ICON_PX`] so the mark stays crisp rather than
/// being pixelated by the OS's own downscale (see [`ICON_PX`]). Rune can't repaint a live
/// tray icon, so a theme flip recreates the tray with the other variant (see `main`'s
/// theme watcher).
fn icon(dark: bool) -> Option<TrayIcon> {
    let png: &[u8] = if dark {
        include_bytes!("../icons/icon.png")
    } else {
        include_bytes!("../icons/icon-light.png")
    };
    let img = image::load_from_memory(png) // arch-allow: one-shot tray icon from a bundled PNG at startup, no MediaCache in scope
        .ok()?
        .resize_exact(ICON_PX, ICON_PX, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    Some(TrayIcon::rgba(ICON_PX, ICON_PX, img.into_raw()))
}

/// The tray menu: a disabled now-playing header, then transport controls (the Play/Pause
/// label tracks the state), then show / quit. Pure so it is unit-testable; the live menu
/// is refreshed via [`refresh`] when the track or play state changes.
pub(crate) fn menu_items(now_playing: Option<&str>, playing: bool) -> Vec<TrayItem> {
    let header = now_playing.map_or_else(|| t!("tray.nothingPlaying").to_string(), str::to_string);
    let play_pause = if playing {
        t!("tray.pause")
    } else {
        t!("tray.play")
    };
    vec![
        TrayItem::action(HEADER, header).enabled(false),
        TrayItem::Separator,
        TrayItem::action(PLAY_PAUSE, play_pause.to_string()),
        TrayItem::action(NEXT, t!("tray.next").to_string()),
        TrayItem::action(PREV, t!("tray.prev").to_string()),
        TrayItem::Separator,
        TrayItem::action(SHOW, t!("tray.show").to_string()),
        TrayItem::Separator,
        TrayItem::action(QUIT, t!("tray.quit").to_string()),
    ]
}

/// Refresh the live tray menu (the now-playing header + the Play/Pause label) when the
/// track or play state changes. Cheap and idempotent; call it whenever now-playing moves.
pub(crate) fn refresh(tray: &Tray, now_playing: Option<&str>, playing: bool) {
    tray.set_menu(menu_items(now_playing, playing));
}

/// Create the tray icon and wire its events. The returned [`Tray`] must stay alive
/// for the app's lifetime (dropping it removes the icon), so the caller leaks it.
/// `None` where the platform has no tray / creation failed. The menu starts idle and is
/// kept current by [`refresh`].
pub(crate) fn create(host: PlayerHandle, ah: AppHandle<State>, dark: bool) -> Option<Tray> {
    let spec = TraySpec::new("soul-audio-player", "Soul Audio Player", icon(dark)?)
        .tooltip("Soul Audio Player")
        .menu(menu_items(None, false));
    match Tray::new(spec, move |event| handle(&host, &ah, event)) {
        Ok(tray) => {
            tracing::info!("system tray active");
            Some(tray)
        }
        Err(e) => {
            tracing::warn!("system tray unavailable: {e:?}");
            None
        }
    }
}

/// Route a tray event (runs on the tray thread) to a player command or window
/// action. `host`/`ah` both post across threads safely.
fn handle(host: &PlayerHandle, ah: &AppHandle<State>, event: TrayEvent) {
    match event {
        // Primary click: bring the window up (with the compositor token if given).
        TrayEvent::Activate { token } => match token {
            Some(t) => ah.activate(t),
            None => ah.open(),
        },
        TrayEvent::Menu(id) => match menu_action(&id) {
            Some(TrayAction::Command(cmd)) => host.send(cmd),
            Some(TrayAction::Show) => ah.open(),
            Some(TrayAction::Quit) => ah.quit(),
            None => {}
        },
        // `TrayEvent` is `#[non_exhaustive]`; ignore anything new.
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_map_to_actions() {
        assert_eq!(
            menu_action(PLAY_PAUSE),
            Some(TrayAction::Command(Command::TogglePlay))
        );
        assert_eq!(menu_action(NEXT), Some(TrayAction::Command(Command::Next)));
        assert_eq!(menu_action(PREV), Some(TrayAction::Command(Command::Prev)));
        assert_eq!(menu_action(SHOW), Some(TrayAction::Show));
        assert_eq!(menu_action(QUIT), Some(TrayAction::Quit));
        assert_eq!(menu_action("nope"), None);
        // The header is a label, not an action.
        assert_eq!(menu_action(HEADER), None);
    }

    /// Find a menu item's label by id (ignoring separators / future variants).
    fn label_of<'a>(items: &'a [TrayItem], want: &str) -> Option<&'a str> {
        items.iter().find_map(|it| match it {
            TrayItem::Action { id, label, .. } if id == want => Some(label.as_str()),
            _ => None,
        })
    }

    #[test]
    fn menu_items_header_and_play_pause_reflect_state() {
        // Idle: the header reads "Nothing playing" (and is disabled), Play/Pause reads "Play".
        let idle = menu_items(None, false);
        match &idle[0] {
            TrayItem::Action { id, enabled, .. } => {
                assert_eq!(id, HEADER);
                assert!(!enabled, "the now-playing header is a disabled label");
            }
            _ => panic!("the first item is the now-playing header"),
        }
        assert_eq!(
            label_of(&idle, HEADER),
            Some(t!("tray.nothingPlaying").as_ref())
        );
        assert_eq!(
            label_of(&idle, PLAY_PAUSE),
            Some(t!("tray.play").as_ref()),
            "paused shows Play"
        );

        // Playing a track: the header is the title, Play/Pause reads "Pause".
        let live = menu_items(Some("Aria"), true);
        assert_eq!(label_of(&live, HEADER), Some("Aria"));
        assert_eq!(
            label_of(&live, PLAY_PAUSE),
            Some(t!("tray.pause").as_ref()),
            "playing shows Pause"
        );
    }
}
