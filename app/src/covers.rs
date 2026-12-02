//! The on-disk custom-cover store: user-uploaded artwork for an ARTIST or an
//! ALBUM, kept as one flat file per entity under `<config>/covers` and shown
//! everywhere that artist/album's art appears (grid cards + detail heroes).
//!
//! Layout:
//! ```text
//! <config>/covers/
//!   artist-<slug>.<ext>                 (a custom artist avatar)
//!   albumuid-<source_uid>-<album_uid>.<ext>  (a custom album cover, keyed by uid)
//!   index.tsv                           (albumuid stem -> stable path identity key)
//!   legacy-albumid/                     (retired pre-uid albumid-<fnv>.<ext> files)
//!   legacy-title-keyed/                 (retired pre-identity album-<slug>.<ext> files)
//! ```
//!
//! The file STEM is the identity, so a cover survives library rescans (which
//! re-mint volatile track ids). An artist is keyed by its name slugified
//! (`artist-<slug>`). An album is keyed by its durable `.soulidx` v9
//! [`AlbumUidRef`](soul_player_host::AlbumUidRef) (`(source_uid, album_uid)`),
//! so its cover follows the album through a retag, a renumber or a move (all of
//! which change the path and its FNV hash but keep the album uid). Two editions
//! keep separate covers because they have distinct album uids.
//!
//! An ephemeral source (`source_uid == 0`) mints no uids, so there a cover is
//! keyed by the pre-uid path identity ([`AlbumIdentity::Path`],
//! [`soul_player_host::album_identity_key`]) under an `albumid-<fnv>` stem. The
//! two pre-v9 keyings (`albumid-<fnv>` path-identity covers and `album-<slug>`
//! title covers) are ADOPTED losslessly to the uid stem on the first library
//! change that sees the album, keeping the old file as a backup until every
//! album that showed it has adopted it. `covers/index.tsv` records each uid
//! cover's stable path identity, so a cover re-attaches by path after an
//! identity reset (Task 7). Mirrors the proven playlist custom-cover feature
//! (`playlists::store::set_custom_cover`): same accepted extensions, same
//! 16 MiB cap, same remove-old-then-copy replace, same path-resolves-to-`None`-
//! when-the-file-vanished semantics.
#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config;

/// Accepted custom-cover image extensions, lowercased and without the dot.
/// Matches `playlists::store::CUSTOM_COVER_EXTENSIONS`.
// Unused by production code since Task 11 rewired the custom-art call sites onto
// `media_v2` (the core-backed wrapper); still exercised by this module's own tests.
// Task 13 deletes this module.
#[allow(dead_code)]
const COVER_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

/// Maximum accepted custom-cover source file size: 16 MiB (matches the
/// playlist custom-cover cap).
#[allow(dead_code)]
const COVER_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Where retired pre-identity, title-keyed album covers are moved (kept, never
/// deleted). A sub-folder, so [`CoverStore::load`]'s flat scan never re-reads them.
const LEGACY_TITLE_BACKUP_DIR: &str = "legacy-title-keyed";

/// Where retired pre-uid, path-identity-keyed album covers (`albumid-<fnv>`) are
/// moved once adopted to the album uid. A sub-folder, kept never deleted.
const LEGACY_ALBUMID_BACKUP_DIR: &str = "legacy-albumid";

/// The adoption ledger inside each backup dir: one `legacy-stem<TAB>albumuid-stem`
/// line per cover adopted from a legacy file, so a cover the user cleared is not
/// copied back while that legacy file still waits to be retired.
const ADOPTION_LEDGER: &str = "adopted.tsv";

/// Maps each uid-keyed cover stem to the album's stable path identity key
/// (`albumuid-stem<TAB>path identity key`), so after an identity reset re-mints
/// an album's `source_uid` its cover re-attaches by path (Task 7).
const INDEX_FILE: &str = "index.tsv";

/// The extension of an in-flight copy. A copy is written as `<name>.partial` and
/// renamed into place only when complete, so a crash never leaves a truncated
/// file under a cover stem; [`CoverStore::load`] discards leftovers.
const PARTIAL_EXT: &str = "partial";

/// An album's durable identity for its custom cover.
///
/// [`Uid`](Self::Uid) is the stable `.soulidx` v9 `(source_uid, album_uid)` pair:
/// it survives retags, renumbers and moves. [`Path`](Self::Path) keeps the pre-uid
/// [`soul_player_host::album_identity_key`] form (album folder + title), used only
/// for an ephemeral source (`source_uid == 0`, `Library::scan` / the
/// `SOUL_PLAYER_FOLDER` harness) and as the match key for migration / re-attach.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum AlbumIdentity {
    /// The durable album uid within its source.
    Uid { source_uid: u64, album_uid: u32 },
    /// A pre-uid path identity key (ephemeral source, or a migration match key).
    Path(String),
}

impl AlbumIdentity {
    /// Build a path-identity [`AlbumIdentity::Path`] from an
    /// [`soul_player_host::album_identity_key`] string.
    pub(crate) fn new(key: String) -> Self {
        Self::Path(key)
    }

    /// Whether this identity names a distinct album. A real uid always does; a
    /// title-only path fallback ([`soul_player_host::unlocated_album_identity_key`])
    /// is shared by every same-title album, so no cover is ever stored under one.
    pub(crate) fn is_located(&self) -> bool {
        match self {
            Self::Uid { .. } => true,
            Self::Path(key) => !soul_player_host::is_unlocated_album_identity_key(key),
        }
    }
}

/// What [`CoverStore::adopt_identity_covers`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct LegacyCoverAdoption {
    /// Uid covers written from a legacy file.
    pub(crate) adopted: usize,
    /// Legacy files moved to their backup dir after all their adoptions succeeded.
    pub(crate) retired: usize,
    /// Legacy files left in place (no current album, or an adoption failed).
    pub(crate) kept: usize,
}

/// FNV-1a 64 over `s`'s UTF-8 bytes (offset basis 0xcbf29ce484222325, prime
/// 0x100000001b3). Fixed by specification, so cover file names stay stable.
fn fnv1a64(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The file stem an album's cover is stored under: the uid form for a real
/// album, the legacy path-identity form for an ephemeral one.
fn album_identity_stem(id: &AlbumIdentity) -> String {
    match id {
        AlbumIdentity::Uid {
            source_uid,
            album_uid,
        } => format!("albumuid-{source_uid:016x}-{album_uid:08x}"),
        AlbumIdentity::Path(key) => albumid_stem(key),
    }
}

/// The pre-uid, path-identity stem (`albumid-<fnv>`), the key used before v9 and
/// the match key for adopting such a cover to its album uid.
fn albumid_stem(path_key: &str) -> String {
    format!("albumid-{:016x}", fnv1a64(path_key))
}

/// The pre-identity, title-keyed album stem (`album-<slug>`). Used only to match
/// legacy files during adoption.
fn album_title_stem(name: &str) -> String {
    format!("album-{}", slug(name))
}

/// Whether `stem` is a pre-identity, title-keyed album cover (`album-<slug>`).
fn is_legacy_title_stem(stem: &str) -> bool {
    stem.starts_with("album-")
}

/// Whether `stem` is a pre-uid, path-identity album cover (`albumid-<fnv>`).
/// Disjoint from both `album-` (title) and `albumuid-` (the current uid key).
fn is_legacy_albumid_stem(stem: &str) -> bool {
    stem.starts_with("albumid-")
}

/// Whether `stem` is any pre-v9 album cover (title- or path-identity-keyed), so a
/// caller can skip the adoption pass entirely once none remain.
fn is_legacy_album_stem(stem: &str) -> bool {
    is_legacy_title_stem(stem) || is_legacy_albumid_stem(stem)
}

/// The loaded custom-cover store: the `<config>/covers` directory plus each
/// stored file stem (`artist-<slug>` / `albumuid-<...>`, plus any legacy
/// `albumid-<fnv>` / `album-<slug>` awaiting adoption) mapped to its file (with
/// its extension), so a path lookup never lists the directory: it runs per card,
/// per frame.
pub(crate) struct CoverStore {
    dir: PathBuf,
    known: HashMap<String, PathBuf>,
    /// Each uid cover stem's stable path identity key, supplied by the app every
    /// library change via [`note_album_identity`](Self::note_album_identity). Lets
    /// [`set_album_cover`](Self::set_album_cover) record the `index.tsv` line a
    /// post-reset re-attach needs, without the uid stem carrying the path itself.
    identity_keys: HashMap<String, String>,
    /// The `(albumuid stem, path key)` pairs already in [`INDEX_FILE`], so each
    /// line is appended at most once and a reset re-attach can look covers up by path.
    index: HashSet<(String, String)>,
}

/// The `<config>/covers` directory. Falls back to `./covers` only if the
/// config dir can't be resolved (never in practice), mirroring
/// `playlists::store::playlist_store_path`'s own fallback.
fn covers_dir() -> PathBuf {
    config::soul_player_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("covers")
}

/// Slugify `name` for use in a cover file stem: lowercase, every non
/// ascii-alphanumeric char becomes `-`, consecutive `-` collapse, and leading/
/// trailing `-` are trimmed. Two names that slugify the same share a stem (an
/// accepted collision risk, as with playlist slugs).
fn slug(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// The file stem an artist's avatar is stored under.
#[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
fn artist_stem(name: &str) -> String {
    format!("artist-{}", slug(name))
}

/// Copy `src` to `dst` crash-safely: into `<dst>.partial` first, then renamed
/// over `dst`, so `dst` only ever exists complete. The partial file is removed
/// on failure.
fn copy_into_place(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut partial = dst.as_os_str().to_owned();
    partial.push(".");
    partial.push(PARTIAL_EXT);
    let partial = PathBuf::from(partial);
    let res = fs::copy(src, &partial).and_then(|_| fs::rename(&partial, dst));
    if res.is_err() {
        let _ = fs::remove_file(&partial);
    }
    res
}

/// A free path for `name` in `dir`: `name` itself, else `stem (2).ext`,
/// `stem (3).ext`, ..., so an earlier backup is never overwritten.
fn free_backup_path(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let p = Path::new(name);
    let stem = p.file_stem().unwrap_or(name).to_string_lossy();
    let ext = p
        .extension()
        .map_or_default(|e| format!(".{}", e.to_string_lossy()));
    (2u32..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|c| !c.exists())
        .expect("an unused backup name")
}

/// The `(legacy stem, uid stem)` pairs already adopted into `backup_dir`'s
/// [`ADOPTION_LEDGER`]. Empty when the ledger is missing or unreadable.
fn read_ledger(dir: &Path, backup_dir: &str) -> HashSet<(String, String)> {
    fs::read_to_string(dir.join(backup_dir).join(ADOPTION_LEDGER))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// Whether appending to `f` must start with a newline: the file is non-empty and
/// its last byte is not `\n` (a crash mid-write left a torn line), so a fresh
/// append would otherwise glue onto that fragment. Shared by the ledger and the
/// index appends.
fn needs_leading_newline(f: &mut fs::File) -> std::io::Result<bool> {
    use std::io::{Read as _, Seek as _};
    if f.metadata()?.len() == 0 {
        return Ok(false);
    }
    let mut last = [0u8];
    f.seek(std::io::SeekFrom::End(-1))?;
    f.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}

/// Append adopted `(legacy stem, uid stem)` pairs to `backup_dir`'s ledger as one
/// write of complete lines. If the file's last line was torn (a crash mid-write
/// left no trailing newline), the batch starts on a fresh line so the torn
/// fragment can't swallow its first entry.
fn append_ledger(dir: &Path, backup_dir: &str, pairs: &[(String, String)]) -> std::io::Result<()> {
    use std::io::Write as _;
    let backup = dir.join(backup_dir);
    fs::create_dir_all(&backup)?;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(backup.join(ADOPTION_LEDGER))?;
    let mut batch = String::new();
    if needs_leading_newline(&mut f)? {
        batch.push('\n');
    }
    for (legacy, adopted) in pairs {
        batch.push_str(legacy);
        batch.push('\t');
        batch.push_str(adopted);
        batch.push('\n');
    }
    f.write_all(batch.as_bytes())
}

/// The persisted `(albumuid stem, path key)` pairs in [`INDEX_FILE`]. Empty when
/// the file is missing or unreadable (the re-attach hint is then simply absent).
fn load_index(dir: &Path) -> HashSet<(String, String)> {
    fs::read_to_string(dir.join(INDEX_FILE))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// Append one `albumuid-stem<TAB>path key` line to [`INDEX_FILE`], starting on a
/// fresh line if the last one was torn (as [`append_ledger`]).
fn append_index_line(dir: &Path, stem: &str, path_key: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    fs::create_dir_all(dir)?;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(dir.join(INDEX_FILE))?;
    let mut line = String::new();
    if needs_leading_newline(&mut f)? {
        line.push('\n');
    }
    line.push_str(stem);
    line.push('\t');
    line.push_str(path_key);
    line.push('\n');
    f.write_all(line.as_bytes())
}

#[cfg(test)]
thread_local! {
    /// How many times this thread listed a covers directory (see [`list_dir`]).
    static DIR_LISTINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `fs::read_dir`, counted per thread in test builds so a test can assert how
/// often the store lists its directory.
fn list_dir(dir: &Path) -> std::io::Result<fs::ReadDir> {
    #[cfg(test)]
    DIR_LISTINGS.with(|n| n.set(n.get() + 1));
    fs::read_dir(dir)
}

/// `path`'s modification time, `None` when unreadable.
fn modified(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Remove every file in `dir` whose stem is exactly `stem` (best-effort;
/// ignores I/O errors). Clearing a cover removes every extension it was
/// saved under.
#[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
fn remove_by_stem(dir: &Path, stem: &str) {
    let Ok(read) = list_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_stem().and_then(|s| s.to_str()) == Some(stem) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Remove every file in `dir` whose stem is `stem`, except `keep` (the cover
/// just written). Best-effort, like [`remove_by_stem`].
#[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
fn remove_by_stem_except(dir: &Path, stem: &str, keep: &Path) {
    let Ok(read) = list_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path != keep && path.is_file() && path.file_stem().and_then(|s| s.to_str()) == Some(stem)
        {
            let _ = fs::remove_file(&path);
        }
    }
}

/// One album an adoption pass can carry a legacy cover to: its uid cover stem,
/// whether that identity is distinct enough to hold a cover, and the stable path
/// key an adopted cover is indexed under.
struct AdoptTarget {
    stem: String,
    located: bool,
    path_key: String,
}

/// Push `t` into `v` unless an entry with the same stem is already there (two
/// albums that resolve to one target stem adopt once, not twice).
fn push_unique(v: &mut Vec<AdoptTarget>, t: AdoptTarget) {
    if !v.iter().any(|x| x.stem == t.stem) {
        v.push(t);
    }
}

impl CoverStore {
    /// Load the store: ensure `<config>/covers` exists, then scan it once and
    /// record every file under its stem, discarding any `.partial` copy a crash
    /// left behind and ignoring the [`INDEX_FILE`]. Two files under one stem (a
    /// crash between writing a new cover and removing the old extension) resolve
    /// to the newer one. Best-effort: a missing/unreadable directory just yields
    /// an empty `known` map (nothing has a custom cover yet). Never panics.
    pub(crate) fn load() -> Self {
        let dir = covers_dir();
        let _ = fs::create_dir_all(&dir);
        let mut known: HashMap<String, PathBuf> = HashMap::new();
        if let Ok(read) = list_dir(&dir) {
            for entry in read.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                if path.file_name().and_then(|n| n.to_str()) == Some(INDEX_FILE) {
                    continue;
                }
                if path.extension().is_some_and(|e| e == PARTIAL_EXT) {
                    let _ = fs::remove_file(&path);
                } else if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    let newer = known
                        .get(stem)
                        .is_none_or(|old| modified(&path) > modified(old));
                    if newer {
                        known.insert(stem.to_string(), path);
                    }
                }
            }
        }
        let index = load_index(&dir);
        Self {
            dir,
            known,
            identity_keys: HashMap::new(),
            index,
        }
    }

    /// Validate `src` (an accepted image extension, lowercased, a real file at
    /// most [`COVER_MAX_BYTES`]) and copy it into the store as `<stem>.<ext>`
    /// (crash-safely, see [`copy_into_place`]). Only once the new file is in
    /// place is any other `<stem>.*` removed, so a failed copy never costs the
    /// previous cover and a replacement under a different extension doesn't
    /// orphan the old file. Returns `true` iff
    /// applied; never panics (an invalid `src` or any I/O failure yields
    /// `false`). Shared by [`Self::set_artist_cover`]/[`Self::set_album_cover`].
    #[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
    fn set_cover(&mut self, stem: String, src: &Path) -> bool {
        let Some(ext) = src
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_lowercase)
        else {
            return false;
        };
        if !COVER_EXTS.contains(&ext.as_str()) {
            return false;
        }
        let Ok(metadata) = fs::metadata(src) else {
            return false;
        };
        if !metadata.is_file() || metadata.len() > COVER_MAX_BYTES {
            return false;
        }
        if fs::create_dir_all(&self.dir).is_err() {
            return false;
        }
        let dst = self.dir.join(format!("{stem}.{ext}"));
        if copy_into_place(src, &dst).is_err() {
            return false;
        }
        remove_by_stem_except(&self.dir, &stem, &dst);
        self.known.insert(stem, dst);
        true
    }

    /// Set artist `name`'s custom avatar from the image file `src`.
    #[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
    pub(crate) fn set_artist_cover(&mut self, name: &str, src: &Path) -> bool {
        self.set_cover(artist_stem(name), src)
    }

    /// Set the album's custom cover from the image file `src`. Refused (`false`)
    /// for a title-only identity (see [`AlbumIdentity::is_located`]). Records the
    /// cover's stable path identity in [`INDEX_FILE`] when known, so it re-attaches
    /// after an identity reset.
    #[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
    pub(crate) fn set_album_cover(&mut self, id: &AlbumIdentity, src: &Path) -> bool {
        if !id.is_located() {
            return false;
        }
        let stem = album_identity_stem(id);
        if !self.set_cover(stem, src) {
            return false;
        }
        self.maybe_record_index(id);
        true
    }

    /// Remember album `id`'s stable path identity `path_key`, as the app knows it
    /// every library change, and record its `index.tsv` line if a cover already
    /// exists. A no-op for a path identity (only uid covers re-attach by path).
    pub(crate) fn note_album_identity(&mut self, id: &AlbumIdentity, path_key: &str) {
        if path_key.is_empty() {
            return;
        }
        if let AlbumIdentity::Uid { .. } = id {
            let stem = album_identity_stem(id);
            self.identity_keys
                .insert(stem.clone(), path_key.to_string());
            self.record_index(&stem, path_key);
        }
    }

    /// Append `stem`'s path identity to [`INDEX_FILE`] once, but only for a uid
    /// stem that actually has a cover on disk (so the index names real re-attach
    /// candidates, not every album).
    fn record_index(&mut self, stem: &str, path_key: &str) {
        if path_key.is_empty() || !stem.starts_with("albumuid-") || !self.known.contains_key(stem) {
            return;
        }
        let entry = (stem.to_string(), path_key.to_string());
        if self.index.contains(&entry) {
            return;
        }
        if append_index_line(&self.dir, stem, path_key).is_ok() {
            self.index.insert(entry);
        }
    }

    /// Record `id`'s `index.tsv` line if it is a uid identity whose path key the
    /// store already knows (from [`note_album_identity`](Self::note_album_identity)).
    #[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
    fn maybe_record_index(&mut self, id: &AlbumIdentity) {
        if let AlbumIdentity::Uid { .. } = id {
            let stem = album_identity_stem(id);
            if let Some(path_key) = self.identity_keys.get(&stem).cloned() {
                self.record_index(&stem, &path_key);
            }
        }
    }

    /// The absolute path to the stored cover for `stem`, if one was recorded. A single map
    /// lookup with NO filesystem stat: the `known` map is maintained authoritatively
    /// (set / clear / import / rekey all update it), so a browse grid trusts it. F5 (nav-instant)
    /// dropped the per-call `is_file` stat this otherwise paid per visible custom-covered tile
    /// per committing frame. A cover deleted OUT OF BAND (bypassing the store) is handled
    /// downstream rather than stat-gated here: the media module's worker read of the returned
    /// path fails and the tile shows its placeholder, off the UI thread.
    #[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
    fn cover_path(&self, stem: &str) -> Option<PathBuf> {
        self.known.get(stem).cloned()
    }

    /// Artist `name`'s custom avatar path, or `None` if unset/missing.
    #[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
    pub(crate) fn artist_cover_path(&self, name: &str) -> Option<PathBuf> {
        self.cover_path(&artist_stem(name))
    }

    /// The album's custom cover path, or `None` if unset/missing.
    #[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
    pub(crate) fn album_cover_path(&self, id: &AlbumIdentity) -> Option<PathBuf> {
        self.cover_path(&album_identity_stem(id))
    }

    /// Move the album's custom cover from identity `old` to `new` (an organize
    /// Move gave the album a new identity). Never overwrites: when `new`
    /// already has a cover, `old`'s stays where it is. The rename stays inside
    /// the covers directory, so it is atomic: the cover exists under exactly one
    /// stem at every moment. `true` iff the cover moved.
    #[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
    pub(crate) fn rekey_album_cover(&mut self, old: &AlbumIdentity, new: &AlbumIdentity) -> bool {
        let Some((src, dst_stem, dst)) = self.carry_target(old, new) else {
            return false;
        };
        if let Err(err) = fs::rename(&src, &dst) {
            tracing::warn!(error = %err, "could not move an album cover to its new identity");
            return false;
        }
        self.known.remove(&album_identity_stem(old));
        self.known.insert(dst_stem, dst);
        self.maybe_record_index(new);
        true
    }

    /// Copy the album's custom cover from identity `old` to `new` (an organize
    /// Copy made a second album), keeping `old`'s. Never overwrites an existing
    /// cover under `new`; written crash-safely ([`copy_into_place`]). `true` iff
    /// copied.
    #[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
    pub(crate) fn copy_album_cover(&mut self, old: &AlbumIdentity, new: &AlbumIdentity) -> bool {
        let Some((src, dst_stem, dst)) = self.carry_target(old, new) else {
            return false;
        };
        if let Err(err) = copy_into_place(&src, &dst) {
            tracing::warn!(error = %err, "could not copy an album cover to a new identity");
            return false;
        }
        self.known.insert(dst_stem, dst);
        self.maybe_record_index(new);
        true
    }

    /// For carrying `old`'s cover to `new`: its current file, the new stem and
    /// the new file (same extension). `None` when there is nothing to carry
    /// (no cover, a title-only identity, the same key) or `new` already has a
    /// cover, which is never overwritten.
    #[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
    fn carry_target(
        &self,
        old: &AlbumIdentity,
        new: &AlbumIdentity,
    ) -> Option<(PathBuf, String, PathBuf)> {
        if old == new || !old.is_located() || !new.is_located() {
            return None;
        }
        let src = self.album_cover_path(old)?;
        let dst_stem = album_identity_stem(new);
        if self.known.contains_key(&dst_stem) {
            return None;
        }
        let ext = src.extension()?.to_str()?.to_string();
        let dst = self.dir.join(format!("{dst_stem}.{ext}"));
        (!dst.exists()).then_some((src, dst_stem, dst))
    }

    /// Re-attach uid covers to the albums in `albums` (new uid identity, stable
    /// path key) after an identity reset re-minted their `source_uid`: for an
    /// album with no cover of its own, an older albumuid cover recorded in
    /// [`INDEX_FILE`] under the same path identity is copied to the new stem
    /// (lossless, the old file is left as-is). Returns how many re-attached.
    /// Idempotent: an album that already has its own cover is skipped.
    ///
    /// Wired into the identity-reset flow (Task 7): `main::reattach_after_identity_reset`
    /// calls it with every live album's fresh uid identity + stable path key after a
    /// root's `source_uid` was re-minted.
    pub(crate) fn reattach_by_path<'a>(
        &mut self,
        albums: impl IntoIterator<Item = (&'a AlbumIdentity, &'a str)>,
    ) -> usize {
        let mut count = 0;
        for (id, path_key) in albums {
            if path_key.is_empty() {
                continue;
            }
            let AlbumIdentity::Uid { .. } = id else {
                continue;
            };
            let new_stem = album_identity_stem(id);
            if self.known.contains_key(&new_stem) {
                continue;
            }
            let source = self
                .index
                .iter()
                .filter(|(s, pk)| pk == path_key && *s != new_stem)
                .find_map(|(s, _)| self.known.get(s).cloned());
            let Some(src) = source else {
                continue;
            };
            let Some(ext) = src.extension().and_then(|e| e.to_str()).map(str::to_string) else {
                continue;
            };
            let dst = self.dir.join(format!("{new_stem}.{ext}"));
            if copy_into_place(&src, &dst).is_ok() {
                self.known.insert(new_stem.clone(), dst);
                self.identity_keys
                    .insert(new_stem.clone(), path_key.to_string());
                self.record_index(&new_stem, path_key);
                count += 1;
            }
        }
        count
    }

    /// Delete the stored cover for `stem` (best-effort) and forget it.
    #[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
    fn clear_cover(&mut self, stem: &str) {
        remove_by_stem(&self.dir, stem);
        self.known.remove(stem);
    }

    /// Clear artist `name`'s custom avatar.
    #[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
    pub(crate) fn clear_artist_cover(&mut self, name: &str) {
        self.clear_cover(&artist_stem(name));
    }

    /// Clear the album's custom cover.
    #[allow(dead_code)] // unused since Task 11; Task 13 deletes this module.
    pub(crate) fn clear_album_cover(&mut self, id: &AlbumIdentity) {
        self.clear_cover(&album_identity_stem(id));
    }

    /// Whether any pre-v9 album cover (path-identity `albumid-<fnv>` or
    /// title-keyed `album-<slug>`) is still in the store. Cheap (a scan of the
    /// known stems), so callers can check it on every library change.
    pub(crate) fn has_legacy_album_covers(&self) -> bool {
        self.known.keys().any(|s| is_legacy_album_stem(s))
    }

    /// Adopt the pre-v9 album covers of `albums` (uid identity, stable path key,
    /// display title) to each album's uid cover stem, preserving what each album
    /// showed before uid keys. Two pre-v9 keyings are carried:
    ///
    /// - a path-identity `albumid-<fnv(path key)>` cover copies to the album's
    ///   `albumuid-<...>` stem and, once every album sharing it has adopted it,
    ///   retires to [`LEGACY_ALBUMID_BACKUP_DIR`];
    /// - a title-keyed `album-<slug(title)>` cover adopts straight to the uid
    ///   stem and retires to [`LEGACY_TITLE_BACKUP_DIR`].
    ///
    /// A cover already under the uid stem is never overwritten; a file already
    /// adopted (the per-backup [`ADOPTION_LEDGER`]) is not copied again, so a
    /// cover the user cleared stays cleared. An album with only a title-only
    /// identity counts as a failed copy. A legacy file is retired only when every
    /// copy for it succeeded AND `may_retire` (every configured source has landed,
    /// so no album that showed it can still appear); a file matching no listed
    /// album stays for a later library. Path-identity covers are adopted first, so
    /// an album with both keeps the more specific one. Artist covers are untouched.
    /// Idempotent.
    pub(crate) fn adopt_identity_covers<'a>(
        &mut self,
        albums: impl IntoIterator<Item = (&'a AlbumIdentity, &'a str, &'a str)>,
        may_retire: bool,
    ) -> LegacyCoverAdoption {
        let mut out = LegacyCoverAdoption::default();
        let title_files = self.legacy_files(is_legacy_title_stem);
        let albumid_files = self.legacy_files(is_legacy_albumid_stem);
        if title_files.is_empty() && albumid_files.is_empty() {
            return out;
        }
        let mut by_title: HashMap<String, Vec<AdoptTarget>> = HashMap::new();
        let mut by_albumid: HashMap<String, Vec<AdoptTarget>> = HashMap::new();
        for (id, path_key, title) in albums {
            let stem = album_identity_stem(id);
            let located = id.is_located();
            push_unique(
                by_title.entry(album_title_stem(title)).or_default(),
                AdoptTarget {
                    stem: stem.clone(),
                    located,
                    path_key: path_key.to_string(),
                },
            );
            // Only a real uid identity adopts a path-identity cover: an ephemeral
            // album's own `albumid-` cover must never be "adopted" to itself.
            if matches!(id, AlbumIdentity::Uid { .. }) && !path_key.is_empty() {
                push_unique(
                    by_albumid.entry(albumid_stem(path_key)).or_default(),
                    AdoptTarget {
                        stem,
                        located,
                        path_key: path_key.to_string(),
                    },
                );
            }
        }
        self.adopt_from(
            albumid_files,
            &by_albumid,
            LEGACY_ALBUMID_BACKUP_DIR,
            may_retire,
            &mut out,
        );
        self.adopt_from(
            title_files,
            &by_title,
            LEGACY_TITLE_BACKUP_DIR,
            may_retire,
            &mut out,
        );
        out
    }

    /// The known `(stem, file)` pairs whose stem matches `is_legacy`, snapshotted
    /// so the adoption loop can mutate `known` while it runs.
    fn legacy_files(&self, is_legacy: fn(&str) -> bool) -> Vec<(String, PathBuf)> {
        self.known
            .iter()
            .filter(|(s, _)| is_legacy(s))
            .map(|(s, p)| (s.clone(), p.clone()))
            .collect()
    }

    /// Adopt `legacy` files (keyed by source stem) to the uid targets grouped in
    /// `by_stem`, retiring a fully-adopted file to `backup_dir`. The shared body of
    /// both pre-v9 keyings; see [`adopt_identity_covers`](Self::adopt_identity_covers).
    fn adopt_from(
        &mut self,
        legacy: Vec<(String, PathBuf)>,
        by_stem: &HashMap<String, Vec<AdoptTarget>>,
        backup_dir: &str,
        may_retire: bool,
        out: &mut LegacyCoverAdoption,
    ) {
        if legacy.is_empty() {
            return;
        }
        let ledger = read_ledger(&self.dir, backup_dir);
        for (stem, src) in legacy {
            if !src.is_file() {
                self.known.remove(&stem); // vanished out-of-band
                continue;
            }
            let Some(targets) = by_stem.get(&stem) else {
                out.kept += 1;
                continue;
            };
            let ext = src
                .extension()
                .and_then(|e| e.to_str())
                .map_or_else(|| "png".to_string(), str::to_lowercase);
            let mut all_ok = true;
            let mut adopted = Vec::new();
            for t in targets {
                if !t.located {
                    all_ok = false;
                    continue;
                }
                if self.known.contains_key(&t.stem)
                    || ledger.contains(&(stem.clone(), t.stem.clone()))
                {
                    continue;
                }
                let dst = self.dir.join(format!("{}.{ext}", t.stem));
                match copy_into_place(&src, &dst) {
                    Ok(()) => {
                        self.known.insert(t.stem.clone(), dst);
                        adopted.push((stem.clone(), t.stem.clone()));
                        out.adopted += 1;
                        if !t.path_key.is_empty() {
                            self.identity_keys
                                .insert(t.stem.clone(), t.path_key.clone());
                        }
                        self.record_index(&t.stem, &t.path_key);
                    }
                    Err(err) => {
                        tracing::warn!(%stem, error = %err, "could not adopt a legacy album cover");
                        all_ok = false;
                    }
                }
            }
            if !adopted.is_empty()
                && let Err(err) = append_ledger(&self.dir, backup_dir, &adopted)
            {
                tracing::warn!(%stem, error = %err, "could not record adopted album covers");
            }
            let backup = self.dir.join(backup_dir);
            let retired = all_ok
                && may_retire
                && fs::create_dir_all(&backup).is_ok()
                && src
                    .file_name()
                    .is_some_and(|name| fs::rename(&src, free_backup_path(&backup, name)).is_ok());
            if retired {
                self.known.remove(&stem);
                out.retired += 1;
            } else {
                out.kept += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp directory unique to this call (process id + atomic counter), so
    /// parallel tests never collide. Holds only the *source* image a test
    /// copies from; never the cover store itself (that lives under the test
    /// thread's own config dir). Mirrors `playlists::store`'s own helper.
    fn temp_source_dir() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "soul_rune_cover_src_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Write a tiny but real PNG (just the 8-byte file signature; it never
    /// needs to decode, only to exist as a `.png` under the size cap) to a
    /// fresh temp dir and return its path.
    fn write_temp_png() -> PathBuf {
        const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        let path = temp_source_dir().join("source.png");
        fs::write(&path, PNG_SIGNATURE).unwrap();
        path
    }

    fn write_temp_file(name: &str, bytes: &[u8]) -> PathBuf {
        let path = temp_source_dir().join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    /// How many times this thread has listed a covers directory so far.
    fn dir_listings() -> usize {
        DIR_LISTINGS.with(std::cell::Cell::get)
    }

    /// A located path identity (an ephemeral source or a migration match key).
    fn id(s: &str) -> AlbumIdentity {
        AlbumIdentity::new(s.to_string())
    }

    /// A distinct album uid identity, as a real v9 album carries.
    fn uid(n: u32) -> AlbumIdentity {
        AlbumIdentity::Uid {
            source_uid: 0xfeed_0000_0000_0000 | u64::from(n),
            album_uid: n,
        }
    }

    const PNG_SIG: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

    /// A legacy title-keyed cover file, as the pre-identity store wrote it.
    fn legacy_cover(title: &str) -> PathBuf {
        let dir = covers_dir();
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join(format!("{}.png", album_title_stem(title)));
        fs::write(&p, PNG_SIG).unwrap();
        p
    }

    /// A legacy path-identity cover file (`albumid-<fnv>`), as the pre-uid store
    /// wrote it for `path_key`.
    fn legacy_albumid_cover(path_key: &str) -> PathBuf {
        let dir = covers_dir();
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join(format!("{}.png", albumid_stem(path_key)));
        fs::write(&p, PNG_SIG).unwrap();
        p
    }

    /// The stems of every file directly in the covers dir.
    fn stems_on_disk() -> Vec<String> {
        fs::read_dir(covers_dir())
            .unwrap()
            .flatten()
            .filter(|e| e.path().is_file())
            .filter_map(|e| {
                e.path()
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            })
            .collect()
    }

    #[test]
    fn a_uid_album_cover_uses_the_albumuid_stem() {
        let mut cs = CoverStore::load();
        let id = AlbumIdentity::Uid {
            source_uid: 0xdead_beef_0000_0001,
            album_uid: 7,
        };
        assert!(cs.set_album_cover(&id, &write_temp_png()));
        assert!(
            cs.album_cover_path(&id)
                .unwrap()
                .file_stem()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("albumuid-deadbeef00000001-00000007")
        );
    }

    /// Looking a cover up never lists the covers directory (it runs per card,
    /// per frame), and one adoption pass lists it at most once.
    #[test]
    fn cover_lookups_and_an_adoption_pass_do_not_rescan_the_directory() {
        let a = uid(1);
        let mut s = CoverStore::load();
        assert!(s.set_album_cover(&a, &write_temp_png()));
        assert!(s.set_artist_cover("Broke For Free", &write_temp_png()));
        for title in ["One", "Two", "Three"] {
            legacy_cover(title);
        }
        let mut s2 = CoverStore::load();
        let before = dir_listings();
        for _ in 0..100 {
            assert!(s2.album_cover_path(&a).is_some());
            assert!(s2.artist_cover_path("Broke For Free").is_some());
            assert!(s2.album_cover_path(&uid(99)).is_none());
        }
        assert_eq!(dir_listings(), before, "lookups never list the dir");
        let (one, two, three) = (uid(11), uid(12), uid(13));
        let out = s2.adopt_identity_covers(
            [(&one, "", "One"), (&two, "", "Two"), (&three, "", "Three")],
            true,
        );
        assert_eq!((out.adopted, out.retired), (3, 3));
        assert!(
            dir_listings() - before <= 1,
            "one adoption pass lists the dir at most once"
        );
        drop(s);
    }

    /// Re-keying moves an album's cover to its new identity, on disk too.
    #[test]
    fn rekeying_moves_an_album_cover_to_the_new_identity() {
        let (old, new) = (uid(1), uid(2));
        let mut s = CoverStore::load();
        assert!(s.set_album_cover(&old, &write_temp_png()));
        assert!(s.rekey_album_cover(&old, &new));
        assert!(s.album_cover_path(&old).is_none(), "gone from the old key");
        assert!(s.album_cover_path(&new).is_some(), "under the new key");
        let reloaded = CoverStore::load();
        assert!(reloaded.album_cover_path(&old).is_none());
        assert!(reloaded.album_cover_path(&new).is_some());
    }

    /// A cover already stored under the new identity is never overwritten; the
    /// moved album's own cover stays where it was (kept, not lost).
    #[test]
    fn rekeying_never_overwrites_an_existing_cover() {
        let (old, new) = (uid(1), uid(2));
        let mut s = CoverStore::load();
        assert!(s.set_album_cover(&old, &write_temp_png()));
        let theirs = write_temp_file("theirs.jpg", b"not-the-same-bytes");
        assert!(s.set_album_cover(&new, &theirs));
        assert!(!s.rekey_album_cover(&old, &new));
        let new_path = s.album_cover_path(&new).expect("the existing cover stays");
        assert_eq!(fs::read(new_path).unwrap(), fs::read(&theirs).unwrap());
        assert!(s.album_cover_path(&old).is_some(), "the old cover is kept");
        assert!(!s.copy_album_cover(&old, &new), "nor does a copy overwrite");
    }

    /// Copying gives the new identity the cover and keeps the original.
    #[test]
    fn copying_an_album_cover_keeps_the_original() {
        let (old, new) = (uid(1), uid(2));
        let mut s = CoverStore::load();
        assert!(s.set_album_cover(&old, &write_temp_png()));
        assert!(s.copy_album_cover(&old, &new));
        assert!(s.album_cover_path(&old).is_some());
        assert!(s.album_cover_path(&new).is_some());
        assert_ne!(s.album_cover_path(&old), s.album_cover_path(&new));
    }

    /// Nothing to carry (no cover, a title-only identity, or the same key) is
    /// a no-op.
    #[test]
    fn rekeying_without_a_cover_or_to_a_fallback_identity_does_nothing() {
        let (old, new) = (uid(1), uid(2));
        let mut s = CoverStore::load();
        assert!(!s.rekey_album_cover(&old, &new), "no cover to move");
        assert!(s.set_album_cover(&old, &write_temp_png()));
        let fallback = AlbumIdentity::new(soul_player_host::unlocated_album_identity_key("X"));
        assert!(!s.rekey_album_cover(&old, &fallback));
        assert!(!s.rekey_album_cover(&old, &old));
        assert!(s.album_cover_path(&old).is_some());
    }

    #[test]
    fn slug_normalizes_names() {
        assert_eq!(slug("Broke For Free"), "broke-for-free");
        assert_eq!(slug("  A!!!B  "), "a-b");
        assert_eq!(slug("AC/DC"), "ac-dc");
        assert_eq!(slug("!!!"), "");
    }

    #[test]
    fn set_album_cover_then_path_resolves_and_clear_removes_it() {
        let a = uid(1);
        let mut s = CoverStore::load();
        assert!(s.album_cover_path(&a).is_none(), "nothing set yet");

        let img = write_temp_png();
        assert!(s.set_album_cover(&a, &img), "a PNG applies");

        // Fresh load from disk also sees it (the stem was persisted as a file).
        let s2 = CoverStore::load();
        let path = s2
            .album_cover_path(&a)
            .expect("album cover path resolves after a reload");
        assert!(path.exists());
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("albumuid-")
        );

        s.clear_album_cover(&a);
        assert!(s.album_cover_path(&a).is_none(), "clear removes the cover");
        assert!(!path.exists(), "and deletes the file");
    }

    #[test]
    fn set_artist_cover_then_path_resolves_and_clear_removes_it() {
        let mut s = CoverStore::load();
        assert!(s.artist_cover_path("Broke For Free").is_none());

        assert!(s.set_artist_cover("Broke For Free", &write_temp_png()));
        let path = s
            .artist_cover_path("Broke For Free")
            .expect("artist cover path resolves");
        assert!(path.exists());
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("artist-")
        );

        s.clear_artist_cover("Broke For Free");
        assert!(s.artist_cover_path("Broke For Free").is_none());
        assert!(!path.exists());
    }

    #[test]
    fn rejects_non_image_and_leaves_no_cover() {
        let mut s = CoverStore::load();
        assert!(!s.set_album_cover(&uid(1), &write_temp_file("x.txt", b"nope")));
        assert!(s.album_cover_path(&uid(1)).is_none());
    }

    #[test]
    fn replacing_a_cover_removes_the_old_extension() {
        let mix = uid(1);
        let mut s = CoverStore::load();
        // First a .png, then replace with a .jpg: only the .jpg must remain
        // (the stem's old .png is removed), so exactly one file carries the stem.
        assert!(s.set_album_cover(&mix, &write_temp_png()));
        assert!(s.set_album_cover(&mix, &write_temp_file("source.jpg", b"\xff\xd8\xff\xe0jpg")));
        let path = s.album_cover_path(&mix).expect("cover still set");
        assert_eq!(path.extension().unwrap(), "jpg");
        let stem = album_identity_stem(&mix);
        let same_stem = fs::read_dir(covers_dir())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.path()
                    .file_stem()
                    .and_then(|st| st.to_str())
                    .is_some_and(|st| st == stem)
            })
            .count();
        assert_eq!(
            same_stem, 1,
            "the replaced .png is gone, only the .jpg remains"
        );
    }

    #[test]
    fn a_set_but_deleted_file_still_resolves_to_its_known_path() {
        // F5 (nav-instant): `cover_path` trusts the authoritative `known` map and does NO
        // per-call `is_file` stat (that stat ran per visible custom-covered tile per frame). A
        // file deleted OUT OF BAND (bypassing the store) therefore still resolves to its recorded
        // path; the stale decode fails on the media worker and the tile falls to its placeholder,
        // off the UI thread, rather than blocking a browse frame on a filesystem stat.
        let gone = uid(1);
        let mut s = CoverStore::load();
        assert!(s.set_album_cover(&gone, &write_temp_png()));
        let path = s.album_cover_path(&gone).unwrap();
        fs::remove_file(&path).unwrap(); // deleted out-of-band
        assert_eq!(
            s.album_cover_path(&gone),
            Some(path),
            "the known path is returned without a stat; the missing file is handled off-thread"
        );
    }

    #[test]
    fn fnv1a64_matches_the_reference_vectors() {
        assert_eq!(fnv1a64(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64("a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64("foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn two_editions_keep_separate_uid_covers() {
        let mut s = CoverStore::load();
        let (a, b) = (uid(1), uid(2));
        assert!(s.set_album_cover(&a, &write_temp_png()));
        let path = s.album_cover_path(&a).expect("set");
        assert!(
            s.album_cover_path(&b).is_none(),
            "a same-title edition keeps its own art"
        );
        assert!(
            path.file_stem()
                .unwrap()
                .to_string_lossy()
                .starts_with("albumuid-")
        );
        assert!(
            CoverStore::load().album_cover_path(&a).is_some(),
            "survives a reload"
        );
        s.clear_album_cover(&a);
        assert!(s.album_cover_path(&a).is_none());
        assert!(!path.exists());
    }

    /// An ephemeral source (`source_uid == 0`) mints no uids, so there a cover is
    /// stored under the pre-uid path-identity stem, keyed so two folders differ.
    #[test]
    fn an_ephemeral_album_cover_uses_the_path_identity_stem() {
        let mut s = CoverStore::load();
        let key = "\u{1f}d:/music/footprints\u{1f}Footprints of the Traveler";
        let a = id(key);
        let b = id("\u{1f}d:/music/footprints cn\u{1f}Footprints of the Traveler");
        assert!(s.set_album_cover(&a, &write_temp_png()));
        let path = s.album_cover_path(&a).expect("set");
        assert!(
            s.album_cover_path(&b).is_none(),
            "a same-title edition in another folder keeps its own art"
        );
        assert_eq!(
            path.file_stem().unwrap().to_string_lossy(),
            format!("albumid-{:016x}", fnv1a64(key))
        );
    }

    #[test]
    fn a_title_keyed_cover_is_adopted_by_every_album_of_that_title_then_retired() {
        let legacy = legacy_cover("Footprints of the Traveler");
        let mut s = CoverStore::load();
        assert!(s.has_legacy_album_covers());
        let (a, b, other) = (uid(1), uid(2), uid(3));
        let out = s.adopt_identity_covers(
            [
                (&a, "", "Footprints of the Traveler"),
                (&b, "", "Footprints of the Traveler"),
                (&other, "", "Other"),
            ],
            true,
        );
        assert_eq!(
            out,
            LegacyCoverAdoption {
                adopted: 2,
                retired: 1,
                kept: 0
            }
        );
        assert_eq!(fs::read(s.album_cover_path(&a).unwrap()).unwrap(), PNG_SIG);
        assert!(s.album_cover_path(&b).is_some());
        assert!(s.album_cover_path(&other).is_none());
        assert!(!legacy.exists(), "the title-keyed file is retired");
        assert!(
            covers_dir()
                .join(LEGACY_TITLE_BACKUP_DIR)
                .join(legacy.file_name().unwrap())
                .exists(),
            "kept as a backup, not deleted"
        );
        assert!(!s.has_legacy_album_covers());
        // Idempotent: a second pass and a reload change nothing.
        assert_eq!(
            s.adopt_identity_covers([(&a, "", "Footprints of the Traveler")], true),
            LegacyCoverAdoption::default()
        );
        let reloaded = CoverStore::load();
        assert!(!reloaded.has_legacy_album_covers());
        assert!(reloaded.album_cover_path(&a).is_some());
    }

    /// Two pre-v9 editions that share one path-identity cover (`albumid-<fnv>`, as
    /// a retag that split one album into two leaves behind) both adopt it to their
    /// uid stem; the file is kept while a source is offline, the ledger stops a
    /// cleared cover coming back, and it retires to `legacy-albumid/` once complete.
    #[test]
    fn adopt_albumid_to_albumuid_two_editions_shared_stem_offline_kept_ledger_idempotent() {
        let path_key = "\u{1f}d:/music/box\u{1f}Box";
        let legacy = legacy_albumid_cover(path_key);
        let (a, b) = (uid(1), uid(2));
        let mut s = CoverStore::load();
        assert!(
            s.has_legacy_album_covers(),
            "a pre-v9 albumid cover is legacy"
        );
        // Offline (a source still landing): both editions adopt, nothing retired.
        let out = s.adopt_identity_covers([(&a, path_key, "Box"), (&b, path_key, "Box")], false);
        assert_eq!(
            out,
            LegacyCoverAdoption {
                adopted: 2,
                retired: 0,
                kept: 1
            }
        );
        assert!(s.album_cover_path(&a).is_some() && s.album_cover_path(&b).is_some());
        assert!(legacy.exists(), "kept while a source is still offline");
        // Ledger: clearing an adopted edition does not re-copy it while the legacy
        // file still waits.
        s.clear_album_cover(&a);
        assert_eq!(
            CoverStore::load()
                .adopt_identity_covers([(&a, path_key, "Box"), (&b, path_key, "Box")], false)
                .adopted,
            0,
            "the ledger prevents re-adopting a cleared cover"
        );
        // Complete: the edition that still shows it keeps it, the legacy file
        // retires to legacy-albumid.
        let mut s = CoverStore::load();
        let out = s.adopt_identity_covers([(&a, path_key, "Box"), (&b, path_key, "Box")], true);
        assert_eq!(
            out,
            LegacyCoverAdoption {
                adopted: 0,
                retired: 1,
                kept: 0
            }
        );
        assert!(!legacy.exists());
        assert!(
            covers_dir()
                .join(LEGACY_ALBUMID_BACKUP_DIR)
                .join(legacy.file_name().unwrap())
                .exists(),
            "retired to legacy-albumid, kept as a backup"
        );
        assert!(s.album_cover_path(&b).is_some());
        // Idempotent: a reload and another pass change nothing.
        assert_eq!(
            CoverStore::load().adopt_identity_covers([(&b, path_key, "Box")], true),
            LegacyCoverAdoption::default()
        );
    }

    /// `index.tsv` lets a cover re-attach to the same album after an identity reset
    /// re-mints its `source_uid` (so it has a new album uid but the same path).
    #[test]
    fn index_tsv_reattaches_after_a_reset() {
        let path_key = "\u{1f}d:/music/x\u{1f}Album";
        let old = AlbumIdentity::Uid {
            source_uid: 0x1111_2222_3333_4444,
            album_uid: 7,
        };
        let mut s = CoverStore::load();
        s.note_album_identity(&old, path_key); // the app knows the album's path key
        assert!(s.set_album_cover(&old, &write_temp_png())); // writes cover + index line
        assert!(covers_dir().join(INDEX_FILE).exists(), "index.tsv written");

        // Identity reset: the same album returns under a fresh source_uid / uid.
        let mut s2 = CoverStore::load(); // reloads index.tsv
        let new = AlbumIdentity::Uid {
            source_uid: 0x9999_8888_7777_6666,
            album_uid: 3,
        };
        assert!(
            s2.album_cover_path(&new).is_none(),
            "the new uid has no cover of its own"
        );
        assert_eq!(
            s2.reattach_by_path([(&new, path_key)]),
            1,
            "the cover re-attaches by its stable path identity"
        );
        assert!(s2.album_cover_path(&new).is_some());
        // Idempotent: a second re-attach is a no-op.
        assert_eq!(s2.reattach_by_path([(&new, path_key)]), 0);
    }

    /// An ephemeral (path-identity) album's own `albumid-` cover must never be
    /// "adopted" to itself and retired by a pass that also carries a real uid
    /// album's legacy cover: only uid identities adopt a path-identity file.
    #[test]
    fn an_ephemeral_albums_own_cover_survives_a_mixed_adoption_pass() {
        let eph_key = "\u{1f}d:/music/eph\u{1f}Eph";
        let ephemeral = id(eph_key);
        let mut s = CoverStore::load();
        assert!(s.set_album_cover(&ephemeral, &write_temp_png()));
        let eph_path = s.album_cover_path(&ephemeral).expect("ephemeral cover set");
        // A real uid album with a title-keyed legacy cover to adopt in the same pass.
        let uid_a = uid(1);
        let legacy = legacy_cover("Other");
        let mut s = CoverStore::load(); // reload so `known` sees the legacy file
        let out = s.adopt_identity_covers(
            [(&ephemeral, eph_key, "Eph"), (&uid_a, "otherkey", "Other")],
            true,
        );
        // The uid album adopts the title cover; the ephemeral's own file is kept.
        assert_eq!((out.adopted, out.retired), (1, 1));
        assert!(
            s.album_cover_path(&ephemeral).is_some(),
            "the ephemeral album's own cover is not retired away"
        );
        assert!(eph_path.exists(), "its file stays on disk");
        assert!(
            s.album_cover_path(&uid_a).is_some(),
            "the uid album adopted"
        );
        assert!(!legacy.exists(), "the uid album's title cover retired");
    }

    /// A malformed `index.tsv` line (no tab) is tolerated: `load_index` drops it and
    /// the valid lines still drive a re-attach.
    #[test]
    fn index_tsv_tolerates_a_malformed_line() {
        use std::io::Write as _;
        let path_key = "\u{1f}d:/music/y\u{1f}Y";
        let old = AlbumIdentity::Uid {
            source_uid: 0x2222_3333_4444_5555,
            album_uid: 9,
        };
        let mut s = CoverStore::load();
        s.note_album_identity(&old, path_key);
        assert!(s.set_album_cover(&old, &write_temp_png()));
        // Corrupt the index with a tab-less fragment (a torn write), keeping the
        // valid line.
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(covers_dir().join(INDEX_FILE))
            .unwrap();
        f.write_all(b"garbage-no-tab\n").unwrap();
        drop(f);

        let mut s2 = CoverStore::load();
        let new = AlbumIdentity::Uid {
            source_uid: 0x6666_7777_8888_9999,
            album_uid: 4,
        };
        assert_eq!(
            s2.reattach_by_path([(&new, path_key)]),
            1,
            "the malformed line is skipped, the valid one still re-attaches"
        );
    }

    #[test]
    fn a_title_keyed_cover_with_no_current_album_waits_for_one() {
        let legacy = legacy_cover("Not Yet Scanned");
        let mut s = CoverStore::load();
        let out = s.adopt_identity_covers([(&uid(1), "", "Something Else")], true);
        assert_eq!(
            out,
            LegacyCoverAdoption {
                adopted: 0,
                retired: 0,
                kept: 1
            }
        );
        assert!(legacy.exists());
        assert!(s.has_legacy_album_covers());
    }

    #[test]
    fn a_failed_adoption_keeps_the_title_keyed_cover_until_a_retry_succeeds() {
        let legacy = legacy_cover("Box");
        let (a, b) = (uid(1), uid(2));
        // Block b's destination: a directory where its cover file would go.
        let blocker = covers_dir().join(format!("{}.png", album_identity_stem(&b)));
        fs::create_dir_all(&blocker).unwrap();
        let mut s = CoverStore::load();
        let out = s.adopt_identity_covers([(&a, "", "Box"), (&b, "", "Box")], true);
        assert_eq!(
            out,
            LegacyCoverAdoption {
                adopted: 1,
                retired: 0,
                kept: 1
            }
        );
        assert!(legacy.exists(), "not retired while an adoption failed");
        fs::remove_dir(&blocker).unwrap();
        let out = s.adopt_identity_covers([(&a, "", "Box"), (&b, "", "Box")], true);
        assert_eq!(
            out,
            LegacyCoverAdoption {
                adopted: 1,
                retired: 1,
                kept: 0
            },
            "a is not re-copied"
        );
        assert!(!legacy.exists());
        assert!(s.album_cover_path(&b).is_some());
    }

    #[test]
    fn a_uid_cover_is_never_overwritten_by_a_legacy_one() {
        let a = uid(1);
        let mut s = CoverStore::load();
        assert!(s.set_album_cover(&a, &write_temp_file("mine.jpg", b"\xff\xd8\xff\xe0jpg")));
        legacy_cover("Box");
        let mut s = CoverStore::load();
        let out = s.adopt_identity_covers([(&a, "", "Box")], true);
        assert_eq!(
            out,
            LegacyCoverAdoption {
                adopted: 0,
                retired: 1,
                kept: 0
            }
        );
        assert_eq!(s.album_cover_path(&a).unwrap().extension().unwrap(), "jpg");
    }

    /// A title-only (fallback) identity cannot tell same-title albums apart, so
    /// adopting into it would leak the cover to every edition: it counts as a
    /// failed copy, writes nothing for it, and keeps the legacy file.
    #[test]
    fn a_fallback_identity_never_adopts_and_keeps_the_legacy_file() {
        let legacy = legacy_cover("Box");
        let located = uid(1);
        let fallback = id(&soul_player_host::unlocated_album_identity_key("Box"));
        assert!(!fallback.is_located() && located.is_located());
        let mut s = CoverStore::load();
        let out = s.adopt_identity_covers([(&located, "", "Box"), (&fallback, "", "Box")], true);
        assert_eq!(
            out,
            LegacyCoverAdoption {
                adopted: 1,
                retired: 0,
                kept: 1
            }
        );
        assert!(legacy.exists(), "kept for a later, fully located library");
        assert!(s.album_cover_path(&fallback).is_none());
        assert!(
            !stems_on_disk().contains(&album_identity_stem(&fallback)),
            "no file is written under the fallback identity"
        );
    }

    /// Nothing can be saved under a title-only identity either.
    #[test]
    fn a_cover_cannot_be_set_for_a_fallback_identity() {
        let fallback = id(&soul_player_host::unlocated_album_identity_key("Box"));
        let mut s = CoverStore::load();
        assert!(!s.set_album_cover(&fallback, &write_temp_png()));
        assert!(s.album_cover_path(&fallback).is_none());
    }

    /// While a source is still missing (offline, disabled, reconnecting), the
    /// copies happen but the legacy file stays: an album that only that source
    /// carries must still be able to adopt it once it lands.
    #[test]
    fn retirement_waits_until_the_source_set_is_complete() {
        let legacy = legacy_cover("Box");
        let (local, remote) = (uid(1), uid(2));
        let mut s = CoverStore::load();
        let out = s.adopt_identity_covers([(&local, "", "Box")], false);
        assert_eq!(
            out,
            LegacyCoverAdoption {
                adopted: 1,
                retired: 0,
                kept: 1
            }
        );
        assert!(legacy.exists());
        assert!(s.album_cover_path(&local).is_some());
        let out = s.adopt_identity_covers([(&local, "", "Box"), (&remote, "", "Box")], true);
        assert_eq!(
            out,
            LegacyCoverAdoption {
                adopted: 1,
                retired: 1,
                kept: 0
            }
        );
        assert!(s.album_cover_path(&remote).is_some());
        assert!(!legacy.exists());
    }

    /// Clearing an adopted cover sticks: while the legacy file is still pending
    /// retirement, later passes (and a restart) do not copy it back.
    #[test]
    fn a_cleared_adopted_cover_is_not_readopted_while_the_legacy_file_is_pending() {
        legacy_cover("Box");
        let a = uid(1);
        let mut s = CoverStore::load();
        assert_eq!(s.adopt_identity_covers([(&a, "", "Box")], false).adopted, 1);
        s.clear_album_cover(&a);
        assert_eq!(s.adopt_identity_covers([(&a, "", "Box")], false).adopted, 0);
        let mut reloaded = CoverStore::load();
        assert_eq!(
            reloaded.adopt_identity_covers([(&a, "", "Box")], true),
            LegacyCoverAdoption {
                adopted: 0,
                retired: 1,
                kept: 0
            }
        );
        assert!(reloaded.album_cover_path(&a).is_none());
    }

    /// Two titles that slugify to one legacy stem both showed that cover, so
    /// both adopt it.
    #[test]
    fn two_titles_with_one_slug_both_adopt() {
        legacy_cover("AC/DC");
        let (a, b) = (uid(1), uid(2));
        let mut s = CoverStore::load();
        let out = s.adopt_identity_covers([(&a, "", "AC/DC"), (&b, "", "AC DC")], true);
        assert_eq!(
            out,
            LegacyCoverAdoption {
                adopted: 2,
                retired: 1,
                kept: 0
            }
        );
        assert!(s.album_cover_path(&a).is_some() && s.album_cover_path(&b).is_some());
    }

    /// Retiring never overwrites an earlier backup of the same name.
    #[test]
    fn retiring_never_clobbers_an_earlier_backup() {
        let legacy = legacy_cover("Box");
        let backup = covers_dir().join(LEGACY_TITLE_BACKUP_DIR);
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join("album-box.png"), b"older").unwrap();
        let mut s = CoverStore::load();
        let out = s.adopt_identity_covers([(&uid(1), "", "Box")], true);
        assert_eq!(out.retired, 1);
        assert!(!legacy.exists());
        assert_eq!(fs::read(backup.join("album-box.png")).unwrap(), b"older");
        assert_eq!(fs::read(backup.join("album-box (2).png")).unwrap(), PNG_SIG);
    }

    /// Copies go through a `.partial` temp file renamed into place, so a crash
    /// mid-copy never leaves a truncated file under a cover stem; a leftover
    /// partial is discarded on load and is never a cover.
    #[test]
    fn a_leftover_partial_copy_is_discarded_and_never_a_cover() {
        let a = uid(1);
        let dir = covers_dir();
        fs::create_dir_all(&dir).unwrap();
        let partial = dir.join(format!("{}.png.partial", album_identity_stem(&a)));
        fs::write(&partial, &PNG_SIG[..3]).unwrap();
        let s = CoverStore::load();
        assert!(s.album_cover_path(&a).is_none());
        assert!(!partial.exists(), "the crash leftover is cleaned up");
        legacy_cover("Box");
        let mut s = CoverStore::load();
        s.adopt_identity_covers([(&a, "", "Box")], true);
        assert!(
            fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .all(|e| e.path().extension().is_none_or(|x| x != "partial")),
            "no temp file is left behind"
        );
    }

    /// A replacement whose copy fails leaves the previous cover in place: the
    /// new image is copied first, and only then are the old files removed.
    #[test]
    fn a_failed_replacement_keeps_the_previous_cover() {
        let a = uid(1);
        let mut s = CoverStore::load();
        assert!(s.set_album_cover(&a, &write_temp_png()));
        let old = s.album_cover_path(&a).unwrap();
        // Force the copy to fail: a directory where the in-flight copy goes.
        let blocker = covers_dir().join(format!("{}.jpg.{PARTIAL_EXT}", album_identity_stem(&a)));
        fs::create_dir_all(&blocker).unwrap();
        assert!(!s.set_album_cover(&a, &write_temp_file("new.jpg", b"\xff\xd8\xff\xe0jpg")));
        assert!(
            old.exists(),
            "the previous cover survives a failed replacement"
        );
        assert_eq!(s.album_cover_path(&a), Some(old));
    }

    /// A ledger whose last line was torn (no trailing newline) does not swallow
    /// the next batch: the append starts on a fresh line.
    #[test]
    fn a_torn_ledger_line_does_not_corrupt_the_next_append() {
        legacy_cover("Box");
        let backup = covers_dir().join(LEGACY_TITLE_BACKUP_DIR);
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join(ADOPTION_LEDGER), "album-bo").unwrap();
        let a = uid(1);
        let mut s = CoverStore::load();
        assert_eq!(s.adopt_identity_covers([(&a, "", "Box")], false).adopted, 1);
        s.clear_album_cover(&a);
        assert_eq!(
            CoverStore::load()
                .adopt_identity_covers([(&a, "", "Box")], false)
                .adopted,
            0,
            "the adoption was recorded on its own line"
        );
    }
}
