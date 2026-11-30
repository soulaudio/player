//! Pure view-model for the Missing files settings view.
//!
//! The host hands the app a flat [`GhostView`] list (every vanished track across
//! every source). This module groups it by album, sorts it deterministically,
//! tracks which rows the user selected and whether a "Forget…" confirmation is
//! pending, and maps a relink failure to a localized message. It owns **no** Rune
//! types and does **no** I/O, so the whole thing is unit-testable: the settings
//! view only renders what this prepares, and a snapshot scene builds one directly
//! from synthetic ghosts. The view drives the actual relink/purge through the host
//! and feeds the fresh ghost list back in via [`set_ghosts`](MissingFilesModel::set_ghosts).
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use soul_player_host::{GhostView, RelinkFailure};

/// The stable identity of a missing row across sources: a uid is only unique
/// within its source, so a selection keys on `(root, uid)`.
pub(crate) type GhostKey = (PathBuf, u32);

/// One vanished track as a row under its album group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MissingTrack {
    /// The source root the track belonged to (the root a relink/purge targets).
    pub root: PathBuf,
    /// Its stable per-source uid.
    pub uid: u32,
    /// Its last-known title (empty if the file carried no title tag).
    pub title: String,
    /// Its last absolute path (where a "Locate…" dialog starts, and the row's
    /// secondary text).
    pub last_path: PathBuf,
    /// Unix seconds of the scan that first found it missing.
    pub missing_since_s: u32,
}

impl MissingTrack {
    /// The selection key for this track.
    pub(crate) fn key(&self) -> GhostKey {
        (self.root.clone(), self.uid)
    }
}

/// A group of missing tracks that shared one album within one source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MissingGroup {
    /// The source root these tracks belonged to.
    pub root: PathBuf,
    /// The root's library id (so a head can key cover data on `(source_uid,
    /// album_uid)` exactly as a live album's).
    pub source_uid: u64,
    /// The album uid the tracks shared.
    pub album_uid: u32,
    /// The album title (empty if untagged).
    pub album: String,
    /// The album artist (empty if untagged).
    pub artist: String,
    /// The folder the tracks last lived in (where a "Locate…" dialog opens).
    pub last_folder: PathBuf,
    /// The oldest "missing since" across the group's tracks (when the album first
    /// started vanishing).
    pub missing_since_s: u32,
    /// The group's tracks, sorted by last path.
    pub tracks: Vec<MissingTrack>,
}

/// Grouped, sorted, selectable Missing files state (see the module docs).
#[derive(Default)]
pub(crate) struct MissingFilesModel {
    groups: Vec<MissingGroup>,
    /// The rows the user has ticked (a subset of the live keys).
    selected: BTreeSet<GhostKey>,
    /// The keys a pending "Forget…" confirmation will purge, or `None` when no
    /// confirmation is open.
    confirm: Option<Vec<GhostKey>>,
}

impl MissingFilesModel {
    /// Build a model from a ghost list (fresh selection, no pending confirm).
    pub(crate) fn from_ghosts(ghosts: Vec<GhostView>) -> Self {
        let mut m = Self::default();
        m.set_ghosts(ghosts);
        m
    }

    /// Replace the ghost list, re-grouping and re-sorting, while preserving any
    /// still-valid selection and confirmation. A relink or purge removes keys, so
    /// this drops selected/confirmed keys that no longer exist (a purge that
    /// empties the pending confirm closes it), which is how the view keeps the list
    /// current after each action without losing the user's other ticks.
    pub(crate) fn set_ghosts(&mut self, ghosts: Vec<GhostView>) {
        self.groups = group_and_sort(ghosts);
        let live: BTreeSet<GhostKey> = self
            .groups
            .iter()
            .flat_map(|g| g.tracks.iter().map(MissingTrack::key))
            .collect();
        self.selected.retain(|k| live.contains(k));
        if let Some(keys) = &mut self.confirm {
            keys.retain(|k| live.contains(k));
            if keys.is_empty() {
                self.confirm = None;
            }
        }
    }

    /// Whether no source has a missing track (the card hides, the sub-view shows
    /// its empty state).
    pub(crate) fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// The total number of missing tracks across every group (the card's count).
    pub(crate) fn total(&self) -> usize {
        self.groups.iter().map(|g| g.tracks.len()).sum()
    }

    /// The grouped, sorted albums to render.
    pub(crate) fn groups(&self) -> &[MissingGroup] {
        &self.groups
    }

    // ---- selection ----

    /// Whether this row is ticked.
    pub(crate) fn is_selected(&self, key: &GhostKey) -> bool {
        self.selected.contains(key)
    }

    /// Tick / untick one row.
    pub(crate) fn toggle(&mut self, key: GhostKey) {
        if !self.selected.remove(&key) {
            self.selected.insert(key);
        }
    }

    /// Whether every track in group `i` is ticked (so the group checkbox reads
    /// checked). `false` for an out-of-range index or an empty group.
    pub(crate) fn group_all_selected(&self, i: usize) -> bool {
        self.groups.get(i).is_some_and(|g| {
            !g.tracks.is_empty() && g.tracks.iter().all(|t| self.selected.contains(&t.key()))
        })
    }

    /// Tick every row in group `i`, or untick them all when they are already all
    /// ticked (the group checkbox toggle). A no-op for an out-of-range index.
    pub(crate) fn toggle_group(&mut self, i: usize) {
        let select = !self.group_all_selected(i);
        if let Some(g) = self.groups.get(i) {
            for t in &g.tracks {
                if select {
                    self.selected.insert(t.key());
                } else {
                    self.selected.remove(&t.key());
                }
            }
        }
    }

    /// How many rows are ticked.
    pub(crate) fn selected_count(&self) -> usize {
        self.selected.len()
    }

    /// The ticked keys, in stable order.
    pub(crate) fn selected_keys(&self) -> Vec<GhostKey> {
        self.selected.iter().cloned().collect()
    }

    /// Clear every tick.
    pub(crate) fn clear_selection(&mut self) {
        self.selected.clear();
    }

    // ---- confirm ----

    /// Open a "Forget…" confirmation over `keys` (ignored when empty, so a
    /// mis-click with nothing selected never pops a dialog).
    pub(crate) fn ask_forget(&mut self, keys: Vec<GhostKey>) {
        if !keys.is_empty() {
            self.confirm = Some(keys);
        }
    }

    /// Open a confirmation over the current selection.
    pub(crate) fn ask_forget_selected(&mut self) {
        self.ask_forget(self.selected_keys());
    }

    /// Open a confirmation over every row in group `i`.
    pub(crate) fn ask_forget_group(&mut self, i: usize) {
        if let Some(g) = self.groups.get(i) {
            self.ask_forget(g.tracks.iter().map(MissingTrack::key).collect());
        }
    }

    /// The localized confirmation body for the pending "Forget…" (a counted
    /// family), or `None` when no confirmation is open.
    pub(crate) fn confirm_message(&self) -> Option<String> {
        self.confirm
            .as_ref()
            .map(|keys| crate::plural::tn("settings.missingFiles.forgetConfirm", keys.len()))
    }

    /// Close the pending confirmation without forgetting anything.
    pub(crate) fn cancel_confirm(&mut self) {
        self.confirm = None;
    }

    /// Consume the pending confirmation, returning the keys to purge grouped by
    /// source root (so the caller makes one `host.purge_ghosts(root, &uids)` call
    /// per root), and clearing both the confirmation and those rows' ticks. `None`
    /// when no confirmation is open.
    pub(crate) fn take_confirm(&mut self) -> Option<Vec<(PathBuf, Vec<u32>)>> {
        let keys = self.confirm.take()?;
        for k in &keys {
            self.selected.remove(k);
        }
        let mut by_root: Vec<(PathBuf, Vec<u32>)> = Vec::new();
        for (root, uid) in keys {
            match by_root.iter_mut().find(|(r, _)| *r == root) {
                Some((_, uids)) => uids.push(uid),
                None => by_root.push((root, vec![uid])),
            }
        }
        Some(by_root)
    }

    // ---- message mapping ----

    /// The localized message for a relink failure, so the view never surfaces a
    /// raw error (or a crash): each case maps to its own string.
    pub(crate) fn relink_failure_message(failure: &RelinkFailure) -> String {
        let key = match failure {
            RelinkFailure::UnknownGhost(_) => "settings.missingFiles.errorGone",
            RelinkFailure::UnknownPath(_) => "settings.missingFiles.errorNotAudio",
            RelinkFailure::UidInUse(_) => "settings.missingFiles.errorInUse",
            RelinkFailure::OutsideRoot(_) => "settings.missingFiles.errorOutside",
            RelinkFailure::UnknownRoot(_) => "settings.missingFiles.errorNoSource",
            RelinkFailure::NotSaved(_) => "settings.missingFiles.errorNotSaved",
            RelinkFailure::NotPublished(_) => "settings.missingFiles.errorNotPublished",
        };
        t!(key).to_string()
    }
}

/// The parent folder of `path`, or `path` itself when it has none (a bare file
/// name): where a "Locate…" dialog opens for a group.
fn parent_folder(path: &Path) -> PathBuf {
    path.parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| path.to_path_buf())
}

/// Group a flat ghost list by `(root, album_uid)` and sort it: groups by most
/// recently missing first (then artist, album, root, album_uid for a stable
/// order), tracks within a group by last path.
fn group_and_sort(ghosts: Vec<GhostView>) -> Vec<MissingGroup> {
    let mut groups: Vec<MissingGroup> = Vec::new();
    for g in ghosts {
        let track = MissingTrack {
            root: g.root.clone(),
            uid: g.uid,
            title: g.title,
            last_path: g.last_path,
            missing_since_s: g.missing_since_s,
        };
        match groups
            .iter_mut()
            .find(|grp| grp.root == g.root && grp.album_uid == g.album_uid)
        {
            Some(grp) => {
                grp.missing_since_s = grp.missing_since_s.min(track.missing_since_s);
                grp.tracks.push(track);
            }
            None => {
                let last_folder = parent_folder(&track.last_path);
                groups.push(MissingGroup {
                    root: g.root,
                    source_uid: g.source_uid,
                    album_uid: g.album_uid,
                    album: g.album,
                    artist: g.artist,
                    last_folder,
                    missing_since_s: track.missing_since_s,
                    tracks: vec![track],
                });
            }
        }
    }
    for grp in &mut groups {
        grp.tracks.sort_by(|a, b| a.last_path.cmp(&b.last_path));
    }
    groups.sort_by(|a, b| {
        b.missing_since_s
            .cmp(&a.missing_since_s)
            .then_with(|| a.artist.cmp(&b.artist))
            .then_with(|| a.album.cmp(&b.album))
            .then_with(|| a.root.cmp(&b.root))
            .then_with(|| a.album_uid.cmp(&b.album_uid))
    });
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_player_host::GhostReason;

    /// A ghost under the single test root `/music` (hardcoded so the helper stays
    /// within clippy's argument limit).
    fn ghost(
        uid: u32,
        album_uid: u32,
        artist: &str,
        album: &str,
        title: &str,
        last_path: &str,
        missing_since_s: u32,
    ) -> GhostView {
        GhostView {
            root: PathBuf::from("/music"),
            source_uid: 0xDEAD_BEEF_0000_0001,
            uid,
            album_uid,
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.to_string(),
            last_path: PathBuf::from(last_path),
            missing_since_s,
            reason: GhostReason::Missing,
        }
    }

    /// Two albums under one source: "Blue" (two tracks, missing earlier) and
    /// "Red" (one track, missing later).
    fn sample() -> Vec<GhostView> {
        vec![
            // Given out of order and out of sort to prove the model orders them.
            ghost(2, 10, "Joni", "Blue", "River", "/music/Blue/02.flac", 100),
            ghost(3, 20, "King", "Red", "Crimson", "/music/Red/01.flac", 200),
            ghost(1, 10, "Joni", "Blue", "Case", "/music/Blue/01.flac", 100),
        ]
    }

    #[test]
    fn grouping_sorting_selection_confirm_and_message_mapping() {
        let _locale = crate::config::use_test_locale("en");
        let mut m = MissingFilesModel::from_ghosts(sample());

        // --- grouping + sorting ---
        assert!(!m.is_empty());
        assert_eq!(m.total(), 3, "three missing tracks in total");
        let groups = m.groups();
        assert_eq!(groups.len(), 2, "grouped into two albums");
        // Red is most-recently missing (200 > 100), so it sorts first.
        assert_eq!(groups[0].album, "Red");
        assert_eq!(groups[0].tracks.len(), 1);
        assert_eq!(groups[0].last_folder, PathBuf::from("/music/Red"));
        assert_eq!(groups[1].album, "Blue");
        assert_eq!(groups[1].artist, "Joni");
        assert_eq!(
            groups[1].missing_since_s, 100,
            "the group's earliest vanish"
        );
        // Blue's two tracks are ordered by last path: 01 before 02.
        let blue_titles: Vec<&str> = groups[1].tracks.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(blue_titles, vec!["Case", "River"]);

        // --- selection ---
        let river_key = (PathBuf::from("/music"), 2u32);
        assert!(!m.is_selected(&river_key));
        m.toggle(river_key.clone());
        assert!(m.is_selected(&river_key));
        assert_eq!(m.selected_count(), 1);
        // Toggling the whole Blue group (index 1) selects both its tracks.
        assert!(!m.group_all_selected(1));
        m.toggle_group(1);
        assert!(m.group_all_selected(1));
        assert_eq!(m.selected_count(), 2, "both Blue tracks are now ticked");

        // --- confirm (counted message, grouped purge payload) ---
        assert!(m.confirm_message().is_none(), "no confirmation open yet");
        m.ask_forget_selected();
        let msg = m.confirm_message().expect("a confirmation is open");
        assert!(
            msg.contains('2'),
            "the confirmation counts the tracks: {msg}"
        );
        assert!(
            msg.contains("can't be played"),
            "the confirmation explains playlists keep their entries: {msg}"
        );
        // Cancelling closes it and keeps the ticks.
        m.cancel_confirm();
        assert!(
            m.confirm_message().is_none(),
            "cancel closes the confirmation"
        );
        assert_eq!(m.selected_count(), 2);
        // Re-open and consume: the payload is grouped by root, ticks are cleared.
        m.ask_forget_selected();
        let payload = m.take_confirm().expect("pending confirm");
        assert_eq!(payload.len(), 1, "both tracks share one root");
        assert_eq!(payload[0].0, PathBuf::from("/music"));
        let mut uids = payload[0].1.clone();
        uids.sort_unstable();
        assert_eq!(uids, vec![1, 2]);
        assert_eq!(m.selected_count(), 0, "forgetting clears the ticks");
        assert!(
            m.confirm_message().is_none(),
            "taking the confirm closes it"
        );

        // --- set_ghosts prunes stale selection ---
        m.toggle((PathBuf::from("/music"), 3)); // select Crimson
        // A fresh list without Crimson (it was purged) drops it from the selection.
        let remaining = vec![ghost(
            1,
            10,
            "Joni",
            "Blue",
            "Case",
            "/music/Blue/01.flac",
            100,
        )];
        m.set_ghosts(remaining);
        assert_eq!(m.total(), 1);
        assert_eq!(m.selected_count(), 0, "the purged row left the selection");

        // --- relink failure message mapping (localized, never a crash) ---
        assert_eq!(
            MissingFilesModel::relink_failure_message(&RelinkFailure::OutsideRoot(PathBuf::from(
                "/elsewhere/x.flac"
            ))),
            "Choose a file inside this source folder"
        );
        assert_eq!(
            MissingFilesModel::relink_failure_message(&RelinkFailure::NotSaved("disk full".into())),
            "That change could not be saved, so it was undone"
        );
        // UidInUse (which the public flow cannot produce, so its wiring is only
        // exercisable here) maps to its own localized message, not a fallback.
        assert_eq!(
            MissingFilesModel::relink_failure_message(&RelinkFailure::UidInUse(PathBuf::from(
                "/music/other.flac"
            ))),
            "Another track already uses that file"
        );
        assert_eq!(
            MissingFilesModel::relink_failure_message(&RelinkFailure::NotPublished(
                "rebake failed".into()
            )),
            "Saved, but a rescan is needed before it shows"
        );
        // Every variant maps to a non-empty message (no panic, no blank).
        for f in [
            RelinkFailure::UnknownGhost(1),
            RelinkFailure::UnknownPath(PathBuf::from("x")),
            RelinkFailure::UidInUse(PathBuf::from("y")),
            RelinkFailure::OutsideRoot(PathBuf::from("z")),
            RelinkFailure::UnknownRoot(PathBuf::from("w")),
            RelinkFailure::NotSaved("e".into()),
            RelinkFailure::NotPublished("e".into()),
        ] {
            assert!(!MissingFilesModel::relink_failure_message(&f).is_empty());
        }
    }
}
