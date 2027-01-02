//! The loader's view of a library: how a track id becomes bytes and a decoder.

use soul_audio_desktop::{OwnedDecoder, ReadSeek, open_seekable_src, open_track};

use crate::library::PlaybackDecoder;
use crate::types::TrackSegment;

/// Resolves a track id to a local file path for the loader. `Library` resolves
/// it locally; a host-side adapter can resolve remote ids by fetching them.
pub trait TrackSource: Send + Sync {
    /// Resolve a track id to the local file path the loader should open, or `None`
    /// when the id doesn't resolve (unknown, or an unavailable source).
    fn path_of(&self, id: u32) -> Option<std::path::PathBuf>;

    /// The tag-derived duration (seconds), used by the pump's Tick fallback when
    /// the decoder itself can't report a length. Defaults to "unknown" so an
    /// implementor only needs this when it has a cheaper-than-decoding answer.
    fn duration_of(&self, _id: u32) -> Option<f64> {
        None
    }

    /// The retag-stable audio content key for track `id` (`Catalog::audio_key`), the
    /// key the hybrid-ReplayGain loudness cache is stamped under so a measurement
    /// survives a move/rename and a metadata-only retag. Defaults to `None` for a
    /// source that has no content key (a headless test stub).
    fn audio_key(&self, _id: u32) -> Option<u64> {
        None
    }

    /// The track ids that share `id`'s album (including `id`), for whole-album
    /// loudness normalization. Empty when the source can't group by album (a remote
    /// or stub source) or the id is unknown; the caller then falls back to per-track
    /// gain. Called only off the hot path (an untagged album under Auto album mode).
    fn album_members(&self, _id: u32) -> Vec<u32> {
        Vec::new()
    }

    /// Open track `id`'s bytes without needing a path: the seam a platform
    /// source with no local file path (an Android content URI, an iOS
    /// security-scoped file) implements. The default opens
    /// [`path_of`](Self::path_of) as a local file.
    ///
    /// # Errors
    /// When the id does not resolve or the bytes cannot be opened.
    fn open_reader(&self, id: u32) -> anyhow::Result<Box<dyn ReadSeek + Send>> {
        let path = self
            .path_of(id)
            .ok_or_else(|| anyhow::anyhow!("no path for track id {id}"))?;
        Ok(Box::new(std::fs::File::open(path)?))
    }

    /// Open the decoder for track `id`, what the loader thread calls to build
    /// the `OwnedDecoder` it hands to the pump. The default opens the local
    /// file at [`path_of`](Self::path_of) with [`open_track`] (all `Library`
    /// needs), or decodes [`open_reader`](Self::open_reader)'s bytes when the
    /// source has no path. A source that can decode bytes it
    /// doesn't have sitting on local disk (a remote server, streamed over HTTP
    /// Range) overrides this instead of materializing a path first, see
    /// `soul_player_host::remote::RemoteLibrary::open_decoder`.
    fn open_decoder(&self, id: u32) -> anyhow::Result<OwnedDecoder> {
        match self.path_of(id) {
            Some(path) => open_track(&path),
            None => open_seekable_src(self.open_reader(id)?),
        }
    }

    /// The sample range `id` plays within its shared image file, for a cue-sheet
    /// virtual track. Defaults to `None` (an ordinary, whole-file track); only
    /// `Library` overrides this (its tracks can be cue-sheet virtual tracks).
    fn segment_of(&self, _id: u32) -> Option<TrackSegment> {
        None
    }

    /// Open the decoder the loader hands to the pump for playback: a whole-file
    /// [`PlaybackDecoder::Whole`] by default, via [`open_decoder`](Self::open_decoder).
    /// `Library` overrides this to return [`PlaybackDecoder::Range`] for a
    /// cue-sheet virtual track (one [`segment_of`](Self::segment_of) range of its
    /// shared image file) instead of the whole file. A source whose tracks are
    /// never segmented (a remote server) keeps this default.
    fn open_playback(&self, id: u32) -> anyhow::Result<PlaybackDecoder> {
        Ok(PlaybackDecoder::Whole(self.open_decoder(id)?))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;
    use crate::actor::AudioPlayer;
    use crate::driver::OutputConfig;
    use crate::testutil::{NullSink, wav};
    use crate::types::{Command, Event, PlayState};

    /// A source with no file paths at all: its bytes only come through
    /// `open_reader` (as on a platform that hands out content URIs).
    struct PathFree(Vec<u8>);
    impl TrackSource for PathFree {
        fn path_of(&self, _id: u32) -> Option<std::path::PathBuf> {
            None
        }
        fn open_reader(&self, _id: u32) -> anyhow::Result<Box<dyn ReadSeek + Send>> {
            Ok(Box::new(std::io::Cursor::new(self.0.clone())))
        }
    }

    #[test]
    fn the_default_reader_opens_the_file_at_path_of() {
        struct AtPath(std::path::PathBuf);
        impl TrackSource for AtPath {
            fn path_of(&self, _id: u32) -> Option<std::path::PathBuf> {
                Some(self.0.clone())
            }
        }
        let path = std::env::temp_dir().join(format!("sas_reader_{}.wav", std::process::id()));
        std::fs::write(&path, wav(48_000, 4_800)).unwrap();
        let mut bytes = Vec::new();
        let mut reader = AtPath(path.clone()).open_reader(0).unwrap();
        std::io::Read::read_to_end(&mut reader, &mut bytes).unwrap();
        drop(reader);
        let _ = std::fs::remove_file(&path);
        assert_eq!(bytes, wav(48_000, 4_800));
        assert!(PathFree(Vec::new()).path_of(0).is_none());
    }

    #[test]
    fn a_source_with_no_paths_plays_through_open_reader() {
        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let source: Arc<dyn TrackSource> = Arc::new(PathFree(wav(48_000, 96_000)));
        let player = AudioPlayer::spawn(
            |_cfg| Ok(NullSink::new(48_000, 2)),
            || NullSink::new(48_000, 2),
            Arc::new(Mutex::new(OutputConfig::default())),
            source,
            move |ev| {
                let _ = ev_tx.send(ev);
            },
            || None,
        );
        player.send(Command::PlayContext {
            ids: vec![0],
            start: 0,
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut playing = false;
        while std::time::Instant::now() < deadline && !playing {
            match ev_rx.recv_timeout(Duration::from_millis(250)) {
                Ok(Event::Tick(t)) => {
                    playing = t.now_playing_id == Some(0) && t.state == PlayState::Playing;
                }
                Ok(Event::PlaybackFailed { .. }) => panic!("the path-free track failed to open"),
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(
            playing,
            "a track with no path plays from open_reader's bytes"
        );
    }
}
