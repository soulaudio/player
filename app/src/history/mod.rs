//! Per-device listening history: an in-memory play-event log (the core
//! `soul-audio-history` engine) plus atomic persistence to `history.bin`.
//! Recording is opt-in (`Config::history_enabled`); when off this store is
//! inert and no file is written. Identity is the durable `TrackRef`.

mod recorder;

pub(crate) use recorder::Recorder;

use soul_audio_history::History;

/// Owns the in-memory history and its on-disk file. Lives on `State` (the app
/// owns the config dir and the tick stream; see the plan rationale).
#[allow(dead_code)] // constructed here; wired into `State` in Task 6
pub(crate) struct HistoryStore {
    history: History,
    enabled: bool,
    recorder: Recorder,
}

impl HistoryStore {
    /// An empty, disabled store (used before config is read, and in tests).
    #[allow(dead_code)] // called from `State` construction in Task 6
    pub(crate) fn new_disabled() -> Self {
        Self {
            history: History::new(),
            enabled: false,
            recorder: Recorder::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disabled_store_is_empty() {
        let s = HistoryStore::new_disabled();
        assert_eq!(s.history.len(), 0);
        assert!(!s.enabled);
    }
}
