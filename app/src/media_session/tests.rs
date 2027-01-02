use super::*;

fn act(event: SessionEvent, pos: f64, dur: f64) -> SessionAction {
    map_event(event, pos, dur).expect("event maps to an action")
}

#[test]
fn transport_events_map_to_commands() {
    assert_eq!(
        act(SessionEvent::Toggle, 0.0, 0.0),
        SessionAction::Command(Command::TogglePlay)
    );
    assert_eq!(
        act(SessionEvent::Next, 0.0, 0.0),
        SessionAction::Command(Command::Next)
    );
    assert_eq!(
        act(SessionEvent::Previous, 0.0, 0.0),
        SessionAction::Command(Command::Prev)
    );
    assert_eq!(act(SessionEvent::Raise, 0.0, 0.0), SessionAction::Raise);
    assert_eq!(act(SessionEvent::Quit, 0.0, 0.0), SessionAction::Quit);
}

#[test]
fn set_position_seeks_to_the_absolute_time_clamped() {
    assert_eq!(
        act(SessionEvent::SetPosition(30.0), 10.0, 200.0),
        SessionAction::Command(Command::Seek { secs: 30.0 })
    );
    // Past the end clamps to the duration.
    assert_eq!(
        act(SessionEvent::SetPosition(999.0), 10.0, 200.0),
        SessionAction::Command(Command::Seek { secs: 200.0 })
    );
}

#[test]
fn relative_seeks_offset_from_the_current_position() {
    // SeekBy forward by 10 from 20 -> 30.
    assert_eq!(
        act(
            SessionEvent::SeekBy {
                forward: true,
                secs: 10.0
            },
            20.0,
            200.0
        ),
        SessionAction::Command(Command::Seek { secs: 30.0 })
    );
    // Stepless Seek backward from 3s can't go below 0.
    assert_eq!(
        act(SessionEvent::SeekStep { forward: false }, 3.0, 200.0),
        SessionAction::Command(Command::Seek { secs: 0.0 })
    );
}

/// Unsupported OS events (`OpenUri`) never become a `SessionEvent`: the adapter drops them
/// (see its conversion test).
#[test]
fn volume_maps_to_a_command() {
    assert_eq!(
        act(SessionEvent::SetVolume(0.5), 0.0, 0.0),
        SessionAction::Command(Command::SetVolume(0.5))
    );
}

/// A snapshot in the ordinary playing/paused case: a track is loaded, so it
/// is not stopped. `snap_stopped` covers the loaded-but-stopped case.
fn snap(id: Option<u32>, playing: bool) -> Snapshot {
    Snapshot {
        id,
        playing,
        stopped: id.is_none(),
        meta_rev: 0,
    }
}

/// A snapshot for a track that is loaded but STOPPED, what MPRIS `Stop`
/// (or a deck that reached the end) leaves behind.
fn snap_stopped(id: Option<u32>) -> Snapshot {
    Snapshot {
        id,
        playing: false,
        stopped: true,
        meta_rev: 0,
    }
}

/// Stopping a loaded track must push immediately, not wait for the periodic
/// refresh, otherwise the OS transport keeps showing `Paused` (a different
/// MPRIS status than the spec calls for here) for up to a second, or
/// indefinitely when the stop arrives while already paused.
#[test]
fn decide_push_on_stop_of_a_loaded_track() {
    // Playing -> stopped: `playing` flips too, but the stop must be the
    // reason it pushes even when it isn't.
    assert_eq!(
        decide_push(&snap(Some(1), true), &snap_stopped(Some(1)), Duration::ZERO),
        Push::PlaybackOnly
    );
    // Paused -> stopped: `playing` is false on BOTH sides, so only the
    // `stopped` flag distinguishes them. This is the case that hung on
    // `Paused` forever.
    assert_eq!(
        decide_push(
            &snap(Some(1), false),
            &snap_stopped(Some(1)),
            Duration::ZERO
        ),
        Push::PlaybackOnly
    );
    // And back out of stopped, without a track change.
    assert_eq!(
        decide_push(&snap_stopped(Some(1)), &snap(Some(1), true), Duration::ZERO),
        Push::PlaybackOnly
    );
}

#[test]
fn decide_push_republishes_on_track_change() {
    assert_eq!(
        decide_push(&snap(Some(1), true), &snap(Some(2), true), Duration::ZERO),
        Push::TrackAndPlayback
    );
    // Starting from nothing playing also counts as a track change.
    assert_eq!(
        decide_push(&snap(None, false), &snap(Some(1), true), Duration::ZERO),
        Push::TrackAndPlayback
    );
}

/// Editing the CURRENTLY playing track's metadata (same id, changed meta_rev) must
/// re-push the track metadata so the OS session's title/artist/album refresh, rather
/// than keeping the stale title until the next track.
#[test]
fn decide_push_republishes_when_the_loaded_track_is_retagged() {
    let before = Snapshot {
        id: Some(1),
        playing: true,
        stopped: false,
        meta_rev: 111,
    };
    let after = Snapshot {
        id: Some(1),
        playing: true,
        stopped: false,
        meta_rev: 222,
    };
    assert_eq!(
        decide_push(&before, &after, Duration::ZERO),
        Push::TrackAndPlayback,
        "a retag of the loaded track re-pushes its metadata"
    );
    // No retag (same rev), same state, under the interval → nothing.
    assert_eq!(
        decide_push(&before, &before, Duration::from_millis(100)),
        Push::Nothing
    );
}

#[test]
fn decide_push_on_play_pause_flip_only() {
    assert_eq!(
        decide_push(&snap(Some(1), true), &snap(Some(1), false), Duration::ZERO),
        Push::PlaybackOnly
    );
}

#[test]
fn decide_push_refreshes_after_the_interval_but_not_before() {
    // Same track, same state, under 1s → nothing.
    assert_eq!(
        decide_push(
            &snap(Some(1), true),
            &snap(Some(1), true),
            Duration::from_millis(400)
        ),
        Push::Nothing
    );
    // Past the interval → a periodic refresh.
    assert_eq!(
        decide_push(
            &snap(Some(1), true),
            &snap(Some(1), true),
            Duration::from_secs(2)
        ),
        Push::PlaybackOnly
    );
    // No track loaded → never refreshes.
    assert_eq!(
        decide_push(
            &snap(None, false),
            &snap(None, false),
            Duration::from_secs(10)
        ),
        Push::Nothing
    );
}

#[test]
fn now_playing_falls_back_to_the_generated_album_then_artist_cover() {
    use soul_player_host::{Cover, generated_cover as gc};
    let real = Cover {
        mime: "image/jpeg".into(),
        bytes: vec![1, 2, 3],
    };
    let kept = now_playing_cover(Some(real.clone()), "Album", "Artist").unwrap();
    assert_eq!(kept.bytes, real.bytes, "real art always wins");

    let by_album = now_playing_cover(None, "Kind of Blue", "Miles Davis").unwrap();
    assert_eq!(by_album.mime, "image/png");
    assert_eq!(
        by_album.bytes,
        gc::render_png(
            gc::album_seed("kind of blue").unwrap(),
            GENERATED_NOW_PLAYING_PX
        ),
        "the same generated cover the app shows for that album"
    );
    let by_artist = now_playing_cover(None, "", "Miles Davis").unwrap();
    assert_eq!(
        by_artist.bytes,
        gc::render_png(
            gc::artist_seed("Miles Davis").unwrap(),
            GENERATED_NOW_PLAYING_PX
        )
    );
    assert!(
        now_playing_cover(None, "", "").is_none(),
        "nothing to seed from"
    );
}
