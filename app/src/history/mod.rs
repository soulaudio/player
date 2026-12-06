//! Per-device listening history: an in-memory play-event log (the core
//! `soul-audio-history` engine) plus atomic persistence to `history.bin`.
//! Recording is opt-in (`Config::history_enabled`); when off this store is
//! inert and no file is written. Identity is the durable `TrackRef`.

mod recorder;

pub(crate) use recorder::{Recorder, TickInput};

use soul_audio_history::{History, PlayEvent, TimeWindow, Totals, codec};
use std::path::Path;

/// Owns the in-memory history and its on-disk file. Lives on `State` (the app
/// owns the config dir and the tick stream; see the plan rationale).
pub(crate) struct HistoryStore {
    history: History,
    enabled: bool,
    recorder: Recorder,
}

impl HistoryStore {
    /// An empty, disabled store (used before config is read, and in tests).
    #[allow(dead_code)] // only called from tests right now
    pub(crate) fn new_disabled() -> Self {
        Self {
            history: History::new(),
            enabled: false,
            recorder: Recorder::new(),
        }
    }

    /// Load the persisted log (if any) from `history.bin`, optionally pruning
    /// anything older than `retention_cutoff` (Unix seconds) and persisting
    /// back when pruning actually dropped something. `enabled` governs
    /// whether `record` does anything from here on.
    pub(crate) fn load(enabled: bool, retention_cutoff: Option<u64>) -> Self {
        let mut history = History::new();
        if let Some(path) = crate::config::history_path()
            && let Ok(bytes) = std::fs::read(&path)
            && let Ok(body) = codec::read_header(&bytes)
        {
            history = History::from_events(codec::decode_events(&bytes[body..]));
        }
        let mut store = Self {
            history,
            enabled,
            recorder: Recorder::new(),
        };
        if let Some(cutoff) = retention_cutoff {
            let dropped = store.history.prune_before(cutoff);
            if dropped > 0 {
                store.persist();
            }
        }
        store
    }

    /// Whether recording is currently on.
    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    /// Flip whether `record` does anything (the Settings → Music Data toggle).
    pub(crate) fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
    }

    /// Read access to the in-memory log, for `State` accessors and the Tick hook.
    pub(crate) fn history(&self) -> &History {
        &self.history
    }

    /// The tick-to-`PlayEvent` recorder, for the Tick hook to drive.
    pub(crate) fn recorder_mut(&mut self) -> &mut Recorder {
        &mut self.recorder
    }

    /// Append a finalized play and persist, unless recording is disabled (a
    /// disabled store is inert: no event is kept and no file is written).
    pub(crate) fn record(&mut self, ev: PlayEvent) {
        if !self.enabled {
            return;
        }
        self.history.record(ev);
        self.persist();
    }

    /// Drop everything recorded before `cutoff_unix` (Unix seconds) and persist.
    pub(crate) fn prune(&mut self, cutoff_unix: u64) {
        self.history.prune_before(cutoff_unix);
        self.persist();
    }

    /// Clear Settings → Music Data "Clear listening history": empty the
    /// in-memory log and delete `history.bin`.
    pub(crate) fn clear(&mut self) {
        self.history = History::new();
        if let Some(path) = crate::config::history_path() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Lifetime listening totals, a convenience passthrough of
    /// `history().totals(TimeWindow::ALL)`.
    pub(crate) fn totals(&self) -> Totals {
        self.history.totals(TimeWindow::ALL)
    }

    /// Settings → Music Data "Export my data": the whole log as JSON. `History`
    /// itself carries no `Serialize` impl (only its derived index does not
    /// need to persist), so this exports the append-only event log, which is
    /// the full source of truth (the aggregate index is always rebuilt from
    /// it, never persisted, see `soul_audio_history`'s crate docs).
    pub(crate) fn export_json(&self, path: &Path) -> std::io::Result<()> {
        let body =
            serde_json::to_vec_pretty(self.history.events()).map_err(std::io::Error::other)?;
        std::fs::write(path, body)
    }

    /// Encode the whole log and write it atomically+durably.
    fn persist(&self) {
        let Some(path) = crate::config::history_path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut bytes =
            Vec::with_capacity(codec::HEADER_LEN + self.history.len() * codec::RECORD_LEN);
        codec::write_header(&mut bytes);
        let mut rec = [0u8; codec::RECORD_LEN];
        for e in self.history.events() {
            if codec::encode_event(e, &mut rec).is_ok() {
                bytes.extend_from_slice(&rec);
            }
        }
        if let Err(err) = crate::config::durable_write(&path, &bytes) {
            tracing::warn!(error = %err, "could not persist listening history");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_audio_history::{PlayEvent, PlayFlags, TrackRef};

    #[test]
    fn a_disabled_store_is_empty() {
        let s = HistoryStore::new_disabled();
        assert_eq!(s.history.len(), 0);
        assert!(!s.enabled);
    }

    fn tref(uid: u32) -> TrackRef {
        TrackRef { source_uid: 1, uid }
    }
    fn ev(uid: u32, started_at: u64, ms: u32) -> PlayEvent {
        PlayEvent {
            track: tref(uid),
            started_at,
            ms_played: ms,
            flags: PlayFlags(0),
            audio_key: None,
        }
    }

    #[test]
    fn record_then_reload_round_trips() {
        let _g = crate::config::use_test_config_dir();
        let mut s = HistoryStore::load(true, None);
        s.record(ev(1, 1_000, 200_000));
        s.record(ev(2, 1_200, 100_000));
        assert_eq!(s.history().len(), 2);
        let reloaded = HistoryStore::load(true, None);
        assert_eq!(reloaded.history().len(), 2);
        assert_eq!(reloaded.history().play_count(&tref(1)), 1);
    }

    #[test]
    fn disabled_store_records_nothing_and_writes_no_file() {
        let _g = crate::config::use_test_config_dir();
        let mut s = HistoryStore::load(false, None);
        s.record(ev(1, 1_000, 200_000));
        assert_eq!(s.history().len(), 0);
        assert!(!crate::config::history_path().unwrap().exists());
    }

    #[test]
    fn prune_drops_events_before_the_cutoff() {
        let _g = crate::config::use_test_config_dir();
        let mut s = HistoryStore::load(true, None);
        s.record(ev(1, 1_000, 200_000));
        s.record(ev(2, 5_000, 200_000));
        s.prune(3_000);
        assert_eq!(s.history().len(), 1);
        assert_eq!(HistoryStore::load(true, None).history().len(), 1);
    }

    #[test]
    fn clear_empties_and_removes_the_file() {
        let _g = crate::config::use_test_config_dir();
        let mut s = HistoryStore::load(true, None);
        s.record(ev(1, 1_000, 200_000));
        s.clear();
        assert_eq!(s.history().len(), 0);
        assert!(!crate::config::history_path().unwrap().exists());
    }

    #[test]
    fn export_json_writes_parseable_content() {
        let _g = crate::config::use_test_config_dir();
        let mut s = HistoryStore::load(true, None);
        s.record(ev(1, 1_000, 200_000));
        let out = crate::config::soul_player_dir()
            .unwrap()
            .join("export.json");
        s.export_json(&out).unwrap();
        let body = std::fs::read_to_string(&out).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&body).expect("export is valid JSON");
        let arr = parsed.as_array().expect("export is a JSON array of events");
        assert_eq!(arr.len(), 1);
        assert!(arr[0].get("started_at").is_some());
    }
}
