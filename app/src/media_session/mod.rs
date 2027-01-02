//! OS "Now Playing" / media-session integration: publishes the current track +
//! playback state to the platform transport, and turns hardware media keys / lock-
//! screen controls back into player [`Command`]s.
//!
//! The platform sits behind [`MediaSessionPort`]. One long-lived thread owns the
//! adapter (dropping it tears down the OS session); the app pushes metadata/playback
//! [`Update`]s to it over a channel, and the adapter hands OS events to an
//! [`EventSink`] as [`SessionEvent`]s. The desktop adapter (Windows SMTC, macOS,
//! Linux MPRIS) is [`souvlaki_adapter`]. This file's pure core is [`map_event`] and
//! [`decide_push`]; the generic thread is [`run_session`].
#![forbid(unsafe_code)]

mod souvlaki_adapter;

pub(crate) use souvlaki_adapter::desktop;

use std::sync::mpsc::{Receiver, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use rune::AppHandle;
use soul_player_host::{Command, Cover};

use crate::State;

/// Stepless OS seek nudge ([`SessionEvent::SeekStep`]), in seconds.
const SEEK_STEP_SECS: f64 = 5.0;

/// An OS media-control event, in the app's own terms (no platform type leaks past the
/// adapter). Covers what MPRIS/SMTC, Media3 and `MPRemoteCommandCenter` send.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum SessionEvent {
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
    Stop,
    /// Seek to this absolute position, in seconds.
    SetPosition(f64),
    /// The stepless nudge ([`SEEK_STEP_SECS`]).
    SeekStep {
        forward: bool,
    },
    /// A relative seek by `secs`.
    SeekBy {
        forward: bool,
        secs: f64,
    },
    SetVolume(f64),
    SetShuffle(bool),
    /// Bring the app window to the front (MPRIS `Raise`).
    Raise,
    /// Quit the app (MPRIS `Quit`).
    Quit,
}

/// What an incoming OS media-control event resolves to.
#[derive(Debug, PartialEq)]
pub(crate) enum SessionAction {
    /// A player command to forward to the host.
    Command(Command),
    /// Bring the app window to the front (MPRIS `Raise`).
    Raise,
    /// Quit the app (MPRIS `Quit`).
    Quit,
}

/// Map a [`SessionEvent`] to a [`SessionAction`]. `position_secs` / `duration_secs` are
/// the last-known playback position + track length, needed to resolve the relative seek
/// nudges into the host's absolute `Seek { secs }`. `Option` so an event the app may stop
/// acting on later needs no signature change; every event maps today.
pub(crate) fn map_event(
    event: SessionEvent,
    position_secs: f64,
    duration_secs: f64,
) -> Option<SessionAction> {
    let cmd = |c| Some(SessionAction::Command(c));
    match event {
        SessionEvent::Play => cmd(Command::Play),
        SessionEvent::Pause => cmd(Command::Pause),
        SessionEvent::Toggle => cmd(Command::TogglePlay),
        SessionEvent::Next => cmd(Command::Next),
        SessionEvent::Previous => cmd(Command::Prev),
        SessionEvent::Stop => cmd(Command::Stop),
        SessionEvent::SetPosition(pos) => cmd(Command::Seek {
            secs: clamp_seek(pos, duration_secs),
        }),
        SessionEvent::SeekStep { forward } => cmd(Command::Seek {
            secs: seek_by(position_secs, forward, SEEK_STEP_SECS, duration_secs),
        }),
        SessionEvent::SeekBy { forward, secs } => cmd(Command::Seek {
            secs: seek_by(position_secs, forward, secs, duration_secs),
        }),
        SessionEvent::SetVolume(v) => cmd(Command::SetVolume(v as f32)),
        SessionEvent::SetShuffle(on) => cmd(Command::SetShuffle(on)),
        SessionEvent::Raise => Some(SessionAction::Raise),
        SessionEvent::Quit => Some(SessionAction::Quit),
    }
}

/// A relative seek from `position_secs` by `step` (forward or back), clamped to the track.
fn seek_by(position_secs: f64, forward: bool, step: f64, duration_secs: f64) -> f64 {
    let delta = if forward { step } else { -step };
    clamp_seek(position_secs + delta, duration_secs)
}

/// Clamp a seek target to `[0, duration]` (or just `>= 0` when the duration is
/// unknown / zero).
fn clamp_seek(secs: f64, duration_secs: f64) -> f64 {
    let lo = secs.max(0.0);
    if duration_secs > 0.0 {
        lo.min(duration_secs)
    } else {
        lo
    }
}

// ---- app → OS feeding -----------------------------------------------------

/// Size of a generated Now Playing cover (Control Center / lock screen draw it large).
const GENERATED_NOW_PLAYING_PX: u32 = 600;

/// The cover to publish: the track's real art, else the same generated cover the app shows
/// for its album (or, with no album, its artist), never an empty Now Playing tile.
pub(crate) fn now_playing_cover(art: Option<Cover>, album: &str, artist: &str) -> Option<Cover> {
    use soul_player_host::generated_cover as gc;
    art.or_else(|| {
        let seed = gc::album_seed(album).or_else(|| gc::artist_seed(artist))?;
        Some(Cover {
            mime: "image/png".into(),
            bytes: gc::render_png(seed, GENERATED_NOW_PLAYING_PX),
        })
    })
}

/// Owned track metadata to publish.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TrackMeta {
    /// Library id: the session thread fetches this track's cover art itself, so the
    /// tag read + file write never runs on the UI thread.
    pub id: u32,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: f64,
}

/// A playback snapshot for the OS transport.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Playback {
    pub playing: bool,
    pub stopped: bool,
    pub position_secs: f64,
}

/// An app→OS update sent to the session thread.
pub(crate) enum Update {
    Track(TrackMeta),
    Playback(Playback),
}

/// A minimal now-playing snapshot for change detection.
pub(crate) struct Snapshot {
    pub id: Option<u32>,
    pub playing: bool,
    /// Playback is stopped (as opposed to merely paused). Tracked separately
    /// because `playing: false` covers both, and a Stop that leaves the track
    /// loaded flips only this, without it the OS session would sit on `Paused`
    /// until the next periodic refresh, or forever if the stop arrived while
    /// already paused. `Update::Playback` already distinguishes the two
    /// (`Playback::stopped`); this is what gets that push SENT.
    pub stopped: bool,
    /// A hash of the loaded track's displayed title/artist/album. A change with the
    /// SAME id means the currently-playing track was retagged (a Fix-Tags edit), so the
    /// OS session's track metadata is re-pushed even though the id did not change.
    pub meta_rev: u64,
}

/// What the OS session needs pushed given a change in the now-playing snapshot.
#[derive(Debug, PartialEq)]
pub(crate) enum Push {
    Nothing,
    PlaybackOnly,
    TrackAndPlayback,
}

/// Minimum interval between periodic playback refreshes while a track is loaded,
/// so the OS scrubber tracks seeks/drift without flooding the channel/D-Bus.
const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// Decide what to push: republish everything on a track change, playback on a
/// play/pause flip, and a periodic playback refresh (>= [`REFRESH_INTERVAL`])
/// while a track is loaded. Nothing otherwise.
pub(crate) fn decide_push(prev: &Snapshot, cur: &Snapshot, since_last: Duration) -> Push {
    if prev.id != cur.id || (cur.id.is_some() && prev.meta_rev != cur.meta_rev) {
        // A new track, OR the SAME loaded track whose displayed metadata changed (a
        // Fix-Tags edit): republish the track metadata either way.
        Push::TrackAndPlayback
    } else if prev.playing != cur.playing
        || prev.stopped != cur.stopped
        || (cur.id.is_some() && since_last >= REFRESH_INTERVAL)
    {
        // Same track: a play/pause flip, a stop/resume, or a periodic refresh
        // while loaded.
        Push::PlaybackOnly
    } else {
        Push::Nothing
    }
}

// ---- the port ---------------------------------------------------------------

/// A platform media session: what the OS shows as "Now Playing". Errors are logged
/// inside the adapter, so the calls are infallible.
pub(crate) trait MediaSessionPort {
    /// Publish a track. `cover` is the raw image (real art or the generated one), because
    /// Android (Bitmap) and iOS (MPMediaItemArtwork) take image data, not a URL.
    fn set_track(&mut self, meta: &TrackMeta, cover: Option<Cover>);
    /// Publish the playback state (stopped / paused / playing, position).
    fn set_playback(&mut self, pb: &Playback);
}

/// Where an adapter delivers OS events. Called from whatever thread the OS uses.
pub(crate) type EventSink = Box<dyn Fn(SessionEvent) + Send + Sync>;

/// Spawn the media-session thread with the adapter `factory` builds (ON that thread,
/// since some platform sessions must be created and used where they live). OS events
/// are dispatched on the main thread via `app`; covers come from `host`. Returns the
/// [`Sender`] for app→OS [`Update`]s, or `None` if the thread can't start.
pub(crate) fn spawn<P, F>(
    factory: F,
    app: AppHandle<State>,
    host: soul_player_host::PlayerHandle,
) -> Option<Sender<Update>>
where
    P: MediaSessionPort,
    F: FnOnce(EventSink) -> Option<P> + Send + 'static,
{
    // OS -> app: forward each event to the main thread, where live State resolves
    // relative seeks and dispatches the command.
    let sink: EventSink = Box::new(move |ev| {
        app.update(move |s, tx| crate::apply_media_event(s, tx, ev));
    });
    start(factory, sink, move |id| host.art(id)).map(|(tx, _thread)| tx)
}

/// [`spawn`] without the app: the generic part, free of `rune` and `State` so a fake
/// adapter can drive it in tests. Also returns the thread's handle.
fn start<P, F, A>(factory: F, sink: EventSink, art: A) -> Option<(Sender<Update>, JoinHandle<()>)>
where
    P: MediaSessionPort,
    F: FnOnce(EventSink) -> Option<P> + Send + 'static,
    A: Fn(u32) -> Option<Cover> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel::<Update>();
    let thread = std::thread::Builder::new()
        .name("media-session".into())
        .spawn(move || {
            // `None`: the adapter logged why; the thread ends and later sends fail quietly.
            let Some(port) = factory(sink) else {
                return;
            };
            tracing::info!("media session active");
            run_session(port, rx, art);
        })
        .ok()?;
    Some((tx, thread))
}

/// The session loop: applies app→OS updates to `port` until the channel closes (app
/// exit), resolving covers here, off the UI thread. `art` reads a track's real art.
pub(crate) fn run_session<P: MediaSessionPort>(
    mut port: P,
    rx: Receiver<Update>,
    art: impl Fn(u32) -> Option<Cover>,
) {
    while let Ok(update) = rx.recv() {
        match update {
            Update::Track(meta) => {
                let t0 = std::time::Instant::now();
                let cover = now_playing_cover(art(meta.id), &meta.album, &meta.artist);
                let art_ms = t0.elapsed().as_millis() as u64;
                port.set_track(&meta, cover);
                tracing::debug!(
                    id = meta.id,
                    art_ms,
                    total_ms = t0.elapsed().as_millis() as u64,
                    "now-playing track published"
                );
            }
            Update::Playback(pb) => port.set_playback(&pb),
        }
    }
    // Channel closed → app exiting; dropping `port` tears down the OS session.
    tracing::info!("media session closing");
}

#[cfg(test)]
mod port_tests;
#[cfg(test)]
mod tests;
