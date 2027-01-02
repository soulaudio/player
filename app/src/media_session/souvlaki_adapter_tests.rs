use super::*;
use crate::media_session::{SessionAction, map_event};
use soul_player_host::Command;

/// What a souvlaki event does once converted: the action `map_event` gives it at position
/// 20 s of a 200 s track.
fn action(event: MediaControlEvent) -> Option<SessionAction> {
    map_event(to_session_event(event)?, 20.0, 200.0)
}

fn cmd(c: Command) -> Option<SessionAction> {
    Some(SessionAction::Command(c))
}

#[test]
fn every_souvlaki_event_converts_to_the_same_action_as_before() {
    let secs = Duration::from_secs;
    let cases = [
        (MediaControlEvent::Play, cmd(Command::Play)),
        (MediaControlEvent::Pause, cmd(Command::Pause)),
        (MediaControlEvent::Toggle, cmd(Command::TogglePlay)),
        (MediaControlEvent::Next, cmd(Command::Next)),
        (MediaControlEvent::Previous, cmd(Command::Prev)),
        (MediaControlEvent::Stop, cmd(Command::Stop)),
        (
            MediaControlEvent::SetPosition(MediaPosition(secs(30))),
            cmd(Command::Seek { secs: 30.0 }),
        ),
        (
            MediaControlEvent::SetPosition(MediaPosition(secs(999))),
            cmd(Command::Seek { secs: 200.0 }),
        ),
        (
            MediaControlEvent::Seek(SeekDirection::Forward),
            cmd(Command::Seek { secs: 25.0 }),
        ),
        (
            MediaControlEvent::Seek(SeekDirection::Backward),
            cmd(Command::Seek { secs: 15.0 }),
        ),
        (
            MediaControlEvent::SeekBy(SeekDirection::Forward, secs(10)),
            cmd(Command::Seek { secs: 30.0 }),
        ),
        (
            MediaControlEvent::SeekBy(SeekDirection::Backward, secs(30)),
            cmd(Command::Seek { secs: 0.0 }),
        ),
        (
            MediaControlEvent::SetVolume(0.5),
            cmd(Command::SetVolume(0.5)),
        ),
        (
            MediaControlEvent::SetShuffle(true),
            cmd(Command::SetShuffle(true)),
        ),
        (MediaControlEvent::Raise, Some(SessionAction::Raise)),
        (MediaControlEvent::Quit, Some(SessionAction::Quit)),
    ];
    for (event, want) in cases {
        let label = format!("{event:?}");
        assert_eq!(action(event), want, "{label}");
    }
    assert_eq!(
        to_session_event(MediaControlEvent::OpenUri("x".into())),
        None,
        "OpenUri never becomes a session event"
    );
}

#[test]
fn playback_maps_to_stopped_paused_and_playing_with_the_position() {
    let pb = |playing, stopped| Playback {
        playing,
        stopped,
        position_secs: 12.0,
    };
    let at = Some(MediaPosition(Duration::from_secs(12)));
    assert_eq!(to_media_playback(&pb(true, true)), MediaPlayback::Stopped);
    assert_eq!(
        to_media_playback(&pb(false, false)),
        MediaPlayback::Paused { progress: at }
    );
    assert_eq!(
        to_media_playback(&pb(true, false)),
        MediaPlayback::Playing { progress: at }
    );
}

#[test]
fn artwork_file_names_follow_the_mime_and_are_per_track() {
    assert_eq!(artwork_file_name(7, "image/jpeg"), "cover-7.jpg");
    assert_eq!(artwork_file_name(7, "image/png"), "cover-7.png");
    assert_eq!(
        artwork_file_name(8, "application/octet-stream"),
        "cover-8.jpg"
    );
    assert_ne!(
        artwork_file_name(1, "image/png"),
        artwork_file_name(2, "image/png"),
        "macOS caches artwork by URL, so each track needs its own file"
    );
}

#[cfg(unix)]
#[test]
fn file_urls_are_absolute_and_percent_encoded() {
    let p =
        std::path::Path::new("/Users/me/Library/Caches/Soul Audio Player/now-playing/cover-1.jpg");
    assert_eq!(
        file_url(p),
        "file:///Users/me/Library/Caches/Soul%20Audio%20Player/now-playing/cover-1.jpg"
    );
    let odd = std::path::Path::new("/tmp/AC#DC ?/Björk.png");
    assert_eq!(file_url(odd), "file:///tmp/AC%23DC%20%3F/Bj%C3%B6rk.png");
}

#[cfg(windows)]
#[test]
fn file_urls_on_windows_prefix_the_drive_and_percent_encode() {
    // The Windows drive-letter branch (`Component::Prefix`) builds `file:///C:/…`,
    // the path this platform actually runs, previously exercised only under
    // `#[cfg(unix)]`, so Windows had zero coverage of its own branch.
    let p = std::path::Path::new(r"C:\Users\me\Soul Audio Player\now-playing\cover-1.jpg");
    assert_eq!(
        file_url(p),
        "file:///C:/Users/me/Soul%20Audio%20Player/now-playing/cover-1.jpg"
    );
    // Special characters in a drive path are still percent-encoded per segment.
    let odd = std::path::Path::new(r"C:\Music\AC#DC ?\Björk.png");
    assert_eq!(
        file_url(odd),
        "file:///C:/Music/AC%23DC%20%3F/Bj%C3%B6rk.png"
    );
}

#[cfg(windows)]
#[test]
fn windows_cover_url_is_a_raw_native_path_souvlaki_can_open() {
    // souvlaki 0.9.3's SMTC backend does `url.trim_start_matches("file://")` then
    // `StorageFile::GetFileFromPathAsync(rest)`. So our Windows cover URL must leave a VALID
    // native path after that trim: the drive letter directly (NO leading slash) and NO
    // percent-encoding. The RFC `file_url` form (`file:///C:/…%20…`) leaves `/C:/…%20…`,
    // which Windows rejects with ERROR_BAD_PATHNAME (0x800700A1), the "art never reaches
    // the volume OSD" bug this guards against.
    let p = std::path::Path::new(
        r"C:\Users\a b\AppData\Local\soul-audio-player\now-playing\cover-5.png",
    );
    let url = cover_url_for_session(p);
    let after_trim = url.trim_start_matches("file://");
    assert_eq!(
        after_trim, r"C:\Users\a b\AppData\Local\soul-audio-player\now-playing\cover-5.png",
        "souvlaki feeds exactly this to GetFileFromPathAsync"
    );
    assert!(
        !after_trim.starts_with('/'),
        "no leading slash before the drive (that was the 0x800700A1 cause)"
    );
    assert!(
        !after_trim.contains('%'),
        "a raw native path, not a percent-encoded URL"
    );
}

#[test]
fn publish_artwork_writes_one_current_cover_and_prunes_old_ones() {
    let root = std::env::temp_dir().join(format!("soul_np_art_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let dir = &root;
    let cover = |b: u8| {
        Some(Cover {
            mime: "image/png".into(),
            bytes: vec![b; 16],
        })
    };
    let u1 = publish_artwork(dir, 1, cover(1)).expect("url");
    assert!(u1.starts_with("file://") && u1.ends_with("cover-1.png"));
    let u2 = publish_artwork(dir, 2, cover(2)).expect("url");
    assert!(u2.ends_with("cover-2.png"));
    let names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["cover-2.png".to_string()], "old cover pruned");
    assert_eq!(
        std::fs::read(dir.join("cover-2.png")).unwrap(),
        vec![2u8; 16]
    );
    assert_eq!(publish_artwork(dir, 3, None), None, "no art → no URL");
}
