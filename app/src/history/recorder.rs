//! Turns the playback tick stream into recorded [`PlayEvent`]s. Pure: no
//! clock, host, or filesystem access; the caller supplies `now_unix`, the
//! durable `track_ref`, and the position/duration read from `State`/the
//! outgoing `TrackView`.

use soul_audio_history::{PlayEvent, PlayFlags, TrackRef, scrobble};

/// The per-tick facts the recorder needs, extracted by the caller from the
/// backend `Tick` and the current track's `TrackView`.
#[allow(dead_code)] // wired in Task 6
pub(crate) struct TickInput {
    /// The durable identity of the track the tick is about. `None` means no
    /// durable key (ephemeral source / unresolved); such a listen is dropped
    /// on finalize.
    #[allow(dead_code)] // wired in Task 6
    pub track_ref: Option<TrackRef>,
    #[allow(dead_code)] // wired in Task 6
    pub position_secs: f64,
    #[allow(dead_code)] // wired in Task 6
    pub duration_secs: f64,
    #[allow(dead_code)] // wired in Task 6
    pub now_unix: u64,
    #[allow(dead_code)] // wired in Task 6
    pub playing: bool,
}

/// What we are accumulating for the currently-playing track.
#[allow(dead_code)] // wired in Task 6
struct InProgress {
    id: u32,
    track_ref: Option<TrackRef>,
    started_at: u64,
    last_pos_secs: f64,
    duration_secs: f64,
    chosen: bool,
}

/// Turns the tick stream into finalized `PlayEvent`s. Pure: clock, identity,
/// and playback facts are all supplied by the caller.
pub(crate) struct Recorder {
    current: Option<InProgress>,
}

impl Recorder {
    pub(crate) fn new() -> Self {
        Self { current: None }
    }

    /// Fold one tick. Returns a finalized `PlayEvent` when the current track
    /// just ended (a track change or stop). `user_chosen` applies to the
    /// track that is STARTING on this tick (the new `now_playing_id`).
    #[allow(dead_code)] // wired in Task 6
    pub(crate) fn observe(
        &mut self,
        now_playing_id: Option<u32>,
        tick: TickInput,
        user_chosen: bool,
    ) -> Option<PlayEvent> {
        // Same track still playing: just update how far it has got.
        if let Some(cur) = self.current.as_mut()
            && Some(cur.id) == now_playing_id
        {
            cur.last_pos_secs = tick.position_secs.max(cur.last_pos_secs);
            if tick.duration_secs > 0.0 {
                cur.duration_secs = tick.duration_secs;
            }
            return None;
        }

        // The track changed (or stopped): finalize the outgoing one, then
        // begin tracking the new one (if any).
        let finished = self.finalize();
        self.current = now_playing_id.map(|id| InProgress {
            id,
            track_ref: tick.track_ref,
            started_at: tick.now_unix,
            last_pos_secs: tick.position_secs,
            duration_secs: tick.duration_secs,
            chosen: user_chosen,
        });
        finished
    }

    /// Finalize the current in-progress track (on Stop/quit), if any and
    /// durable.
    #[allow(dead_code)] // wired in Task 6
    pub(crate) fn finalize(&mut self) -> Option<PlayEvent> {
        let cur = self.current.take()?;
        let track = cur.track_ref?; // no durable key -> drop this listen
        let listened = cur.last_pos_secs.min(if cur.duration_secs > 0.0 {
            cur.duration_secs
        } else {
            cur.last_pos_secs
        });
        let ms_played = (listened * 1000.0).round().clamp(0.0, u32::MAX as f64) as u32;
        let len_s = cur.duration_secs.round().clamp(0.0, u32::MAX as f64) as u32;
        let listened_s = listened.round().clamp(0.0, u32::MAX as f64) as u32;
        let mut flags = 0u8;
        if cur.chosen {
            flags |= PlayFlags::CHOSEN_BY_USER;
        }
        if scrobble::qualifies(len_s, listened_s) {
            if cur.duration_secs > 0.0 && listened_s >= len_s {
                flags |= PlayFlags::COMPLETED;
            }
        } else {
            flags |= PlayFlags::SKIPPED;
        }
        Some(PlayEvent {
            track,
            started_at: cur.started_at,
            ms_played,
            flags: PlayFlags(flags),
            audio_key: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_audio_history::{PlayFlags, TrackRef};

    fn tref(uid: u32) -> TrackRef {
        TrackRef {
            source_uid: 0x00A1_1CE5_0000_0001,
            uid,
        }
    }
    fn at(track_ref: Option<TrackRef>, pos: f64, dur: f64, now: u64) -> TickInput {
        TickInput {
            track_ref,
            position_secs: pos,
            duration_secs: dur,
            now_unix: now,
            playing: true,
        }
    }

    #[test]
    fn a_full_listen_is_a_completed_play() {
        let mut r = Recorder::new();
        // Track 1 becomes current at t=1000, chosen by the user.
        assert!(
            r.observe(Some(1), at(Some(tref(1)), 0.0, 200.0, 1_000), true)
                .is_none()
        );
        // ... it plays to ~200s (sampled), then track 2 starts (auto-advance) at t=1200.
        assert!(
            r.observe(Some(1), at(Some(tref(1)), 200.0, 200.0, 1_200), false)
                .is_none()
        );
        let ev = r
            .observe(Some(2), at(Some(tref(2)), 0.0, 180.0, 1_200), false)
            .expect("finalized t1");
        assert_eq!(ev.track, tref(1));
        assert_eq!(ev.started_at, 1_000);
        assert_eq!(ev.ms_played, 200_000);
        assert!(!ev.flags.skipped());
        assert_ne!(ev.flags.0 & PlayFlags::COMPLETED, 0);
        assert_ne!(ev.flags.0 & PlayFlags::CHOSEN_BY_USER, 0);
    }

    #[test]
    fn a_short_listen_under_the_threshold_is_a_skip() {
        let mut r = Recorder::new();
        r.observe(Some(1), at(Some(tref(1)), 0.0, 200.0, 1_000), true);
        // Only 10s of a 200s track, then skipped to track 2.
        r.observe(Some(1), at(Some(tref(1)), 10.0, 200.0, 1_010), false);
        let ev = r
            .observe(Some(2), at(Some(tref(2)), 0.0, 10.0, 1_010), true)
            .expect("finalized t1");
        assert_eq!(ev.track, tref(1));
        assert_eq!(ev.ms_played, 10_000);
        assert!(ev.flags.skipped());
        assert_eq!(ev.flags.0 & PlayFlags::COMPLETED, 0);
    }

    #[test]
    fn user_chosen_applies_to_the_track_the_user_started() {
        let mut r = Recorder::new();
        // Auto-started track 1 (not chosen).
        r.observe(Some(1), at(Some(tref(1)), 0.0, 200.0, 1_000), false);
        r.observe(Some(1), at(Some(tref(1)), 200.0, 200.0, 1_200), false);
        // User presses Next -> track 2 (chosen). Finalizing t1 must NOT be chosen.
        let ev1 = r
            .observe(Some(2), at(Some(tref(2)), 0.0, 180.0, 1_200), true)
            .unwrap();
        assert_eq!(ev1.flags.0 & PlayFlags::CHOSEN_BY_USER, 0);
        // Finish t2 -> it WAS chosen.
        let ev2 = r.observe(None, at(None, 0.0, 0.0, 1_380), false).unwrap();
        assert_eq!(ev2.track, tref(2));
        assert_ne!(ev2.flags.0 & PlayFlags::CHOSEN_BY_USER, 0);
    }

    #[test]
    fn an_unresolvable_track_ref_is_dropped() {
        let mut r = Recorder::new();
        r.observe(
            Some(7),
            at(None /* no durable ref */, 0.0, 200.0, 1_000),
            true,
        );
        r.observe(Some(7), at(None, 200.0, 200.0, 1_200), false);
        assert!(
            r.observe(Some(8), at(Some(tref(8)), 0.0, 100.0, 1_200), false)
                .is_none()
        );
    }

    #[test]
    fn finalize_emits_the_last_in_progress_track() {
        let mut r = Recorder::new();
        r.observe(Some(1), at(Some(tref(1)), 0.0, 200.0, 1_000), true);
        r.observe(Some(1), at(Some(tref(1)), 150.0, 200.0, 1_150), false);
        let ev = r.finalize().expect("finalize t1");
        assert_eq!(ev.track, tref(1));
        assert_eq!(ev.ms_played, 150_000);
        assert!(r.finalize().is_none()); // idempotent
    }
}
