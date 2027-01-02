//! The desktop [`MediaSessionPort`] adapter on `souvlaki`: Windows SMTC, macOS
//! `MPNowPlayingInfoCenter`, Linux MPRIS. The only file in the app that names `souvlaki`
//! (a guardrail test checks it), so a platform without it compiles this file out.
//!
//! `MediaControls` is created and owned on the session thread (the factory from
//! [`desktop`] runs there); dropping [`SouvlakiSession`] tears down the OS session.
#![forbid(unsafe_code)]

use std::ffi::c_void;
use std::time::Duration;

use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};

use soul_player_host::Cover;

use super::{EventSink, MediaSessionPort, Playback, SessionEvent, TrackMeta};

/// The MPRIS bus-name suffix: the app registers as
/// `org.mpris.MediaPlayer2.{}` with this as the suffix.
///
/// This is [`crate::desktop_id`]: the same string as the window's `app_id` and
/// the installed desktop entry's basename. MPRIS has an optional `DesktopEntry`
/// root property that would state the link outright, but souvlaki does not
/// implement it (0.9.3 serves Identity/CanQuit/CanRaise/SupportedUriSchemes/
/// SupportedMimeTypes and nothing else), so a desktop falls back to matching the
/// bus-name SUFFIX against installed desktop files. If the two disagree there is
/// nothing to match and media applets show a generic icon.
///
/// Hyphens are legal here. D-Bus forbids them in object paths and interface
/// names, but bus-name elements allow `[A-Za-z0-9_-]` (just not a leading
/// digit), and souvlaki interpolates this straight into the name.
fn dbus_name() -> &'static str {
    crate::desktop_id()
}
const DISPLAY_NAME: &str = "Soul Audio Player";

/// The factory to hand [`super::spawn`]: builds the souvlaki session on the session thread.
/// `hwnd_raw` is the window handle as an integer (Windows SMTC; `None` on macOS/Linux), an
/// `isize` because a raw pointer isn't `Send`.
pub(crate) fn desktop(
    hwnd_raw: Option<isize>,
) -> impl FnOnce(EventSink) -> Option<SouvlakiSession> + Send + 'static {
    move |sink| SouvlakiSession::new(hwnd_raw, sink)
}

/// The OS media session on souvlaki.
pub(crate) struct SouvlakiSession {
    controls: MediaControls,
}

impl SouvlakiSession {
    /// Create the OS session and route its events into `sink`. `None` (logged) when the
    /// platform session is unavailable.
    fn new(hwnd_raw: Option<isize>, sink: EventSink) -> Option<Self> {
        let hwnd = hwnd_raw.map(|h| h as *mut c_void);
        let config = PlatformConfig {
            dbus_name: dbus_name(),
            display_name: DISPLAY_NAME,
            hwnd,
        };
        let mut controls = match MediaControls::new(config) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("media session unavailable: {e:?}");
                return None;
            }
        };
        if let Err(e) = controls.attach(move |event| {
            if let Some(ev) = to_session_event(event) {
                sink(ev);
            }
        }) {
            tracing::warn!("media session attach failed: {e:?}");
            return None;
        }
        Some(Self { controls })
    }
}

impl MediaSessionPort for SouvlakiSession {
    fn set_track(&mut self, meta: &TrackMeta, cover: Option<Cover>) {
        let cover_url = artwork_dir().and_then(|dir| publish_artwork(&dir, meta.id, cover));
        tracing::debug!(
            id = meta.id,
            has_art = cover_url.is_some(),
            "now-playing artwork published"
        );
        let md = MediaMetadata {
            title: Some(&meta.title),
            artist: Some(&meta.artist),
            album: Some(&meta.album),
            cover_url: cover_url.as_deref(),
            duration: (meta.duration_secs > 0.0)
                .then(|| Duration::from_secs_f64(meta.duration_secs)),
        };
        if let Err(e) = self.controls.set_metadata(md) {
            tracing::debug!("set_metadata failed: {e:?}");
        }
    }

    fn set_playback(&mut self, pb: &Playback) {
        if let Err(e) = self.controls.set_playback(to_media_playback(pb)) {
            tracing::debug!("set_playback failed: {e:?}");
        }
    }
}

/// Map a playback snapshot to souvlaki's: Stopped, else Playing / Paused with the position.
fn to_media_playback(pb: &Playback) -> MediaPlayback {
    if pb.stopped {
        return MediaPlayback::Stopped;
    }
    let progress = Some(MediaPosition(Duration::from_secs_f64(
        pb.position_secs.max(0.0),
    )));
    if pb.playing {
        MediaPlayback::Playing { progress }
    } else {
        MediaPlayback::Paused { progress }
    }
}

/// Convert a souvlaki event into the app's own [`SessionEvent`]. `None` for events the app
/// does not act on (`OpenUri`: we don't play arbitrary external URIs from the OS).
fn to_session_event(event: MediaControlEvent) -> Option<SessionEvent> {
    let forward = |dir| matches!(dir, SeekDirection::Forward);
    Some(match event {
        MediaControlEvent::Play => SessionEvent::Play,
        MediaControlEvent::Pause => SessionEvent::Pause,
        MediaControlEvent::Toggle => SessionEvent::Toggle,
        MediaControlEvent::Next => SessionEvent::Next,
        MediaControlEvent::Previous => SessionEvent::Previous,
        MediaControlEvent::Stop => SessionEvent::Stop,
        MediaControlEvent::SetPosition(pos) => SessionEvent::SetPosition(pos.0.as_secs_f64()),
        MediaControlEvent::Seek(dir) => SessionEvent::SeekStep {
            forward: forward(dir),
        },
        MediaControlEvent::SeekBy(dir, delta) => SessionEvent::SeekBy {
            forward: forward(dir),
            secs: delta.as_secs_f64(),
        },
        MediaControlEvent::SetVolume(v) => SessionEvent::SetVolume(v),
        MediaControlEvent::SetShuffle(on) => SessionEvent::SetShuffle(on),
        MediaControlEvent::Raise => SessionEvent::Raise,
        MediaControlEvent::Quit => SessionEvent::Quit,
        MediaControlEvent::OpenUri(_) => return None,
        // `MediaControlEvent` is `#[non_exhaustive]`; ignore anything new.
        _ => return None,
    })
}

// ---- artwork --------------------------------------------------------------------
//
// The OS transports load artwork from a URL (macOS: `NSImage initWithContentsOfURL`,
// asynchronously; MPRIS: `mpris:artUrl`; SMTC: a stream from the URI). A bare path has no
// scheme and silently fails on macOS, so the cover is written to the cache dir and passed
// as a properly percent-encoded `file://` URL. One file per track id: macOS caches by URL,
// so reusing one filename would show the previous cover.

/// The cache file name for track `id`'s cover with MIME `mime`.
pub(crate) fn artwork_file_name(id: u32, mime: &str) -> String {
    let ext = match mime {
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        _ => "jpg",
    };
    format!("cover-{id}.{ext}")
}

/// A `file://` URL for an absolute `path`, each segment percent-encoded (spaces, `#`,
/// `?`, non-ASCII album names …) so `NSURL URLWithString:` accepts it.
// The Windows SMTC path uses `cover_url_for_session`'s raw-native-path form instead, so this
// RFC form is unused in the Windows binary (still used by the macOS / MPRIS backends and its
// own tests).
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn file_url(path: &std::path::Path) -> String {
    use std::path::Component;
    let mut url = String::from("file://");
    for c in path.components() {
        match c {
            Component::RootDir => {}
            Component::Prefix(p) => {
                // Windows drive (`C:`) → `file:///C:/…`
                url.push('/');
                url.push_str(&p.as_os_str().to_string_lossy());
                continue;
            }
            Component::Normal(seg) => {
                url.push('/');
                url.push_str(&urlencoding::encode(&seg.to_string_lossy()));
            }
            Component::CurDir | Component::ParentDir => {}
        }
    }
    url
}

/// The cover URL to hand souvlaki for a local art file at `path`. souvlaki's backends disagree
/// on the format, so this is platform-specific:
/// - **Windows (SMTC):** souvlaki 0.9.3 does `url.trim_start_matches("file://")` then
///   `StorageFile::GetFileFromPathAsync(rest)`, so it needs `file://` + the RAW native path
///   (`file://C:\…`). The RFC [`file_url`] form (`file:///C:/…`, percent-encoded) leaves a
///   leading slash before the drive and `%20` escapes after the trim, an invalid Windows path
///   that fails with `ERROR_BAD_PATHNAME` (0x800700A1) on every track, so the art never reaches
///   the volume OSD.
/// - **macOS / MPRIS:** want a proper RFC `file://` URL (`NSURL URLWithString:` / the
///   `mpris:artUrl` field), which is exactly what [`file_url`] produces.
#[cfg(windows)]
fn cover_url_for_session(path: &std::path::Path) -> String {
    format!("file://{}", path.display())
}
#[cfg(not(windows))]
fn cover_url_for_session(path: &std::path::Path) -> String {
    file_url(path)
}

/// Write track `id`'s cover into `dir` (replacing any older cover files there) and return
/// its cover URL (see [`cover_url_for_session`]); `None` when the track has no art or the
/// write fails.
fn publish_artwork(dir: &std::path::Path, id: u32, cover: Option<Cover>) -> Option<String> {
    let cover = cover?;
    std::fs::create_dir_all(dir).ok()?;
    let name = artwork_file_name(id, &cover.mime);
    // Keep only the current cover: the cache dir must not grow per track played.
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let n = e.file_name();
            let n = n.to_string_lossy();
            if n.starts_with("cover-") && n != name {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let path = dir.join(&name);
    std::fs::write(&path, &cover.bytes).ok()?;
    Some(cover_url_for_session(&path))
}

/// Where now-playing covers are cached: `now-playing` under the app's cache dir from the
/// base-dirs port (`soul_player_host::app_dirs`), beside the remote cache. `None` when the
/// platform has no cache dir.
fn artwork_dir() -> Option<std::path::PathBuf> {
    let cache = soul_player_host::app_dirs::get().cache.as_ref()?;
    Some(cache.join("now-playing"))
}

#[cfg(test)]
#[path = "souvlaki_adapter_tests.rs"]
mod tests;
