//! Non-destructive metadata editing: a reversible OVERLAY that layers accepted
//! user edits over the scanned (embedded-or-inferred) catalog values, and never
//! touches the audio files themselves.
//!
//! An edit is captured against a track's STABLE content key (`audio_key`,
//! `Catalog::audio_key`), never its volatile catalog id, so an override survives
//! a rescan that renumbers ids and a move / metadata-only retag that keeps the
//! audio bytes (exactly the identity the loudness cache and the playlist /
//! hidden-from-album stores key on). Edits persist to one small sidecar,
//! `<library .soul>/metadata/overrides.toml`, written atomically (temp file +
//! rename) like those stores, and loaded ONCE at `Library` construction so the
//! read-side merge in `Library::views_by` is a pure in-memory `HashMap` lookup
//! with no file I/O on the view hot path.
//!
//! This module is the OVERLAY backend plus the [`MetadataWrite`] seam only. A
//! later task adds a destructive file-tag embedding backend (via `lofty`) behind
//! the same trait; the overlay stays the safe, reversible default.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::types::TrackView;

/// The sidecar file the overlay persists to, under the library's `.soul/metadata/`.
const OVERRIDES_FILE: &str = "overrides.toml";
/// The temp file an atomic write stages into before renaming over [`OVERRIDES_FILE`].
const OVERRIDES_TMP: &str = "overrides.toml.tmp";

/// One editable Tier-1 metadata field. Each variant has a stable `snake_case`
/// string key (via `#[serde(rename_all)]` and [`MetaField::as_key`]) used both on
/// disk and as the serde representation, so the persisted names never drift from
/// the enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetaField {
    /// Track title.
    Title,
    /// Track (primary) artist.
    Artist,
    /// Album title.
    Album,
    /// Album artist (album-level).
    AlbumArtist,
    /// Release year (a bare year; packed into the view's date on merge).
    Year,
    /// Track number.
    Track,
    /// Disc number.
    Disc,
}

impl MetaField {
    /// The stable on-disk / wire key for this field (the `snake_case` form that
    /// also drives the serde representation). Used to key the persisted field map.
    #[must_use]
    pub fn as_key(self) -> &'static str {
        match self {
            MetaField::Title => "title",
            MetaField::Artist => "artist",
            MetaField::Album => "album",
            MetaField::AlbumArtist => "album_artist",
            MetaField::Year => "year",
            MetaField::Track => "track",
            MetaField::Disc => "disc",
        }
    }

    /// Parse a stable on-disk key ([`as_key`](Self::as_key)) back into a field, or
    /// `None` for an unrecognized key (a forward-compatible reader simply drops a
    /// field it does not know).
    #[must_use]
    pub fn from_key(key: &str) -> Option<MetaField> {
        Some(match key {
            "title" => MetaField::Title,
            "artist" => MetaField::Artist,
            "album" => MetaField::Album,
            "album_artist" => MetaField::AlbumArtist,
            "year" => MetaField::Year,
            "track" => MetaField::Track,
            "disc" => MetaField::Disc,
            _ => return None,
        })
    }
}

/// A requested edit to one track's overlay, addressed by its stable `audio_key`.
/// Each `(field, value)` SETS the field's override when `Some`, or CLEARS it
/// (reverting that field to the scanned value) when `None`.
#[derive(Clone, Debug)]
pub struct TrackEdit {
    /// The track's stable content key (`Catalog::audio_key`).
    pub audio_key: u64,
    /// Per-field edits: `Some(value)` overrides, `None` clears the override.
    pub fields: Vec<(MetaField, Option<String>)>,
}

/// The outcome of a [`MetadataWrite::apply`]: how many track edits were applied,
/// plus any that failed (keyed by `audio_key`, with a human-readable reason). The
/// overlay backend never partially fails a batch (one in-memory mutate, then one
/// atomic file write), so `failed` is always empty for it; a future file-tag
/// backend can report per-track failures here.
#[derive(Clone, Debug, Default)]
pub struct WriteReport {
    /// Number of `TrackEdit`s applied.
    pub applied: usize,
    /// Per-track failures: `(audio_key, reason)`.
    pub failed: Vec<(u64, String)>,
}

/// A metadata write backend. The overlay backend ([`OverlayStore`]) stores edits
/// in a reversible sidecar and never touches the audio files; a later, destructive
/// file-tag embedding backend implements the same seam.
pub trait MetadataWrite {
    /// Apply a batch of edits, persisting them. Returns a [`WriteReport`]; an
    /// `Err` means the batch could not be persisted at all (an I/O failure on the
    /// sidecar), not a per-track rejection (those ride in [`WriteReport::failed`]).
    fn apply(&mut self, edits: &[TrackEdit]) -> io::Result<WriteReport>;
}

/// The durable, reversible metadata overlay: `audio_key -> (field -> value)`, held
/// in memory and persisted to [`OVERRIDES_FILE`] under a library's `.soul/metadata/`.
/// Loaded once at `Library` construction; the merge in `Library::views_by` only
/// ever reads it (via [`get`](Self::get)).
#[derive(Debug, Default)]
pub struct OverlayStore {
    /// Where the sidecar lives (`<library .soul>/metadata/`). EMPTY for a dirless
    /// store (a library with no root), whose [`persist`](Self::persist) is a no-op.
    dir: PathBuf,
    /// The overrides, keyed by stable `audio_key`, each a field -> value map.
    map: HashMap<u64, HashMap<MetaField, String>>,
}

/// `overrides.toml`'s on-disk shape: a flat array of per-track entries, mirroring
/// the `[[...]]` array-of-tables shape the playlist / hidden stores use.
#[derive(Debug, Default, Serialize, Deserialize)]
struct OverridesFile {
    #[serde(default)]
    overrides: Vec<StoredOverride>,
}

/// One track's stored overrides: its stable key as lowercase hex (human-skimmable
/// and TOML-string-safe, since TOML table keys must be strings) and the per-field
/// override values keyed by [`MetaField::as_key`].
#[derive(Debug, Serialize, Deserialize)]
struct StoredOverride {
    /// The track's stable `audio_key`, as zero-padded lowercase hex.
    audio_key: String,
    /// Field key ([`MetaField::as_key`]) -> override value. A `BTreeMap` for a
    /// deterministic, diff-friendly on-disk order.
    fields: BTreeMap<String, String>,
}

impl OverlayStore {
    /// Load the overlay from `dir`'s [`OVERRIDES_FILE`]. A missing or garbled file
    /// yields an EMPTY overlay (edits are additive; a lost file simply drops the
    /// overrides rather than failing the app), but the `dir` is retained so a
    /// later [`apply`](MetadataWrite::apply) persists back to the right place.
    #[must_use]
    pub fn load(dir: &Path) -> Self {
        let dir = dir.to_path_buf();
        let map = fs::read_to_string(dir.join(OVERRIDES_FILE))
            .ok()
            .and_then(|body| toml::from_str::<OverridesFile>(&body).ok())
            .map(index_overrides)
            .unwrap_or_default();
        Self { dir, map }
    }

    /// Whether the overlay has no overrides at all: the O(1) early-out
    /// `Library::views_by` takes so a library with nothing overridden never pays a
    /// per-track key lookup.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// The field overrides for `audio_key`, or `None` when the track has none. The
    /// in-memory lookup `Library::views_by` merges from (no file I/O).
    #[must_use]
    pub fn get(&self, audio_key: u64) -> Option<&HashMap<MetaField, String>> {
        self.map.get(&audio_key)
    }

    /// Rewrite the sidecar from the current state, atomically (temp file + rename),
    /// so a reader always sees either the complete old file or the complete new
    /// one. A no-op for a dirless store. Best-effort directory creation.
    fn persist(&self) -> io::Result<()> {
        if self.dir.as_os_str().is_empty() {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)?;
        let body = toml::to_string_pretty(&self.to_file())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let path = self.dir.join(OVERRIDES_FILE);
        let tmp = self.dir.join(OVERRIDES_TMP);
        fs::write(&tmp, body)?;
        if let Err(e) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    /// Project the in-memory map into the on-disk shape, entries sorted by key for
    /// a stable, diff-friendly file.
    fn to_file(&self) -> OverridesFile {
        let mut overrides: Vec<StoredOverride> = self
            .map
            .iter()
            .map(|(key, fields)| StoredOverride {
                audio_key: format!("{key:016x}"),
                fields: fields
                    .iter()
                    .map(|(f, v)| (f.as_key().to_owned(), v.clone()))
                    .collect(),
            })
            .collect();
        overrides.sort_by(|a, b| a.audio_key.cmp(&b.audio_key));
        OverridesFile { overrides }
    }
}

impl MetadataWrite for OverlayStore {
    fn apply(&mut self, edits: &[TrackEdit]) -> io::Result<WriteReport> {
        let mut applied = 0usize;
        for edit in edits {
            let entry = self.map.entry(edit.audio_key).or_default();
            for (field, value) in &edit.fields {
                match value {
                    Some(v) => {
                        entry.insert(*field, v.clone());
                    }
                    None => {
                        entry.remove(field);
                    }
                }
            }
            // A track whose last override was just cleared drops out of the map
            // entirely, so a fully reverted track leaves no trace on disk.
            if entry.is_empty() {
                self.map.remove(&edit.audio_key);
            }
            applied += 1;
        }
        self.persist()?;
        Ok(WriteReport {
            applied,
            failed: Vec::new(),
        })
    }
}

/// Index a loaded [`OverridesFile`] into the in-memory map, dropping any entry with
/// an unparseable key and any field with an unknown name (forward-compatible read).
fn index_overrides(file: OverridesFile) -> HashMap<u64, HashMap<MetaField, String>> {
    let mut map = HashMap::new();
    for ov in file.overrides {
        let Ok(key) = u64::from_str_radix(ov.audio_key.trim_start_matches("0x"), 16) else {
            continue;
        };
        let fields: HashMap<MetaField, String> = ov
            .fields
            .into_iter()
            .filter_map(|(k, v)| MetaField::from_key(&k).map(|f| (f, v)))
            .collect();
        if !fields.is_empty() {
            map.insert(key, fields);
        }
    }
    map
}

/// Apply a track's field overrides onto its freshly-projected [`TrackView`], each
/// overridden field WINNING over the scanned (embedded-or-inferred) value; a field
/// absent from the overlay is left as scanned. An overridden artist/album is set as
/// a REAL string (never routed through the `Unknown ...` -> `None` suppression), and
/// its entity key is cleared so the view groups by the new name, not a stale key.
pub(crate) fn apply_overrides(view: &mut TrackView, overrides: &HashMap<MetaField, String>) {
    for (field, value) in overrides {
        match field {
            MetaField::Title => view.title = Some(value.clone()),
            MetaField::Artist => {
                view.artist = Some(Arc::from(value.as_str()));
                // The user named this artist explicitly: group by the name, not an
                // entity key that folded the old (scanned) artist's variants.
                view.artist_entity_key = None;
            }
            MetaField::Album => view.album = Some(Arc::from(value.as_str())),
            MetaField::AlbumArtist => {
                view.album_artist = Some(Arc::from(value.as_str()));
                view.album_artist_entity_key = None;
            }
            MetaField::Year => {
                if let Some(packed) = packed_year(value) {
                    view.original_date = packed;
                }
            }
            MetaField::Track => {
                if let Ok(n) = value.trim().parse::<u16>() {
                    view.track_no = n;
                }
            }
            MetaField::Disc => {
                if let Ok(n) = value.trim().parse::<u16>() {
                    view.disc_no = n;
                }
            }
        }
    }
}

/// Pack a bare-year override string into the catalog's packed date
/// (`(year << 9) | (month << 5) | day`, with month/day zeroed), or `None` when it
/// is not a plausible year. The view prefers `original_date`, so a year override
/// lands there.
fn packed_year(value: &str) -> Option<u32> {
    let year: u32 = value.trim().parse().ok()?;
    (1..1 << 15).contains(&year).then_some(year << 9)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sas_meta_{}_{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A field's stable key and serde representation agree, and round-trip.
    #[test]
    fn meta_field_keys_round_trip() {
        for f in [
            MetaField::Title,
            MetaField::Artist,
            MetaField::Album,
            MetaField::AlbumArtist,
            MetaField::Year,
            MetaField::Track,
            MetaField::Disc,
        ] {
            assert_eq!(MetaField::from_key(f.as_key()), Some(f));
        }
        assert_eq!(MetaField::AlbumArtist.as_key(), "album_artist");
        assert_eq!(MetaField::from_key("nope"), None);
    }

    /// `apply` stores an override; a fresh `load` from the same dir still has it
    /// (atomic persist round-trip), and clearing it with `None` removes it.
    #[test]
    fn apply_persists_and_reloads_then_clears() {
        let dir = tmpdir("roundtrip");
        let mut s = OverlayStore::load(&dir);
        s.apply(&[TrackEdit {
            audio_key: 0xdead_beef,
            fields: vec![(MetaField::Artist, Some("Overridden".to_owned()))],
        }])
        .unwrap();

        let s2 = OverlayStore::load(&dir); // fresh read from disk
        assert_eq!(
            s2.get(0xdead_beef).and_then(|m| m.get(&MetaField::Artist)),
            Some(&"Overridden".to_owned()),
            "the override survives a persist + reload"
        );

        // Clearing the only field drops the track from the store entirely.
        let mut s3 = OverlayStore::load(&dir);
        s3.apply(&[TrackEdit {
            audio_key: 0xdead_beef,
            fields: vec![(MetaField::Artist, None)],
        }])
        .unwrap();
        assert!(s3.get(0xdead_beef).is_none());
        assert!(
            OverlayStore::load(&dir).is_empty(),
            "the reverted store is empty on disk"
        );
    }

    /// A garbled sidecar loads as an empty overlay rather than failing.
    #[test]
    fn a_garbled_file_loads_as_empty() {
        let dir = tmpdir("garbled");
        fs::write(dir.join(OVERRIDES_FILE), "not = valid = toml [[[").unwrap();
        assert!(OverlayStore::load(&dir).is_empty());
    }

    /// `WriteReport::applied` counts the edits applied.
    #[test]
    fn apply_reports_count() {
        let dir = tmpdir("count");
        let mut s = OverlayStore::load(&dir);
        let report = s
            .apply(&[
                TrackEdit {
                    audio_key: 1,
                    fields: vec![(MetaField::Title, Some("A".to_owned()))],
                },
                TrackEdit {
                    audio_key: 2,
                    fields: vec![(MetaField::Title, Some("B".to_owned()))],
                },
            ])
            .unwrap();
        assert_eq!(report.applied, 2);
        assert!(report.failed.is_empty());
    }
}
