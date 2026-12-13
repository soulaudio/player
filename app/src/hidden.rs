//! The on-disk "hidden from album" store: the set of tracks a user has hidden
//! from a specific album's tracklist (Spotify's "Hide this song"). A hidden
//! track stays in the library, plays normally everywhere else, and keeps its row
//! on the album page (greyed and inert); it is only dropped from the play context
//! when that album is played as a unit (Play-All, a row click, auto-advance).
//!
//! Durable like a playlist entry (see [`crate::playlists::store`]): a hidden
//! track is captured by its stable identity, not its volatile id, so hiding
//! survives a rescan that renumbers ids or a move that changes its path. Each
//! entry carries, strongest first, its [`TrackRef`] (the `.soulidx` v9
//! `(source_uid, uid)`), its content [`HexU64`] audio key, its MusicBrainz id,
//! and finally its [`TrackLocator`] (always present) as the last-resort match.
//!
//! The whole store is one small `hidden.toml` (a user hides a handful of tracks,
//! not thousands), written atomically (temp file + rename) so a crash mid-write
//! can never truncate it. The album an entry belongs to is named by its durable
//! identity ([`album_key`]), so two same-title albums never share a hidden set.
#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use soul_player_host::{HexU64, TrackLocator, TrackRef};

use crate::config;
use crate::covers::AlbumIdentity;

/// Where the hidden-from-album store lives on disk:
/// `<managed-library-root>/.soul/hidden.toml` once a managed library is
/// configured, else `<config-dir>/hidden.toml`. Mirrors
/// [`crate::playlists::store::playlist_store_path`] so both durable stores sit
/// beside each other under the same root.
fn hidden_store_path() -> PathBuf {
    let (managed_root, _template, _strategy) = config::load_managed_library();
    if let Some(root) = managed_root {
        return root.join(".soul").join("hidden.toml");
    }
    config::soul_player_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("hidden.toml")
}

/// The canonical string key for the album a hidden entry belongs to, derived
/// from its durable [`AlbumIdentity`]: a `uid:<16 hex source>:<album uid>` for a
/// located album (stable across a rescan), else `path:<identity key>` for an
/// ephemeral source or a title-only fallback. Stable and collision-free between
/// the two forms (the `uid:` / `path:` prefix keeps a uid from ever colliding
/// with a path key).
pub(crate) fn album_key(identity: &AlbumIdentity) -> String {
    match identity {
        AlbumIdentity::Uid {
            source_uid,
            album_uid,
        } => format!("uid:{source_uid:016x}:{album_uid}"),
        AlbumIdentity::Path(key) => format!("path:{key}"),
    }
}

/// A track's durable identity, captured when it is hidden (or built for a
/// candidate track being tested for membership). The locator is always present;
/// the stronger keys are `None` on an ephemeral source or an untagged file, which
/// simply falls back to the next key down, and ultimately the locator.
#[derive(Clone, Debug)]
pub(crate) struct TrackKey {
    /// The on-disk / remote locator; the weakest, always-present match key.
    pub locator: TrackLocator,
    /// The `.soulidx` v9 `(source_uid, uid)` ref; the strongest match key.
    pub track_ref: Option<TrackRef>,
    /// The content audio key (the `0` untagged sentinel dropped), a move-stable fallback.
    pub audio_key: Option<HexU64>,
    /// The MusicBrainz recording id, the last resort before the locator.
    pub mbid: Option<String>,
}

impl TrackKey {
    /// Whether this track is the one `entry` names, comparing by the strongest
    /// identity the two share: a ref match is decisive, else an audio-key match,
    /// else an MBID match, else the locator. A key present on both sides settles
    /// the question (equal -> same track, unequal -> different), so two tracks
    /// with distinct refs are never conflated even if a weaker key happens to
    /// line up.
    fn matches(&self, entry: &StoredEntry) -> bool {
        if let (Some(a), Some(b)) = (self.track_ref, entry.track_ref) {
            return a == b;
        }
        if let (Some(a), Some(b)) = (self.audio_key, entry.audio_key) {
            return a == b;
        }
        if let (Some(a), Some(b)) = (&self.mbid, &entry.mbid) {
            return a == b;
        }
        self.locator == entry.locator
    }
}

/// `hidden.toml`'s on-disk shape: a single flat array of entries, each tagging
/// the album it belongs to. Flat (not an album -> tracks map) so the nested
/// `locator` table stays a simple `[hidden.locator]` sub-table, exactly the
/// proven `[[entries]]` + `[entries.locator]` shape a playlist uses.
#[derive(Debug, Default, Serialize, Deserialize)]
struct HiddenFile {
    #[serde(default)]
    hidden: Vec<StoredEntry>,
}

/// One hidden track, scoped to an album by [`StoredEntry::album`]. The identity
/// fields mirror a playlist entry's (ref / audio key / MBID / locator), minus the
/// display snapshot: a hidden row renders live library data, never a snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredEntry {
    /// The owning album's [`album_key`].
    album: String,
    /// The track's locator (always present), serialized as the `[hidden.locator]`
    /// sub-table (`kind` + `path`), the same shape a playlist entry uses.
    locator: TrackLocator,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    track_ref: Option<TrackRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio_key: Option<HexU64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mbid: Option<String>,
}

/// The loaded hidden-from-album store: every hidden entry across all albums. Kept
/// as a flat vec (a user hides a handful of tracks total), scanned by album key.
#[derive(Default)]
pub(crate) struct HiddenStore {
    entries: Vec<StoredEntry>,
}

impl HiddenStore {
    /// Load the store from `hidden.toml`: a missing or garbled file yields an
    /// empty store (hiding is additive, so a lost file simply unhides everything
    /// rather than failing the app). Never panics.
    pub fn load() -> Self {
        let path = hidden_store_path();
        let Ok(body) = fs::read_to_string(&path) else {
            return Self::default();
        };
        match toml::from_str::<HiddenFile>(&body) {
            Ok(file) => Self {
                entries: file.hidden,
            },
            Err(_) => Self::default(),
        }
    }

    /// Rewrite `hidden.toml` from the current state (best-effort, atomic). The
    /// write goes to a temp file in the same directory, then renames over the
    /// target, so a reader always sees either the old complete file or the new
    /// one, never a half-written one. An empty store writes an empty file rather
    /// than deleting it, which keeps the on-disk state explicit.
    fn persist(&self) {
        let path = hidden_store_path();
        if let Some(dir) = path.parent()
            && fs::create_dir_all(dir).is_err()
        {
            return;
        }
        let file = HiddenFile {
            hidden: self.entries.clone(),
        };
        let Ok(body) = toml::to_string_pretty(&file) else {
            return;
        };
        let tmp = path.with_extension("toml.tmp");
        if fs::write(&tmp, body).is_ok() && fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    }

    /// Whether album `album` has no hidden tracks: the O(1)-ish early-out the
    /// album page takes so a page with nothing hidden (the overwhelming majority)
    /// never captures a single track's identity.
    pub fn is_empty_for(&self, album: &str) -> bool {
        !self.entries.iter().any(|e| e.album == album)
    }

    /// Whether `track` is hidden from album `album`.
    pub fn is_hidden(&self, album: &str, track: &TrackKey) -> bool {
        self.entries
            .iter()
            .any(|e| e.album == album && track.matches(e))
    }

    /// Hide `track` from album `album`, persisting the change. A no-op (no write)
    /// if it is already hidden there, so hiding is idempotent.
    pub fn hide(&mut self, album: &str, track: &TrackKey) {
        if self.is_hidden(album, track) {
            return;
        }
        self.entries.push(StoredEntry {
            album: album.to_string(),
            locator: track.locator.clone(),
            track_ref: track.track_ref,
            audio_key: track.audio_key,
            mbid: track.mbid.clone(),
        });
        self.persist();
    }

    /// Un-hide `track` from album `album` (remove every matching entry there),
    /// persisting the change. A no-op (no write) if it was not hidden.
    pub fn show(&mut self, album: &str, track: &TrackKey) {
        let before = self.entries.len();
        self.entries
            .retain(|e| !(e.album == album && track.matches(e)));
        if self.entries.len() != before {
            self.persist();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(path: &str) -> TrackLocator {
        TrackLocator::Local { path: path.into() }
    }

    fn key_with_ref(path: &str, source_uid: u64, uid: u32) -> TrackKey {
        TrackKey {
            locator: local(path),
            track_ref: Some(TrackRef { source_uid, uid }),
            audio_key: None,
            mbid: None,
        }
    }

    fn reset() {
        let _ = fs::remove_file(hidden_store_path());
    }

    /// Hiding a track persists it, and a fresh load from disk still reports it
    /// hidden for that album only.
    #[test]
    fn hide_persists_and_reloads_scoped_to_its_album() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = HiddenStore::load();
        let k = key_with_ref("D:/m/A/01.flac", 0x1234, 7);
        s.hide("uid:0000000000001234:5", &k);

        let s2 = HiddenStore::load(); // fresh read from disk
        assert!(s2.is_hidden("uid:0000000000001234:5", &k));
        assert!(
            !s2.is_hidden("uid:0000000000001234:9", &k),
            "hiding is scoped to the one album key, not every album"
        );
        assert!(s2.is_empty_for("uid:0000000000001234:9"));
    }

    /// A track hidden under its ref is still matched after a rescan renumbers its
    /// volatile id and even moves its file: the ref is the durable key, so the
    /// locator changing does not un-hide it.
    #[test]
    fn a_ref_match_survives_a_move_the_locator_cannot() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = HiddenStore::load();
        s.hide(
            "uid:0000000000001234:5",
            &key_with_ref("D:/m/A/01.flac", 0xfeed, 42),
        );
        // The same track after a move: a different path, same durable ref.
        let moved = key_with_ref("E:/music/A/01.flac", 0xfeed, 42);
        assert!(
            HiddenStore::load().is_hidden("uid:0000000000001234:5", &moved),
            "a ref match ignores the changed locator"
        );
    }

    /// Two tracks with distinct refs are never conflated, even when a weaker key
    /// (here the locator) happens to line up.
    #[test]
    fn distinct_refs_are_not_conflated_by_a_weaker_key() {
        let hidden = StoredEntry {
            album: "uid:0:1".into(),
            locator: local("D:/m/A/01.flac"),
            track_ref: Some(TrackRef {
                source_uid: 1,
                uid: 1,
            }),
            audio_key: None,
            mbid: None,
        };
        let other = TrackKey {
            locator: local("D:/m/A/01.flac"), // same path...
            track_ref: Some(TrackRef {
                source_uid: 1,
                uid: 2,
            }), // ...different ref
            audio_key: None,
            mbid: None,
        };
        assert!(
            !other.matches(&hidden),
            "a decisive ref mismatch wins over a coincidental locator match"
        );
    }

    /// Falls back to the audio key when neither side has a ref, and to the
    /// locator when nothing stronger is shared.
    #[test]
    fn falls_back_through_audio_key_then_locator() {
        let by_key = StoredEntry {
            album: "a".into(),
            locator: local("D:/m/moved.flac"),
            track_ref: None,
            audio_key: Some(HexU64(0xabcd)),
            mbid: None,
        };
        let same_content = TrackKey {
            locator: local("D:/m/original.flac"),
            track_ref: None,
            audio_key: Some(HexU64(0xabcd)),
            mbid: None,
        };
        assert!(same_content.matches(&by_key), "matches by audio key");

        let by_path = StoredEntry {
            album: "a".into(),
            locator: local("D:/m/x.flac"),
            track_ref: None,
            audio_key: None,
            mbid: None,
        };
        let same_path = TrackKey {
            locator: local("D:/m/x.flac"),
            track_ref: None,
            audio_key: None,
            mbid: None,
        };
        assert!(same_path.matches(&by_path), "matches by locator");
    }

    /// Hiding is idempotent (no duplicate entry) and `show` removes it.
    #[test]
    fn hide_is_idempotent_and_show_removes() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = HiddenStore::load();
        let k = key_with_ref("D:/m/A/01.flac", 0x1, 1);
        s.hide("album", &k);
        s.hide("album", &k); // idempotent
        assert_eq!(s.entries.len(), 1);
        s.show("album", &k);
        assert!(!s.is_hidden("album", &k));
        assert!(HiddenStore::load().is_empty_for("album"));
    }

    /// A garbled `hidden.toml` loads as empty rather than failing.
    #[test]
    fn a_garbled_file_loads_as_empty() {
        let _g = config::use_test_config_dir();
        reset();
        let path = hidden_store_path();
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(&path, "not = valid = toml [[[").unwrap();
        assert!(HiddenStore::load().is_empty_for("anything"));
    }
}
