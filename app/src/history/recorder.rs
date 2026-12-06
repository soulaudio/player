//! Stub for the play-event recorder. Replaced in a later task with the real
//! tick-driven recording logic (debounce, scrobble threshold, etc).

#[allow(dead_code)] // replaced by the real recorder in Task 2
pub(crate) struct Recorder;

impl Recorder {
    #[allow(dead_code)] // called from `HistoryStore::new_disabled`, wired into `State` in Task 6
    pub(crate) fn new() -> Self {
        Self
    }
}
