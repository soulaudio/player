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
//! rename) like those stores, and loaded ONCE by the host when a library is
//! published, so the read-side merge at the host projection
//! (`PlayerHandle::views_by`) is a pure in-memory `HashMap` lookup with no file
//! I/O on the view hot path. The store is HOST-owned (not inside the swappable
//! `Library`) so it stays reachable for writes during playback.
//!
//! This module holds BOTH backends behind the [`MetadataWrite`] seam: the
//! reversible [`OverlayStore`] above, and the destructive [`EmbedWriter`] below
//! (which stamps accepted tags straight into the files via `lofty`, through a
//! verified copy + atomic-rename). The overlay stays the safe, reversible
//! default; the embed writer is the opt-in "write it to the file" path.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::tag::{ItemKey, ItemValue, Tag, TagItem};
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
    /// Genre.
    Genre,
    /// Composer (writing credit), free text.
    Composer,
    /// Free-text comment.
    Comment,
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
            MetaField::Genre => "genre",
            MetaField::Composer => "composer",
            MetaField::Comment => "comment",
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
            "genre" => MetaField::Genre,
            "composer" => MetaField::Composer,
            "comment" => MetaField::Comment,
            _ => return None,
        })
    }
}

/// A requested edit to one track's metadata, addressed by its stable `audio_key`.
/// Each `(field, value)` SETS the field when `Some`, or CLEARS it (reverting an
/// overlay field to the scanned value, or REMOVING the embedded tag) when `None`.
#[derive(Clone, Debug)]
pub struct TrackEdit {
    /// The track's stable content key (`Catalog::audio_key`).
    pub audio_key: u64,
    /// The track's file path. The destructive [`EmbedWriter`] backend needs it
    /// to locate the file it stamps; the reversible [`OverlayStore`] backend
    /// keys purely on `audio_key` and IGNORES this (an overlay-only caller may
    /// leave it [`PathBuf::new`]).
    pub path: PathBuf,
    /// Per-field edits: `Some(value)` sets the field, `None` clears it.
    pub fields: Vec<(MetaField, Option<String>)>,
}

/// The outcome of a [`MetadataWrite::apply`]: how many track edits were applied,
/// plus any that failed (keyed by `audio_key`, with a human-readable reason). The
/// overlay backend never partially fails a batch (one in-memory mutate, then one
/// atomic file write), so `failed` is always empty for it; a future file-tag
/// backend can report per-track failures here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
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
/// HOST-owned: loaded by the host when a library is published; the read-side merge
/// at the host projection (`PlayerHandle::views_by`) only ever reads it (via
/// [`get`](Self::get)).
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

    /// Whether the overlay has no overrides at all: the O(1) early-out the host
    /// projection takes so a library with nothing overridden never pays a
    /// per-track key lookup.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// The field overrides for `audio_key`, or `None` when the track has none. The
    /// in-memory lookup the host projection merges from (no file I/O).
    #[must_use]
    pub fn get(&self, audio_key: u64) -> Option<&HashMap<MetaField, String>> {
        self.map.get(&audio_key)
    }

    /// Drop EVERY override and rewrite the (now empty) sidecar, reverting all tracks
    /// to their scanned values. The reversible counterpart to Apply. Returns the
    /// number of tracks that had overrides.
    pub fn clear(&mut self) -> io::Result<usize> {
        let n = self.map.len();
        if n > 0 {
            self.map.clear();
            self.persist()?;
        }
        Ok(n)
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
pub fn apply_overrides(view: &mut TrackView, overrides: &HashMap<MetaField, String>) {
    for (field, value) in overrides {
        match field {
            MetaField::Title => view.title = Some(value.clone()),
            MetaField::Artist => {
                view.artist = Some(Arc::from(value.as_str()));
                // The user named this artist explicitly: group by the name, not an
                // entity key that folded the old (scanned) artist's variants.
                view.artist_entity_key = None;
                // Drop the scanned multi-artist credit list: the override is the
                // display now (a `;`-joined string the editor splits into chips).
                view.artists.clear();
            }
            MetaField::Album => view.album = Some(Arc::from(value.as_str())),
            MetaField::AlbumArtist => {
                view.album_artist = Some(Arc::from(value.as_str()));
                view.album_artist_entity_key = None;
                view.album_artists.clear();
            }
            MetaField::Year => {
                if value.trim().is_empty() {
                    // Explicit clear: blank both stored dates.
                    view.original_date = 0;
                    view.release_date = 0;
                } else if let Some(packed) = packed_year(value) {
                    // One "Year" field, two stored dates (original + release). Set BOTH
                    // so the edited year is authoritative regardless of the user's
                    // Original|Release display toggle (`album_year` reads release_date
                    // FIRST in Release mode, so writing only original_date left the edit
                    // invisible there). Reversible: "Remove overlay" restores the
                    // scanned dates.
                    view.original_date = packed;
                    view.release_date = packed;
                }
            }
            MetaField::Track => {
                if value.trim().is_empty() {
                    view.track_no = 0; // explicit clear: no track number
                } else if let Some(n) =
                    leading_num_segment(value).and_then(|s| s.parse::<u16>().ok())
                {
                    view.track_no = n;
                }
            }
            MetaField::Disc => {
                if value.trim().is_empty() {
                    view.disc_no = 0; // explicit clear: no disc number
                } else if let Some(n) =
                    leading_num_segment(value).and_then(|s| s.parse::<u16>().ok())
                {
                    view.disc_no = n;
                }
            }
            MetaField::Genre => {
                view.genre = Some(Arc::from(value.as_str()));
                view.genres.clear();
            }
            MetaField::Composer => view.composer = Some(value.clone()),
            MetaField::Comment => view.comment = Some(value.clone()),
        }
        // A user-set field is no longer path-inferred: clear its provenance bit so
        // the Metadata Manager stops flagging the track for review once the edit is
        // applied (an overlay override otherwise leaves `inferred` untouched, and
        // the track would keep showing up in "Needs review").
        view.inferred &= !meta_field_bit(*field);
    }
}

/// The [`field_bits`] bit for a [`MetaField`], so an applied override can clear the
/// field's path-inference provenance.
fn meta_field_bit(field: MetaField) -> u16 {
    use crate::types::field_bits;
    match field {
        MetaField::Title => field_bits::TITLE,
        MetaField::Artist => field_bits::ARTIST,
        MetaField::Album => field_bits::ALBUM,
        MetaField::AlbumArtist => field_bits::ALBUM_ARTIST,
        MetaField::Year => field_bits::YEAR,
        MetaField::Track => field_bits::TRACK,
        MetaField::Disc => field_bits::DISC,
        MetaField::Genre => field_bits::GENRE,
        MetaField::Composer => field_bits::COMPOSER,
        MetaField::Comment => field_bits::COMMENT,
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

/// The leading integer segment of a track/disc value, tolerating the common "n/total"
/// form ("3/12" -> "3"). The Manager's `is_valid_numeric` VALIDATES that form, so both
/// apply paths (overlay here, embed in `plan_ops`) must accept it or a `"3/12"` edit is
/// silently dropped (overlay) / hard-fails the whole track (embed). The "/total" part
/// is informational and is not stored separately.
fn leading_num_segment(value: &str) -> Option<&str> {
    let lead = value.trim().split('/').next()?.trim();
    (!lead.is_empty() && lead.bytes().all(|b| b.is_ascii_digit())).then_some(lead)
}

/// The destructive, file-touching metadata backend: stamps accepted tags straight
/// INTO the audio files via `lofty` (FLAC Vorbis comments, MP3 ID3v2, MP4 atoms).
///
/// Unlike [`OverlayStore`], this mutates the user's files, so every write runs a
/// copy -> edit -> VERIFY -> atomic-rename path that leaves the original untouched
/// unless the rewrite is proven safe:
///
/// 1. **Guard** the target: an existing, local, writable, regular file (not
///    missing, read-only, a directory, or a symlink). A file that fails the guard
///    rides in [`WriteReport::failed`] and is skipped; it is never opened to write.
/// 2. **Write to a copy** in the SAME directory (so the final rename is a
///    same-filesystem atomic replace); `lofty` edits the tags on the COPY.
/// 3. **Verify the copy** with the in-house reader ([`soul_audio_tags`]): every
///    edited field must read back as intended, AND the audio must be unchanged
///    (stream facts plus a digest over the retag-stable payload regions match the
///    original). A copy that fails verification is deleted, original left as-is.
/// 4. **Commit**: optionally back up the original to `<path>.bak`, then atomically
///    rename the verified copy over the original.
///
/// Any I/O error at any step (including Windows file-locking when the file is open
/// elsewhere) becomes a `failed` entry for that track, never a panic and never a
/// failed batch: [`apply`](MetadataWrite::apply) returns `Ok` whenever it ran, with
/// per-track outcomes in the report.
#[derive(Debug, Clone, Copy)]
pub struct EmbedWriter {
    /// When set, the untouched original is copied to `<path>.bak` just before the
    /// verified temp is renamed into place.
    pub make_backup: bool,
}

impl MetadataWrite for EmbedWriter {
    /// Stamp each edit into its file. A per-track rejection is recorded in
    /// [`WriteReport::failed`] (keyed by `audio_key`) rather than failing the
    /// batch, so the returned `Ok` means "the batch ran", not "every file was
    /// written". The `path` of each [`TrackEdit`] names the file to stamp.
    fn apply(&mut self, edits: &[TrackEdit]) -> io::Result<WriteReport> {
        // No cancellation requested: run with a flag that is never set.
        self.apply_cancellable(edits, &core::sync::atomic::AtomicBool::new(false))
    }
}

impl EmbedWriter {
    /// Like [`apply`](MetadataWrite::apply) but checks `cancel` before each file,
    /// so a long batch can be stopped part-way. Files already written STAY written
    /// (each is an atomic, verified replace, undoable via its `.bak`); the returned
    /// report counts exactly those. The remaining edits are simply skipped.
    pub fn apply_cancellable(
        &mut self,
        edits: &[TrackEdit],
        cancel: &core::sync::atomic::AtomicBool,
    ) -> io::Result<WriteReport> {
        use core::sync::atomic::Ordering;
        let mut report = WriteReport::default();
        for edit in edits {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            match self.apply_one(edit) {
                Ok(()) => report.applied += 1,
                Err(reason) => report.failed.push((edit.audio_key, reason)),
            }
        }
        Ok(report)
    }

    /// Apply one edit end-to-end (guard -> copy -> edit -> verify -> commit).
    /// Returns the human-readable reason on any per-track failure; the original
    /// file is never left modified on an `Err`.
    fn apply_one(&self, edit: &TrackEdit) -> Result<(), String> {
        let path = edit.path.as_path();
        guard_target(path)?;

        // The original's audio proof, captured BEFORE anything is touched, so the
        // verify step can prove the rewrite did not alter the audio.
        let original = audio_proof(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?
            .ok_or_else(|| {
                format!(
                    "cannot locate the audio payload of {} to verify a safe write",
                    path.display()
                )
            })?;

        // Resolve + validate the edits before any file is touched.
        let ops = plan_ops(&edit.fields)?;

        // Stage a temp copy ALONGSIDE the original (same dir => atomic rename).
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        let tmp = temp_path(path, dir);
        let cleanup = TempGuard::new(&tmp);
        fs::copy(path, &tmp).map_err(|e| format!("cannot stage a temp copy: {e}"))?;

        // Edit the COPY, then verify it: fields read back, audio unchanged.
        edit_tags(&tmp, &ops).map_err(|e| format!("tag write failed: {e}"))?;
        verify_fields(&tmp, &edit.fields)?;
        let rewritten = audio_proof(&tmp)
            .map_err(|e| format!("cannot re-read the temp to verify: {e}"))?
            .ok_or_else(|| "the rewritten temp lost its audio payload".to_owned())?;
        if rewritten != original {
            return Err(
                "the audio payload changed during the tag write; refusing to commit".to_owned(),
            );
        }

        // Commit: optional backup, flush the verified temp, then atomic rename.
        let wrote_backup = if self.make_backup {
            let bak = backup_path(path);
            // Preserve the PRISTINE original: only create the backup when one does not
            // already exist, so a second embed of the same file does not overwrite the
            // first `.bak` (the true original) with the already-modified file - and a
            // user file that happens to be named `*.bak` is never clobbered.
            if bak.exists() {
                false
            } else {
                fs::copy(path, &bak)
                    .map_err(|e| format!("cannot write backup {}: {e}", bak.display()))?;
                let _ = fs::OpenOptions::new()
                    .write(true)
                    .open(&bak)
                    .and_then(|f| f.sync_all());
                true
            }
        } else {
            false
        };
        // Flush the verified temp's DATA to disk BEFORE the rename: the rename is
        // ordering-atomic, but without this a power loss between the rename and
        // writeback could leave the original replaced by a temp whose contents never
        // reached disk. Opened for WRITE so FlushFileBuffers works on Windows.
        fs::OpenOptions::new()
            .write(true)
            .open(&tmp)
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("cannot flush the rewritten file: {e}"))?;
        if let Err(e) = fs::rename(&tmp, path) {
            // The original is still intact. Drop a backup WE just wrote (only a copy of
            // the untouched original) so a failed write leaves no litter; never remove a
            // pre-existing backup.
            if wrote_backup {
                let _ = fs::remove_file(backup_path(path));
            }
            return Err(format!("cannot commit (rename) the rewritten file: {e}"));
        }
        cleanup.disarm(); // the temp was renamed away; nothing to remove
        Ok(())
    }
}

/// The target must be an existing, local, writable, REGULAR file. A symlink, a
/// directory, a missing path, or a read-only file is refused (so the write path
/// never follows a link out of place or tries to stamp something that is not a
/// plain file). Returns the failure reason for the report.
fn guard_target(path: &Path) -> Result<(), String> {
    let meta =
        fs::symlink_metadata(path).map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return Err(format!(
            "{} is a symlink, not a regular file",
            path.display()
        ));
    }
    if ft.is_dir() {
        return Err(format!("{} is a directory", path.display()));
    }
    if !ft.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.permissions().readonly() {
        return Err(format!("{} is read-only", path.display()));
    }
    Ok(())
}

/// One resolved `lofty` operation on the primary tag.
enum TagOp {
    /// Set (replace) the item for this key to the given text.
    Set(ItemKey, String),
    /// Replace the item for this key with SEVERAL values (native multi-value: a
    /// repeated frame / NUL-list in ID3v2.4, repeated `ARTIST=` in Vorbis), so
    /// multiple artists round-trip as distinct values rather than one blob.
    SetMulti(ItemKey, Vec<String>),
    /// Remove every item for this key.
    Remove(ItemKey),
}

/// Whether a field is written as NATIVE multi-value tag frames (one per value)
/// rather than a single string: multiple artists / album-artists are distinct
/// tag values. (Genre stays a single value - the catalog splits it on scan.)
fn is_tag_multi(field: MetaField) -> bool {
    matches!(field, MetaField::Artist | MetaField::AlbumArtist)
}

/// Split a normalized multi-value string ("A; B") into its trimmed non-empty
/// parts, for a native multi-value write.
fn split_multi(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(|v| v.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|v| !v.is_empty())
        .collect()
}

/// Translate `fields` into `lofty` ops, mapping each [`MetaField`] to its lofty
/// [`ItemKey`] and validating numeric fields (Track / Disc must parse to a
/// number) BEFORE any file is touched. `Year` maps to [`ItemKey::RecordingDate`],
/// the cross-format date item (Vorbis `DATE`, ID3 `TDRC`, MP4 `©day`), which the
/// in-house reader reads back as a date; `AlbumArtist` maps to
/// [`ItemKey::AlbumArtist`] (Vorbis `ALBUMARTIST`, ID3 `TPE2`, MP4 `aART`).
fn plan_ops(fields: &[(MetaField, Option<String>)]) -> Result<Vec<TagOp>, String> {
    let mut ops = Vec::with_capacity(fields.len());
    for (field, value) in fields {
        // Year writes BOTH the recording (release) date AND the original date, mirroring
        // the overlay (which sets both stored dates), so an Original-preferring display
        // reflects an embedded year edit too - RecordingDate alone left original_date
        // stale and the edit looked like it did not take.
        if *field == MetaField::Year {
            // None (revert) and an explicit empty (clear) both REMOVE both date tags.
            match value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                None => {
                    ops.push(TagOp::Remove(ItemKey::RecordingDate));
                    ops.push(TagOp::Remove(ItemKey::OriginalReleaseDate));
                }
                Some(y) => {
                    ops.push(TagOp::Set(ItemKey::RecordingDate, y.to_string()));
                    ops.push(TagOp::Set(ItemKey::OriginalReleaseDate, y.to_string()));
                }
            }
            continue;
        }
        let key = match field {
            MetaField::Title => ItemKey::TrackTitle,
            MetaField::Artist => ItemKey::TrackArtist,
            MetaField::Album => ItemKey::AlbumTitle,
            MetaField::AlbumArtist => ItemKey::AlbumArtist,
            MetaField::Year => ItemKey::RecordingDate,
            MetaField::Track => ItemKey::TrackNumber,
            MetaField::Disc => ItemKey::DiscNumber,
            MetaField::Genre => ItemKey::Genre,
            MetaField::Composer => ItemKey::Composer,
            MetaField::Comment => ItemKey::Comment,
        };
        match value {
            None => ops.push(TagOp::Remove(key)),
            // An explicit clear (a kept empty value) REMOVES the tag, like `None`, so a
            // cleared field ends up absent from the file rather than written blank.
            Some(v) if v.trim().is_empty() => ops.push(TagOp::Remove(key)),
            Some(v) if matches!(field, MetaField::Track | MetaField::Disc) => {
                // Accept the "n/total" form the editor validates ("3/12" -> 3), matching
                // the overlay apply path; the total is not stored.
                let n: u32 = leading_num_segment(v)
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| format!("{} must be a number, got {v:?}", field.as_key()))?;
                ops.push(TagOp::Set(key, n.to_string()));
            }
            // Artists / album-artists: write each as its own tag value so multiple
            // round-trip as distinct artists. A single value still goes through
            // SetMulti (one-element list), which is equivalent to Set.
            Some(v) if is_tag_multi(*field) => {
                ops.push(TagOp::SetMulti(key, split_multi(v)));
            }
            Some(v) => ops.push(TagOp::Set(key, v.clone())),
        }
    }
    Ok(ops)
}

/// Open `path` with `lofty`, apply `ops` to the primary tag (creating one of the
/// file's native tag type if it has none), and save back to `path`.
///
/// The format is detected from the file's CONTENT (`Probe::guess_file_type`), not
/// its extension: `lofty::read_from_path` keys purely off the extension, and the
/// staged temp carries a `.tmp` suffix, so a content sniff is what makes the write
/// path extension-independent.
fn edit_tags(path: &Path, ops: &[TagOp]) -> Result<(), String> {
    let mut tagged = lofty::probe::Probe::open(path)
        .map_err(|e| e.to_string())?
        .guess_file_type()
        .map_err(|e| e.to_string())?
        .read()
        .map_err(|e| e.to_string())?;
    if tagged.primary_tag().is_none() {
        let tt = tagged.primary_tag_type();
        tagged.insert_tag(Tag::new(tt));
    }
    let tag = tagged
        .primary_tag_mut()
        .expect("a primary tag exists or was just inserted");
    for op in ops {
        match op {
            TagOp::Set(key, text) => {
                let _ = tag.insert_text(*key, text.clone());
            }
            TagOp::SetMulti(key, values) => {
                // Replace all existing items for the key, then add one item per
                // value: lofty serializes these to each format's native multi-value
                // (NUL-list v2.4 frame, repeated Vorbis field, multi MP4 atom).
                tag.remove_key(*key);
                for v in values {
                    tag.push(TagItem::new(*key, ItemValue::Text(v.clone())));
                }
            }
            TagOp::Remove(key) => tag.remove_key(*key),
        }
    }
    tagged
        .save_to_path(path, WriteOptions::default())
        .map_err(|e| e.to_string())
}

/// Re-read `path` with the in-house reader and confirm every edited field reads
/// back as intended (a `Some` value present and equal, a `None` value absent).
fn verify_fields(path: &Path, fields: &[(MetaField, Option<String>)]) -> Result<(), String> {
    let file = fs::File::open(path).map_err(|e| format!("cannot reopen temp to verify: {e}"))?;
    let mut src = embedded_io_adapters::std::FromStd::new(file);
    let (tags, _facts) = soul_audio_tags::read_owned(&mut src)
        .map_err(|_| "the rewritten temp no longer parses".to_owned())?;
    for (field, value) in fields {
        if !field_reads_back(&tags, *field, value.as_deref()) {
            return Err(format!(
                "field {:?} did not read back as written ({value:?})",
                field.as_key()
            ));
        }
    }
    Ok(())
}

/// Whether `field` reads back from `tags` as `want` (`None` = the field must be
/// absent). Text fields compare exactly; numeric fields compare the parsed value;
/// `Year` accepts the written value as the date (or its leading year).
fn field_reads_back(tags: &soul_audio_tags::Tags, field: MetaField, want: Option<&str>) -> bool {
    match field {
        MetaField::Title => tags.title.as_deref() == want,
        // Artists / album-artists are written as native multi-value, so verify the
        // full list of values (one per artist), not just the display string.
        MetaField::Artist => match want {
            None => tags.artist_values.is_empty(),
            Some(w) => tags.artist_values == split_multi(w),
        },
        MetaField::Album => tags.album.as_deref() == want,
        MetaField::AlbumArtist => match want {
            None => tags.album_artist_values.is_empty(),
            Some(w) => tags.album_artist_values == split_multi(w),
        },
        MetaField::Year => match want {
            None => tags.date.is_none() && tags.original_date.is_none(),
            Some(w) => {
                let hits = |d: Option<&str>| d.is_some_and(|s| s == w || s.starts_with(w));
                hits(tags.date.as_deref()) || hits(tags.original_date.as_deref())
            }
        },
        MetaField::Track => match want {
            None => tags.track.is_none(),
            Some(w) => tags.track.is_some() && tags.track == w.trim().parse::<u32>().ok(),
        },
        MetaField::Disc => match want {
            None => tags.disc.is_none(),
            Some(w) => tags.disc.is_some() && tags.disc == w.trim().parse::<u32>().ok(),
        },
        MetaField::Genre => tags.genre.as_deref() == want,
        // Composer / comment are written as a single value (the editor is a plain
        // text field), so the first-value reader compares exactly.
        MetaField::Composer => tags.composer.as_deref() == want,
        MetaField::Comment => tags.comment.as_deref() == want,
    }
}

/// A compact proof of a file's audio content: the stream facts the in-house
/// reader exposes, plus a digest over the retag-stable audio payload regions. Two
/// files with equal proofs have byte-identical audio; a tag rewrite that touched
/// a single audio sample would change it. `None` when the audio cannot be located
/// or read (so a write that cannot be verified is refused).
#[derive(Debug, PartialEq, Eq)]
struct AudioProof {
    total_frames: Option<u64>,
    sample_rate: Option<u32>,
    channels: Option<u16>,
    bits_per_sample: Option<u8>,
    flac_md5: Option<[u8; 16]>,
    payload_len: u64,
    payload_hash: u64,
}

fn audio_proof(path: &Path) -> io::Result<Option<AudioProof>> {
    use std::hash::Hasher;
    use std::io::{Read, Seek, SeekFrom};

    // Stream facts via the in-house reader (also proves the file parses).
    let facts = {
        let file = fs::File::open(path)?;
        let mut src = embedded_io_adapters::std::FromStd::new(file);
        match soul_audio_tags::read_owned(&mut src) {
            Ok((_tags, facts)) => facts,
            Err(_) => return Ok(None),
        }
    };

    // Locate the retag-stable audio payload regions (coalescing adjacent ones).
    let len = fs::metadata(path)?.len();
    let mut regions: Vec<(u64, u64)> = Vec::new();
    {
        let file = fs::File::open(path)?;
        let mut src = embedded_io_adapters::std::FromStd::new(file);
        let located =
            soul_audio_tags::payload::audio_regions(&mut src, len, &mut |o, l| match regions
                .last_mut()
            {
                Some((lo, ll)) if *lo + *ll == o => *ll += l,
                _ => regions.push((o, l)),
            });
        if located.is_err() || regions.is_empty() {
            return Ok(None);
        }
    }

    // Digest the payload bytes (std SipHash: integrity, not crypto; deterministic
    // across the two calls), streamed through a fixed window so even a multi-GB
    // file never buffers more than the window.
    let mut f = fs::File::open(path)?;
    let mut hasher = std::hash::DefaultHasher::new();
    let mut payload_len = 0u64;
    let mut buf = vec![0u8; 1 << 16];
    for (off, mut left) in regions {
        f.seek(SeekFrom::Start(off))?;
        payload_len += left;
        while left > 0 {
            let want = usize::try_from(left).unwrap_or(buf.len()).min(buf.len());
            f.read_exact(&mut buf[..want])?;
            hasher.write(&buf[..want]);
            left -= want as u64;
        }
    }

    Ok(Some(AudioProof {
        total_frames: facts.total_frames,
        sample_rate: facts.sample_rate,
        channels: facts.channels,
        bits_per_sample: facts.bits_per_sample,
        flac_md5: facts.flac_md5,
        payload_len,
        payload_hash: hasher.finish(),
    }))
}

/// The temp path a safe write stages into: a hidden, uniquely-named sibling in
/// `dir` (the original's own directory) so the final rename is an atomic
/// same-filesystem replace and concurrent edits never collide.
fn temp_path(original: &Path, dir: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let stem = original
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("track");
    dir.join(format!(".{stem}.soulmeta-{}-{n}.tmp", std::process::id()))
}

/// `<path>.bak`: the whole filename plus a `.bak` suffix (not a replaced
/// extension), e.g. `song.flac` -> `song.flac.bak`.
fn backup_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".bak");
    PathBuf::from(s)
}

/// Removes its temp file on drop unless [`disarm`](Self::disarm)ed, so every
/// early return from a failed write cleans up the staged copy.
struct TempGuard<'a> {
    path: &'a Path,
    armed: std::cell::Cell<bool>,
}

impl<'a> TempGuard<'a> {
    fn new(path: &'a Path) -> Self {
        Self {
            path,
            armed: std::cell::Cell::new(true),
        }
    }

    fn disarm(&self) {
        self.armed.set(false);
    }
}

impl Drop for TempGuard<'_> {
    fn drop(&mut self) {
        if self.armed.get() {
            let _ = fs::remove_file(self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_overrides_clears_the_inferred_bit_and_sets_genre() {
        use crate::types::field_bits;
        let mut view = TrackView {
            audio_key: 1,
            title: Some("Inferred Title".into()),
            inferred: field_bits::TITLE | field_bits::ARTIST,
            ..Default::default()
        };
        let mut overrides = HashMap::new();
        overrides.insert(MetaField::Title, "User Title".to_string());
        overrides.insert(MetaField::Genre, "Jazz".to_string());
        apply_overrides(&mut view, &overrides);
        assert_eq!(view.title.as_deref(), Some("User Title"));
        assert_eq!(view.genre.as_deref(), Some("Jazz"), "genre is written");
        // The overridden title's inference provenance is cleared (the user set it),
        // so the Manager stops flagging it; the still-inferred artist bit remains.
        assert_eq!(
            view.inferred,
            field_bits::ARTIST,
            "only the overridden field's inferred bit clears"
        );
    }

    /// The "3/12" (track / total) form is VALID in the editor, so the overlay apply
    /// path must take the leading number rather than silently dropping the edit (which
    /// left the cell reverting to the scanned number after Apply).
    #[test]
    fn apply_overrides_accepts_the_n_of_total_track_disc_form() {
        let mut view = TrackView {
            audio_key: 1,
            track_no: 1,
            disc_no: 1,
            ..Default::default()
        };
        let mut overrides = HashMap::new();
        overrides.insert(MetaField::Track, "3/12".to_string());
        overrides.insert(MetaField::Disc, "2/2".to_string());
        apply_overrides(&mut view, &overrides);
        assert_eq!(view.track_no, 3, "the leading track number is taken");
        assert_eq!(view.disc_no, 2, "the leading disc number is taken");
    }

    /// A Year override sets BOTH stored dates, so the edit shows whether the Albums
    /// view reads original_date (Original mode) or release_date (Release mode) first.
    #[test]
    fn apply_overrides_year_sets_both_original_and_release_date() {
        let mut view = TrackView {
            audio_key: 1,
            original_date: 1990 << 9,
            release_date: 2005 << 9,
            ..Default::default()
        };
        let mut overrides = HashMap::new();
        overrides.insert(MetaField::Year, "1971".to_string());
        apply_overrides(&mut view, &overrides);
        assert_eq!(view.original_date >> 9, 1971, "original_date year updated");
        assert_eq!(
            view.release_date >> 9,
            1971,
            "release_date year updated too (Release mode reads it first)"
        );
    }

    /// The embed Year write stamps BOTH the recording (release) date and the original
    /// date, mirroring the overlay, so an Original-preferring display reflects it (writing
    /// only RecordingDate left original_date stale and the edit looked like it did not
    /// take).
    #[test]
    fn plan_ops_year_writes_both_recording_and_original_date() {
        let ops = plan_ops(&[(MetaField::Year, Some("1998".to_string()))]).expect("year");
        let dates: Vec<(ItemKey, String)> = ops
            .into_iter()
            .filter_map(|op| match op {
                TagOp::Set(k, v) => Some((k, v)),
                _ => None,
            })
            .collect();
        assert!(
            dates.contains(&(ItemKey::RecordingDate, "1998".to_string())),
            "writes the recording date: {dates:?}"
        );
        assert!(
            dates.contains(&(ItemKey::OriginalReleaseDate, "1998".to_string())),
            "ALSO writes the original date: {dates:?}"
        );
    }

    /// The embed path accepts the same "n/total" form instead of hard-failing the whole
    /// track with "must be a number".
    #[test]
    fn plan_ops_accepts_the_n_of_total_track_form() {
        let ops = plan_ops(&[(MetaField::Track, Some("3/12".to_string()))])
            .expect("\"3/12\" is accepted, not a hard error");
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            TagOp::Set(_, s) => assert_eq!(s, "3", "embeds the leading track number"),
            _ => panic!("expected a Set op"),
        }
    }

    /// An explicit clear (an empty value) BLANKS the field in the overlay: a string
    /// field goes empty, Year zeros both dates, Track zeros its number.
    #[test]
    fn apply_overrides_clears_fields_to_empty() {
        let mut view = TrackView {
            audio_key: 1,
            title: Some("Old Title".into()),
            original_date: 1990 << 9,
            release_date: 1990 << 9,
            track_no: 5,
            ..Default::default()
        };
        let mut overrides = HashMap::new();
        overrides.insert(MetaField::Title, String::new());
        overrides.insert(MetaField::Year, String::new());
        overrides.insert(MetaField::Track, String::new());
        apply_overrides(&mut view, &overrides);
        assert_eq!(view.title.as_deref(), Some(""), "title blanked");
        assert_eq!(view.original_date, 0, "original date cleared");
        assert_eq!(view.release_date, 0, "release date cleared");
        assert_eq!(view.track_no, 0, "track number cleared");
    }

    /// The embed path turns an explicit clear into a tag REMOVE (not an empty value),
    /// so a cleared field ends up absent from the file; Year clear removes both dates.
    #[test]
    fn plan_ops_empty_value_removes_the_tag() {
        let ops = plan_ops(&[(MetaField::Comment, Some(String::new()))]).expect("clear comment");
        assert_eq!(ops.len(), 1);
        assert!(
            matches!(ops[0], TagOp::Remove(_)),
            "a cleared field removes the tag"
        );
        let ops = plan_ops(&[(MetaField::Year, Some(String::new()))]).expect("clear year");
        assert_eq!(ops.len(), 2);
        assert!(
            ops.iter().all(|op| matches!(op, TagOp::Remove(_))),
            "a cleared year removes both date tags"
        );
    }

    #[test]
    fn embed_apply_cancellable_stops_before_touching_files_when_cancelled() {
        // A cancel flag that is already set: the loop must break before the first
        // file is touched, so a bogus path is never opened.
        let cancel = core::sync::atomic::AtomicBool::new(true);
        let mut writer = EmbedWriter { make_backup: false };
        let edits = vec![TrackEdit {
            audio_key: 1,
            path: PathBuf::from("/this/path/does/not/exist.flac"),
            fields: vec![(MetaField::Title, Some("X".to_string()))],
        }];
        let report = writer
            .apply_cancellable(&edits, &cancel)
            .expect("the batch returns Ok even when cancelled");
        assert_eq!(report.applied, 0, "a pre-set cancel skips every file");
        assert!(
            report.failed.is_empty(),
            "nothing was attempted, so nothing failed"
        );
    }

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
            path: PathBuf::new(),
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
            path: PathBuf::new(),
            fields: vec![(MetaField::Artist, None)],
        }])
        .unwrap();
        assert!(s3.get(0xdead_beef).is_none());
        assert!(
            OverlayStore::load(&dir).is_empty(),
            "the reverted store is empty on disk"
        );
    }

    /// `clear` drops every override, persists the empty state, and reports how many
    /// tracks it reverted; clearing an empty overlay is a no-op returning 0.
    #[test]
    fn clear_removes_the_whole_overlay_and_persists_empty() {
        let dir = tmpdir("clear");
        let mut s = OverlayStore::load(&dir);
        s.apply(&[
            TrackEdit {
                audio_key: 1,
                path: PathBuf::new(),
                fields: vec![(MetaField::Artist, Some("A".to_owned()))],
            },
            TrackEdit {
                audio_key: 2,
                path: PathBuf::new(),
                fields: vec![(MetaField::Album, Some("Al".to_owned()))],
            },
        ])
        .unwrap();
        assert!(!s.is_empty());
        assert_eq!(s.clear().unwrap(), 2, "two tracks had overrides");
        assert!(s.is_empty());
        assert!(
            OverlayStore::load(&dir).is_empty(),
            "the cleared state persisted to disk"
        );
        assert_eq!(
            s.clear().unwrap(),
            0,
            "clearing an empty overlay is a no-op"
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
                    path: PathBuf::new(),
                    fields: vec![(MetaField::Title, Some("A".to_owned()))],
                },
                TrackEdit {
                    audio_key: 2,
                    path: PathBuf::new(),
                    fields: vec![(MetaField::Title, Some("B".to_owned()))],
                },
            ])
            .unwrap();
        assert_eq!(report.applied, 2);
        assert!(report.failed.is_empty());
    }

    // ---- EmbedWriter (destructive, file-tag) backend ------------------------

    /// The committed real-music fixtures (`testdata/meta.*`, the Aria corpus),
    /// each tagged title=`Aria`, artist=`Kimiko Ishizaka`, album=`Open Goldberg
    /// Variations`, derived from one master so the audio is identical across
    /// containers. See `testdata/generate-meta.sh`.
    fn testdata_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata")
    }

    /// Read a file's tags through the IN-HOUSE reader (`soul-audio-tags`), the
    /// same reader the library uses, so a test asserts what the app would see.
    fn read_tags(path: &Path) -> soul_audio_tags::Tags {
        let file = fs::File::open(path).unwrap();
        let mut src = embedded_io_adapters::std::FromStd::new(file);
        soul_audio_tags::read_owned(&mut src).unwrap().0
    }

    /// The concatenated bytes of a file's retag-stable audio payload regions
    /// (`soul-audio-tags::payload`), so a test can assert a retag left the audio
    /// untouched, independently of `EmbedWriter`'s own internal verification.
    fn audio_payload(path: &Path) -> Vec<u8> {
        use std::io::{Read, Seek, SeekFrom};
        let file = fs::File::open(path).unwrap();
        let len = file.metadata().unwrap().len();
        let mut src = embedded_io_adapters::std::FromStd::new(file);
        let mut regions: Vec<(u64, u64)> = Vec::new();
        soul_audio_tags::payload::audio_regions(&mut src, len, &mut |o, l| regions.push((o, l)))
            .unwrap();
        assert!(!regions.is_empty(), "fixture has a locatable audio payload");
        let mut f = fs::File::open(path).unwrap();
        let mut out = Vec::new();
        for (off, l) in regions {
            f.seek(SeekFrom::Start(off)).unwrap();
            let mut buf = vec![0u8; l as usize];
            f.read_exact(&mut buf).unwrap();
            out.extend_from_slice(&buf);
        }
        out
    }

    /// `<path>.bak` (the full filename plus `.bak`, like `EmbedWriter` writes).
    fn bak_of(path: &Path) -> PathBuf {
        let mut s = path.as_os_str().to_owned();
        s.push(".bak");
        PathBuf::from(s)
    }

    /// Stage a fixture into a fresh temp dir and return the working copy's path.
    fn staged(case: &str, fixture: &str) -> PathBuf {
        let dir = tmpdir(case);
        let work = dir.join(fixture);
        fs::copy(testdata_dir().join(fixture), &work).unwrap();
        work
    }

    /// FLAC (Vorbis comments): changing artist + title + album round-trips
    /// through the in-house reader, and the audio payload is byte-identical.
    #[test]
    fn embed_flac_round_trip_rewrites_tags_and_keeps_audio_intact() {
        let work = staged("embed_flac", "meta.flac");
        let original_payload = audio_payload(&work);

        let report = EmbedWriter { make_backup: false }
            .apply(&[TrackEdit {
                audio_key: 1,
                path: work.clone(),
                fields: vec![
                    (MetaField::Artist, Some("New Artist".to_owned())),
                    (MetaField::Title, Some("New Title".to_owned())),
                    (MetaField::Album, Some("A Different Album".to_owned())),
                ],
            }])
            .expect("the batch persists (per-track outcomes ride in the report)");

        assert_eq!(report.applied, 1, "failed: {:?}", report.failed);
        assert!(report.failed.is_empty(), "{:?}", report.failed);

        let tags = read_tags(&work);
        assert_eq!(tags.artist.as_deref(), Some("New Artist"));
        assert_eq!(tags.title.as_deref(), Some("New Title"));
        assert_eq!(tags.album.as_deref(), Some("A Different Album"));

        assert_eq!(
            audio_payload(&work),
            original_payload,
            "a tag rewrite must not touch the audio payload"
        );
    }

    /// FLAC: writing multiple artists stores them as DISTINCT tag values (native
    /// multi-value, repeated `ARTIST=`), so the in-house reader surfaces them as a
    /// list - not one "A; B" blob - and the verify step accepts the round-trip.
    #[test]
    fn embed_flac_writes_multiple_artists_as_distinct_values() {
        let work = staged("embed_flac_multi", "meta.flac");
        let report = EmbedWriter { make_backup: false }
            .apply(&[TrackEdit {
                audio_key: 1,
                path: work.clone(),
                fields: vec![(MetaField::Artist, Some("Artist A; Artist B".to_owned()))],
            }])
            .expect("the batch persists");
        assert_eq!(
            report.applied, 1,
            "the multi-value write verifies its round-trip: {:?}",
            report.failed
        );
        let tags = read_tags(&work);
        assert_eq!(
            tags.artist_values,
            vec!["Artist A".to_owned(), "Artist B".to_owned()],
            "the two artists round-trip as distinct values"
        );
        assert_eq!(
            tags.artist.as_deref(),
            Some("Artist A"),
            "the display string is the first artist"
        );
    }

    /// Composer and comment write and read back from a real FLAC, verified by
    /// the field-reads-back check (so the batch only counts as applied when the
    /// round-trip holds).
    #[test]
    fn embed_flac_writes_composer_and_comment() {
        let work = staged("embed_flac_composer_comment", "meta.flac");
        let report = EmbedWriter { make_backup: false }
            .apply(&[TrackEdit {
                audio_key: 1,
                path: work.clone(),
                fields: vec![
                    (MetaField::Composer, Some("John Coltrane".to_owned())),
                    (MetaField::Comment, Some("Ripped from vinyl".to_owned())),
                ],
            }])
            .expect("the batch persists");
        assert_eq!(report.applied, 1, "failed: {:?}", report.failed);
        let tags = read_tags(&work);
        assert_eq!(tags.composer.as_deref(), Some("John Coltrane"));
        assert_eq!(tags.comment.as_deref(), Some("Ripped from vinyl"));
    }

    /// End-to-end through the REAL pipeline: writing composer + comment to a FLAC
    /// then SCANNING its folder bakes them into the v12 index, and the projected
    /// `TrackView` carries them (the whole tags -> import -> index -> views seam).
    #[test]
    fn scanned_composer_and_comment_project_onto_the_track_view() {
        let work = staged("scan_composer_comment", "meta.flac");
        EmbedWriter { make_backup: false }
            .apply(&[TrackEdit {
                audio_key: 1,
                path: work.clone(),
                fields: vec![
                    (
                        MetaField::Composer,
                        Some("Johann Sebastian Bach".to_owned()),
                    ),
                    (
                        MetaField::Comment,
                        Some("Mastered for audiophiles".to_owned()),
                    ),
                ],
            }])
            .expect("tags persist");
        let dir = work.parent().unwrap().to_path_buf();
        let lib = crate::library::Library::scan(&dir).expect("scan succeeds");
        let views = lib.views();
        let t = views
            .iter()
            .find(|t| t.title.is_some())
            .expect("the scanned track is present");
        assert_eq!(t.composer.as_deref(), Some("Johann Sebastian Bach"));
        assert_eq!(t.comment.as_deref(), Some("Mastered for audiophiles"));
    }

    /// MP3 (ID3v2): same round-trip, audio payload (the MPEG frames) intact.
    #[test]
    fn embed_mp3_round_trip_rewrites_tags_and_keeps_audio_intact() {
        let work = staged("embed_mp3", "meta.mp3");
        let original_payload = audio_payload(&work);

        let report = EmbedWriter { make_backup: false }
            .apply(&[TrackEdit {
                audio_key: 7,
                path: work.clone(),
                fields: vec![
                    (MetaField::Artist, Some("New Artist".to_owned())),
                    (MetaField::Title, Some("New Title".to_owned())),
                    (MetaField::Album, Some("A Different Album".to_owned())),
                ],
            }])
            .expect("batch persists");

        assert_eq!(report.applied, 1, "failed: {:?}", report.failed);
        assert!(report.failed.is_empty(), "{:?}", report.failed);

        let tags = read_tags(&work);
        assert_eq!(tags.artist.as_deref(), Some("New Artist"));
        assert_eq!(tags.title.as_deref(), Some("New Title"));
        assert_eq!(tags.album.as_deref(), Some("A Different Album"));

        assert_eq!(
            audio_payload(&work),
            original_payload,
            "a tag rewrite must not touch the audio payload"
        );
    }

    /// M4A (MP4 atoms, ALAC audio): the same round-trip. The mdat audio payload
    /// is compared by content, so even if `lofty` relocates the `moov`/`mdat`
    /// atoms the audio stays byte-identical.
    #[test]
    fn embed_m4a_round_trip_rewrites_tags_and_keeps_audio_intact() {
        let work = staged("embed_m4a", "meta-alac.m4a");
        let original_payload = audio_payload(&work);

        let report = EmbedWriter { make_backup: false }
            .apply(&[TrackEdit {
                audio_key: 11,
                path: work.clone(),
                fields: vec![
                    (MetaField::Artist, Some("New Artist".to_owned())),
                    (MetaField::Title, Some("New Title".to_owned())),
                    (MetaField::Album, Some("A Different Album".to_owned())),
                ],
            }])
            .expect("batch persists");

        assert_eq!(report.applied, 1, "failed: {:?}", report.failed);
        assert!(report.failed.is_empty(), "{:?}", report.failed);

        let tags = read_tags(&work);
        assert_eq!(tags.artist.as_deref(), Some("New Artist"));
        assert_eq!(tags.title.as_deref(), Some("New Title"));
        assert_eq!(tags.album.as_deref(), Some("A Different Album"));

        assert_eq!(
            audio_payload(&work),
            original_payload,
            "a tag rewrite must not touch the audio payload"
        );
    }

    /// A `None` value REMOVES the embedded field: the fixture's album tag is
    /// dropped, while the untouched fields survive and the audio is intact.
    #[test]
    fn embed_none_value_removes_a_field() {
        let work = staged("embed_remove", "meta.flac");
        let original_payload = audio_payload(&work);
        assert_eq!(
            read_tags(&work).album.as_deref(),
            Some("Open Goldberg Variations"),
            "the fixture starts with an album tag"
        );

        let report = EmbedWriter { make_backup: false }
            .apply(&[TrackEdit {
                audio_key: 3,
                path: work.clone(),
                fields: vec![(MetaField::Album, None)],
            }])
            .expect("batch persists");
        assert_eq!(report.applied, 1, "failed: {:?}", report.failed);

        let tags = read_tags(&work);
        assert_eq!(tags.album, None, "a None value removed the album tag");
        assert_eq!(
            tags.title.as_deref(),
            Some("Aria"),
            "an untouched field survives"
        );
        assert_eq!(audio_payload(&work), original_payload, "audio still intact");
    }

    /// A read-only file is recorded in `WriteReport::failed` (keyed by its
    /// `audio_key`), the original is left byte-identical, and the batch still
    /// returns `Ok` (a per-track rejection never fails the whole batch).
    // The cleanup clears the read-only attribute it set (Windows test fixture
    // teardown); the lint's "world-writable on Unix" concern does not apply to a
    // throwaway temp file we are about to drop.
    #[allow(clippy::permissions_set_readonly_false)]
    #[test]
    fn embed_read_only_file_is_failed_and_left_byte_identical() {
        let work = staged("embed_readonly", "meta.flac");
        let before = fs::read(&work).unwrap();

        let mut perms = fs::metadata(&work).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&work, perms).unwrap();

        let report = EmbedWriter { make_backup: false }
            .apply(&[TrackEdit {
                audio_key: 42,
                path: work.clone(),
                fields: vec![(MetaField::Title, Some("Nope".to_owned()))],
            }])
            .expect("a read-only file is a per-track failure, not a batch error");

        assert_eq!(report.applied, 0);
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, 42, "failure is keyed by audio_key");

        // Restore write permission so the assert (and temp-dir teardown) can read.
        let mut perms = fs::metadata(&work).unwrap().permissions();
        perms.set_readonly(false);
        fs::set_permissions(&work, perms).unwrap();
        assert_eq!(
            fs::read(&work).unwrap(),
            before,
            "a rejected file must be left byte-identical"
        );
    }

    /// `make_backup: true` leaves a correct `<path>.bak` (the untouched
    /// original) next to the rewritten file.
    #[test]
    fn embed_make_backup_leaves_the_untouched_original() {
        let work = staged("embed_backup", "meta.flac");
        let original = fs::read(&work).unwrap();

        let report = EmbedWriter { make_backup: true }
            .apply(&[TrackEdit {
                audio_key: 9,
                path: work.clone(),
                fields: vec![(MetaField::Artist, Some("New Artist".to_owned()))],
            }])
            .expect("batch persists");
        assert_eq!(report.applied, 1, "failed: {:?}", report.failed);

        let bak = bak_of(&work);
        assert!(bak.exists(), "a .bak was written");
        assert_eq!(
            fs::read(&bak).unwrap(),
            original,
            "the backup is the untouched original"
        );
        assert_eq!(
            read_tags(&work).artist.as_deref(),
            Some("New Artist"),
            "the live file carries the new tag"
        );
    }
}
