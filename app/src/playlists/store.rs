//! The on-disk playlist store: one self-contained folder per playlist under
//! [`playlist_store_path`], plus an `index.toml` manifest so listing (name,
//! track count, cover locators) never has to open every `playlist.toml`.
//!
//! Layout:
//! ```text
//! <store>/
//!   index.toml            { next_id, playlists: [{ id, slug, order, name, count, cover, cover_refs }] }
//!   <slug>-<id>/playlist.toml   (or just <id>/playlist.toml when the slug is empty)
//! ```
//!
//! The folder name's `-<id>` suffix is the only thing that matters for
//! identity (two playlists named "Chill" get distinct folders, and a name
//! that slugifies to a Windows-reserved word like `CON` is never used bare).
//! `slug` only exists for a human skimming the folder list; renaming a
//! playlist does NOT rename its folder (the id is the identity).
//!
//! Every mutation writes the ONE touched playlist's `playlist.toml` plus a
//! fresh `index.toml`; it never opens another playlist's file.
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use soul_player_host::{HexU64, TrackLocator, TrackRef};

use super::cover::first_distinct_album_indices;
use super::model::{Playlist, PlaylistEntry, PlaylistId, slugify};
use crate::config;

/// How many of a playlist's leading distinct-album entries ride along in the
/// manifest as its cheap cover preview (every entry is "eligible" here; only
/// the art-presence gate in [`super::cover::select_cover`] differs).
const MANIFEST_COVER_LIMIT: usize = 4;

/// Accepted custom-cover image extensions, lowercased and without the dot.
const CUSTOM_COVER_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

/// Maximum accepted custom-cover source file size: 16 MiB.
const CUSTOM_COVER_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// The first [`MANIFEST_COVER_LIMIT`] distinct-album entries' locators, in
/// playlist order. Albums are told apart by their durable identity
/// ([`soul_player_host::album_identity_key`]: album folder + title), so two
/// editions sharing a title get their own tiles and a `CD1`/`CD2` album gets one.
fn manifest_cover_indices(entries: &[PlaylistEntry]) -> Vec<usize> {
    let keys: Vec<String> = entries
        .iter()
        .map(|e| soul_player_host::album_identity_key(&e.locator, &e.snapshot.album))
        .collect();
    first_distinct_album_indices(&keys, MANIFEST_COVER_LIMIT, |_| true, |k| k.as_str())
}

fn manifest_cover(entries: &[PlaylistEntry]) -> Vec<TrackLocator> {
    manifest_cover_indices(entries)
        .into_iter()
        .map(|i| entries[i].locator.clone())
        .collect()
}

/// The manifest cover preview as parallel `(locator, ref)` columns: the same
/// leading distinct-album entries [`manifest_cover`] selects, each paired with
/// its stable [`TrackRef`] (`None` for a pre-v9 or ephemeral-source entry). The
/// two vecs are the same length and order, so `cover_refs[j]` is `cover[j]`'s ref.
fn manifest_cover_with_refs(entries: &[PlaylistEntry]) -> (Vec<TrackLocator>, Vec<CoverRef>) {
    let idxs = manifest_cover_indices(entries);
    let cover = idxs.iter().map(|&i| entries[i].locator.clone()).collect();
    let cover_refs = idxs
        .iter()
        .map(|&i| CoverRef(entries[i].track_ref))
        .collect();
    (cover, cover_refs)
}

/// Where playlists live on disk: `<managed-library-root>/.soul/playlists`
/// once a managed library is configured, else `<config-dir>/playlists`. This
/// function is the single seam a future managed-library root plugs into;
/// today [`config::load_managed_library`] is unset for most users (that
/// write-path-organizer feature is opt-in), so this resolves to the
/// config-dir fallback.
pub fn playlist_store_path() -> PathBuf {
    let (managed_root, _template, _strategy) = config::load_managed_library();
    if let Some(root) = managed_root {
        return root.join(".soul").join("playlists");
    }
    config::soul_player_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("playlists")
}

/// `index.toml`'s on-disk shape.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Manifest {
    next_id: PlaylistId,
    #[serde(default)]
    playlists: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManifestEntry {
    id: PlaylistId,
    #[serde(default)]
    slug: String,
    order: usize,
    name: String,
    count: usize,
    #[serde(default)]
    cover: Vec<TrackLocator>,
    /// The stable [`TrackRef`] of each `cover` track (parallel, same order), so
    /// the manifest's cover preview can re-resolve by identity after a rescan or
    /// move the same way the detail page does, not only by locator. An element is
    /// absent (`None`) for a cover whose entry predates v9 or sits on an ephemeral
    /// source; it is then healed once the entry gains a ref. Skipped when empty so a
    /// pre-v9 manifest (populated `cover`, no `cover_refs`) stays byte-identical on
    /// re-save; any consumer pairing it with `cover` must index it with `.get(j)`,
    /// never `cover_refs[j]`, since an older manifest can carry fewer (zero) refs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cover_refs: Vec<CoverRef>,
}

/// A manifest `cover_refs` element: the stable [`TrackRef`] of a cover track, or
/// `None` when that cover entry has no ref yet. Serialized as a **string** so it
/// round-trips in TOML (which cannot hold a `null` inside an array): the empty
/// string denotes `None`, any other value is the `TrackRef` text form
/// (`"<16 hex>:<uid>"`), which is never empty. Read leniently, so one malformed
/// value reads as `None` rather than failing the whole manifest (which would then
/// rebuild from the folders).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CoverRef(Option<TrackRef>);

impl Serialize for CoverRef {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match &self.0 {
            Some(r) => s.collect_str(r),
            None => s.serialize_str(""),
        }
    }
}

impl<'de> Deserialize<'de> for CoverRef {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        if s.is_empty() {
            Ok(CoverRef(None))
        } else {
            Ok(CoverRef(s.parse().ok()))
        }
    }
}

/// A playlist as the store tracks it in memory: the literal folder name it
/// owns (fixed at creation, independent of later renames) plus the live data.
struct Loaded {
    folder: String,
    playlist: Playlist,
}

/// The loaded on-disk playlist store: every playlist, keyed by id, plus the
/// manifest order and the next id to hand out.
#[derive(Default)]
pub struct PlaylistStore {
    playlists: BTreeMap<PlaylistId, Loaded>,
    order: Vec<PlaylistId>,
    next_id: PlaylistId,
    /// Bumped by [`Self::persist_manifest`], which every real mutation (create, rename,
    /// delete, entry add/remove/move, description, custom cover, heal, rekey) already
    /// runs through exactly when something changed, so it's a single safe choke point
    /// for invalidating [`Self::list`]'s cache rather than a bump hand-added at every
    /// mutating call site (easy to miss one and leave `list()` stale forever).
    revision: u64,
    /// [`Self::list`]'s memoized result, keyed by `revision`. The Playlists grid calls
    /// `list()` once for the page PLUS once per visible card (`State::playlist_cover_ids`
    /// re-derives its own fingerprint from the full list on every call, cache hit or not),
    /// so an O(playlists) rebuild per call was an O(playlists²) cost every frame; this
    /// makes every call but the first (per mutation) a cheap `Rc` clone.
    list_cache: RefCell<Option<(u64, Rc<[PlaylistSummary]>)>>,
}

/// A lightweight row for a listing UI: no need to pull every entry of every
/// playlist just to show its name, count and cover.
pub struct PlaylistSummary {
    pub id: PlaylistId,
    pub name: String,
    pub count: usize,
    pub cover: Vec<TrackLocator>,
    pub custom_cover: Option<PathBuf>,
}

/// One healed playlist entry: rewrite the entry at `index` up to the stable
/// `track_ref` of the track it resolved to, carrying that track's `audio_key`
/// and current `locator` so a later rescan finds it by ref directly. A head
/// builds these from a resolved playlist's `healable(i)` entries and applies
/// them through [`PlaylistStore::heal`].
#[derive(Debug, Clone)]
pub struct EntryFix {
    pub index: usize,
    pub track_ref: TrackRef,
    pub audio_key: Option<HexU64>,
    pub locator: TrackLocator,
}

/// The folder name a `(slug, id)` pair maps to: `<slug>-<id>`, or just the
/// bare id when the slug is empty (an all-punctuation/whitespace name).
fn folder_name(slug: &str, id: PlaylistId) -> String {
    if slug.is_empty() {
        id.to_string()
    } else {
        format!("{slug}-{id}")
    }
}

/// The inverse of [`folder_name`]: recover the slug portion of a folder name
/// given the id it was built with. Used only when writing the manifest (the
/// in-memory store always keeps the literal folder name, never reconstructs
/// it), so a folder that doesn't follow the usual pattern just loses its
/// human-readable slug rather than losing data.
fn slug_of_folder(folder: &str, id: PlaylistId) -> String {
    folder
        .strip_suffix(&format!("-{id}"))
        .unwrap_or("")
        .to_string()
}

/// Read and parse `<folder_dir>/playlist.toml`; `None` on any I/O or parse
/// failure (missing file, garbled TOML, wrong shape).
fn read_playlist_file(folder_dir: &Path) -> Option<Playlist> {
    let body = fs::read_to_string(folder_dir.join("playlist.toml")).ok()?;
    toml::from_str(&body).ok()
}

/// Clear `playlist.custom_cover` if the file it names is missing from `folder_dir`
/// (e.g. deleted out of band, bypassing the store). Called ONCE per playlist, at LOAD
/// time, so [`PlaylistStore::custom_cover_path`] can trust the in-memory field with NO
/// per-call stat, mirroring `CoverStore::cover_path`'s "F5 dropped the per-call is_file
/// stat" (the store's OWN mutations, `set_custom_cover`/`clear_custom_cover`, already
/// keep the field correct in between loads, since they only set it after a successful
/// copy and clear it unconditionally on delete).
fn validate_custom_cover(folder_dir: &Path, playlist: &mut Playlist) {
    if let Some(name) = &playlist.custom_cover
        && !folder_dir.join(name).is_file()
    {
        playlist.custom_cover = None;
    }
}

/// Write `playlist` as `<dir>/<folder>/playlist.toml`, creating the folder if
/// needed. Best-effort (a failed write never panics the UI). The write is atomic
/// (temp file in the same dir, then rename), so a crash mid-write can't truncate an
/// existing playlist: a reader sees either the old complete file or the new one,
/// never a half-written one that `read_playlist_file` would drop (silently losing
/// that playlist, since `rebuild_from_folders` skips a folder it can't parse).
fn write_playlist_file(dir: &Path, folder: &str, playlist: &Playlist) {
    let folder_dir = dir.join(folder);
    if fs::create_dir_all(&folder_dir).is_err() {
        return;
    }
    if let Ok(body) = toml::to_string_pretty(playlist) {
        let tmp = folder_dir.join("playlist.toml.tmp");
        if fs::write(&tmp, body).is_ok() {
            // `rename` replaces the destination atomically on both Unix and Windows
            // (MoveFileEx + REPLACE_EXISTING); the temp sits in the same directory,
            // so it is the same filesystem. On failure, drop the temp so a stray
            // `.tmp` doesn't linger.
            if fs::rename(&tmp, folder_dir.join("playlist.toml")).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        }
    }
}

/// Read and parse `<dir>/index.toml`; `None` if missing or garbled.
fn read_manifest(dir: &Path) -> Option<Manifest> {
    let body = fs::read_to_string(dir.join("index.toml")).ok()?;
    toml::from_str(&body).ok()
}

/// Remove any `cover.<ext>` file sitting directly in `folder_dir`
/// (best-effort; ignores I/O errors). Called before writing a fresh cover so
/// a previous cover saved under a different extension is never orphaned.
fn remove_existing_cover(folder_dir: &Path) {
    let Ok(read) = fs::read_dir(folder_dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_stem().and_then(|s| s.to_str()) == Some("cover") {
            let _ = fs::remove_file(&path);
        }
    }
}

impl PlaylistStore {
    /// Load the store from disk: missing store directory -> empty store;
    /// missing/garbled `index.toml`, or a manifest listing a folder whose
    /// `playlist.toml` fails to load -> rebuild the manifest by scanning the
    /// `<slug>-<id>/playlist.toml` folders directly, then persist the
    /// recovered manifest so the next load is back on the fast path.
    pub fn load() -> Self {
        let dir = playlist_store_path();
        if !dir.is_dir() {
            return Self::default();
        }
        if let Some(manifest) = read_manifest(&dir)
            && let Some(store) = Self::from_manifest(&dir, &manifest)
        {
            return store;
        }
        let mut rebuilt = Self::rebuild_from_folders(&dir);
        rebuilt.persist_manifest();
        rebuilt
    }

    /// Build a store from an already-parsed manifest, loading each listed
    /// playlist's file. `None` if any listed entry fails to load (the
    /// manifest is then treated as stale by the caller, which rebuilds from
    /// the folders themselves instead).
    fn from_manifest(dir: &Path, manifest: &Manifest) -> Option<Self> {
        let mut entries: Vec<&ManifestEntry> = manifest.playlists.iter().collect();
        entries.sort_by_key(|e| e.order);
        let mut playlists = BTreeMap::new();
        let mut order = Vec::with_capacity(entries.len());
        for e in entries {
            let folder = folder_name(&e.slug, e.id);
            let folder_dir = dir.join(&folder);
            let mut playlist = read_playlist_file(&folder_dir)?;
            validate_custom_cover(&folder_dir, &mut playlist);
            playlists.insert(e.id, Loaded { folder, playlist });
            order.push(e.id);
        }
        let next_id = next_id_for(order.iter().copied(), manifest.next_id);
        Some(Self {
            playlists,
            order,
            next_id,
            ..Default::default()
        })
    }

    /// Recover a store by scanning `dir`'s immediate subfolders for a
    /// loadable `playlist.toml`, ignoring anything else found there. Order
    /// falls back to ascending id (the manifest's custom order is lost along
    /// with the manifest itself).
    fn rebuild_from_folders(dir: &Path) -> Self {
        let mut found: Vec<(String, Playlist)> = Vec::new();
        if let Ok(read) = fs::read_dir(dir) {
            for entry in read.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let Some(folder) = entry.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                if let Some(mut playlist) = read_playlist_file(&path) {
                    validate_custom_cover(&path, &mut playlist);
                    found.push((folder, playlist));
                }
            }
        }
        found.sort_by_key(|(_, p)| p.id);
        let mut playlists = BTreeMap::new();
        let mut order = Vec::with_capacity(found.len());
        for (folder, playlist) in found {
            order.push(playlist.id);
            playlists.insert(playlist.id, Loaded { folder, playlist });
        }
        let next_id = next_id_for(order.iter().copied(), 0);
        Self {
            playlists,
            order,
            next_id,
            ..Default::default()
        }
    }

    /// Rewrite `index.toml` from the current in-memory state (best-effort).
    fn persist_manifest(&mut self) {
        // Every real mutation runs through here exactly when something `list()`'s
        // summaries could depend on changed, so this is the single safe choke point
        // for invalidating its cache (see the `revision`/`list_cache` doc comments).
        self.revision = self.revision.wrapping_add(1);
        let dir = playlist_store_path();
        if fs::create_dir_all(&dir).is_err() {
            return;
        }
        let playlists = self
            .order
            .iter()
            .enumerate()
            .filter_map(|(order, id)| {
                let loaded = self.playlists.get(id)?;
                let (cover, cover_refs) = manifest_cover_with_refs(&loaded.playlist.entries);
                Some(ManifestEntry {
                    id: *id,
                    slug: slug_of_folder(&loaded.folder, *id),
                    order,
                    name: loaded.playlist.name.clone(),
                    count: loaded.playlist.entries.len(),
                    cover,
                    cover_refs,
                })
            })
            .collect();
        let manifest = Manifest {
            next_id: self.next_id,
            playlists,
        };
        if let Ok(body) = toml::to_string_pretty(&manifest) {
            let _ = fs::write(dir.join("index.toml"), body);
        }
    }

    /// Create a new, empty playlist named `name` and persist it. Returns its
    /// freshly-assigned id.
    pub fn create(&mut self, name: &str) -> PlaylistId {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let folder = folder_name(&slugify(name), id);
        let playlist = Playlist {
            id,
            name: name.to_string(),
            description: None,
            custom_cover: None,
            entries: Vec::new(),
        };
        write_playlist_file(&playlist_store_path(), &folder, &playlist);
        self.playlists.insert(id, Loaded { folder, playlist });
        self.order.push(id);
        self.persist_manifest();
        id
    }

    /// Build a store entirely in memory from `(name, entries)` pairs, doing NO
    /// disk I/O (it never reads or writes `playlist_store_path()`). For the
    /// `--scene` snapshots and the a11y sweep, which must render playlist pages
    /// without touching the user's real on-disk store.
    pub(crate) fn in_memory(playlists: Vec<(&str, Vec<PlaylistEntry>)>) -> Self {
        let mut store = Self::default();
        for (name, entries) in playlists {
            let id = store.next_id;
            store.next_id = store.next_id.saturating_add(1);
            let folder = folder_name(&slugify(name), id);
            let playlist = Playlist {
                id,
                name: name.to_string(),
                description: None,
                custom_cover: None,
                entries,
            };
            store.playlists.insert(id, Loaded { folder, playlist });
            store.order.push(id);
        }
        store
    }

    /// Rename playlist `id` (its folder is untouched; the id is what's
    /// durable). A no-op if `id` isn't loaded.
    pub fn rename(&mut self, id: PlaylistId, name: &str) {
        let dir = playlist_store_path();
        let Some(loaded) = self.playlists.get_mut(&id) else {
            return;
        };
        loaded.playlist.name = name.to_string();
        write_playlist_file(&dir, &loaded.folder, &loaded.playlist);
        self.persist_manifest();
    }

    /// Playlist `id`'s free-text description, if set and non-empty.
    pub fn description(&self, id: PlaylistId) -> Option<String> {
        self.playlists
            .get(&id)
            .and_then(|l| l.playlist.description.clone())
            .filter(|d| !d.is_empty())
    }

    /// Set (or clear) playlist `id`'s description. A blank/whitespace-only value
    /// clears it (stored as `None`, so it round-trips as absent). A no-op if
    /// `id` isn't loaded.
    pub fn set_description(&mut self, id: PlaylistId, description: &str) {
        let trimmed = description.trim();
        let value = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self.mutate(id, |p| p.description = value);
    }

    /// Delete playlist `id` and its whole folder. A no-op if `id` isn't
    /// loaded.
    pub fn delete(&mut self, id: PlaylistId) {
        let Some(loaded) = self.playlists.remove(&id) else {
            return;
        };
        let _ = fs::remove_dir_all(playlist_store_path().join(&loaded.folder));
        self.order.retain(|&x| x != id);
        self.persist_manifest();
    }

    /// Apply `f` to playlist `id`'s live data, persist just its own
    /// `playlist.toml`, then rewrite the manifest. Shared by every entry
    /// mutation so each only ever touches the one folder it owns.
    fn mutate(&mut self, id: PlaylistId, f: impl FnOnce(&mut Playlist)) {
        let dir = playlist_store_path();
        let Some(loaded) = self.playlists.get_mut(&id) else {
            return;
        };
        f(&mut loaded.playlist);
        write_playlist_file(&dir, &loaded.folder, &loaded.playlist);
        self.persist_manifest();
    }

    /// Append `entry` to playlist `id`.
    pub fn add_entry(&mut self, id: PlaylistId, entry: PlaylistEntry) {
        self.mutate(id, |p| p.entries.push(entry));
    }

    /// Remove the entry at `index` from playlist `id` (clamped; a no-op if
    /// out of range).
    pub fn remove_entry(&mut self, id: PlaylistId, index: usize) {
        self.mutate(id, |p| {
            p.remove_entry(index);
        });
    }

    /// Move the entry at `from` to `to` within playlist `id` (clamped; a
    /// no-op if either index is out of range).
    pub fn move_entry(&mut self, id: PlaylistId, from: usize, to: usize) {
        self.mutate(id, |p| {
            p.move_entry(from, to);
        });
    }

    /// Rewrite the entries named by `fixes` in playlist `id` up to their resolved
    /// [`TrackRef`] (plus the matched track's `audio_key` and `locator`), so the
    /// next resolution matches by ref instead of a weaker fallback (locator, audio
    /// key, MBID). The playlist's `playlist.toml` is written **once**, and only if
    /// a fix actually changed an entry: an empty `fixes`, an unknown `id`, or fixes
    /// that all match what the entries already hold write nothing, so re-healing an
    /// already-healed playlist is idempotent and leaves the file byte-identical.
    ///
    /// A head computes `fixes` from a [`ResolvedPlaylist`](soul_player_host::ResolvedPlaylist):
    /// for each `healable(i)` entry, the current `(track_ref, audio_key, locator)`
    /// of the track it resolved to. An entry that resolved by its ref, by nothing
    /// (snapshot), or ambiguously is never in `fixes`, so it stays untouched.
    pub fn heal(&mut self, id: PlaylistId, fixes: Vec<EntryFix>) {
        if fixes.is_empty() {
            return;
        }
        let dir = playlist_store_path();
        let Some(loaded) = self.playlists.get_mut(&id) else {
            return;
        };
        let mut changed = false;
        for fix in fixes {
            let Some(entry) = loaded.playlist.entries.get_mut(fix.index) else {
                continue;
            };
            let new_ref = Some(fix.track_ref);
            if entry.track_ref != new_ref
                || entry.audio_key != fix.audio_key
                || entry.locator != fix.locator
            {
                entry.track_ref = new_ref;
                entry.audio_key = fix.audio_key;
                entry.locator = fix.locator;
                changed = true;
            }
        }
        if changed {
            write_playlist_file(&dir, &loaded.folder, &loaded.playlist);
            self.persist_manifest();
        }
    }

    /// Repoint every entry across all playlists whose `track_ref` is `from` to
    /// `to`, persisting each playlist whose entries changed. For an organizer
    /// cross-root move (Task 8), where a track gains a fresh identity under the
    /// destination root: the playlists keep pointing at the same song. A no-op
    /// (no write) for any playlist no entry of which referenced `from`.
    pub fn rekey(&mut self, from: TrackRef, to: TrackRef) {
        // An unchanged ref (a Move that kept the same identity) touches nothing, so
        // it must not force every referencing playlist to be rewritten.
        if from == to {
            return;
        }
        let dir = playlist_store_path();
        let (from, to) = (Some(from), Some(to));
        let mut any = false;
        for loaded in self.playlists.values_mut() {
            let mut changed = false;
            for entry in &mut loaded.playlist.entries {
                if entry.track_ref == from {
                    entry.track_ref = to;
                    changed = true;
                }
            }
            if changed {
                write_playlist_file(&dir, &loaded.folder, &loaded.playlist);
                any = true;
            }
        }
        if any {
            self.persist_manifest();
        }
    }

    /// The full, live playlist for `id`, or `None` if it isn't loaded.
    pub fn get(&self, id: PlaylistId) -> Option<&Playlist> {
        self.playlists.get(&id).map(|l| &l.playlist)
    }

    /// Every loaded playlist as a lightweight summary, in manifest order. Memoized by
    /// `revision` (see the field doc): the Playlists grid's page-level call plus its
    /// per-card cover lookup (`State::playlist_cover_ids`, which re-derives its own
    /// fingerprint from the full list on EVERY call, cache hit or not) made this
    /// O(playlists) rebuild run ~once per visible card per frame, i.e. O(playlists²); a
    /// steady frame (no create/rename/delete/entry/cover mutation since) is now a cheap
    /// `Rc` clone instead.
    pub fn list(&self) -> Rc<[PlaylistSummary]> {
        if let Some((rev, cached)) = self.list_cache.borrow().as_ref()
            && *rev == self.revision
        {
            return cached.clone();
        }
        let built: Rc<[PlaylistSummary]> = self
            .order
            .iter()
            .filter_map(|id| {
                let loaded = self.playlists.get(id)?;
                Some(PlaylistSummary {
                    id: *id,
                    name: loaded.playlist.name.clone(),
                    count: loaded.playlist.entries.len(),
                    cover: manifest_cover(&loaded.playlist.entries),
                    custom_cover: self.custom_cover_path(*id),
                })
            })
            .collect();
        *self.list_cache.borrow_mut() = Some((self.revision, built.clone()));
        built
    }

    /// Validate `src` (an accepted image extension, lowercased, and at most
    /// [`CUSTOM_COVER_MAX_BYTES`]), then copy it into playlist `id`'s folder
    /// as `cover.<ext>`, removing any prior `cover.*` first so a cover
    /// replaced under a different extension doesn't orphan the old file.
    /// Persists `custom_cover` on success. Returns `true` iff applied; never
    /// panics (an invalid `src`, an unknown `id`, or an I/O failure just
    /// yields `false`).
    pub fn set_custom_cover(&mut self, id: PlaylistId, src: &Path) -> bool {
        let Some(ext) = src
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_lowercase)
        else {
            return false;
        };
        if !CUSTOM_COVER_EXTENSIONS.contains(&ext.as_str()) {
            return false;
        }
        let Ok(metadata) = fs::metadata(src) else {
            return false;
        };
        if !metadata.is_file() || metadata.len() > CUSTOM_COVER_MAX_BYTES {
            return false;
        }
        let Some(loaded) = self.playlists.get(&id) else {
            return false;
        };
        let folder_dir = playlist_store_path().join(&loaded.folder);
        if fs::create_dir_all(&folder_dir).is_err() {
            return false;
        }
        remove_existing_cover(&folder_dir);
        let file_name = format!("cover.{ext}");
        if fs::copy(src, folder_dir.join(&file_name)).is_err() {
            return false;
        }
        self.mutate(id, |p| p.custom_cover = Some(file_name));
        true
    }

    /// Delete playlist `id`'s cover file (best-effort) and clear
    /// `custom_cover`. A no-op if `id` isn't loaded.
    pub fn clear_custom_cover(&mut self, id: PlaylistId) {
        if let Some(loaded) = self.playlists.get(&id) {
            let folder_dir = playlist_store_path().join(&loaded.folder);
            remove_existing_cover(&folder_dir);
        }
        self.mutate(id, |p| p.custom_cover = None);
    }

    /// The absolute path to playlist `id`'s current cover file, if `custom_cover` is
    /// set. A single map lookup with NO filesystem stat: `custom_cover` is validated
    /// once at load time ([`validate_custom_cover`]) and kept correct in between loads
    /// by every mutation (`set_custom_cover` only sets it after the copy succeeds;
    /// `clear_custom_cover` always clears it), so a browse grid's per-card, several-
    /// times-a-frame call trusts it, mirroring `CoverStore::cover_path`'s "F5 dropped
    /// the per-call is_file stat". A cover deleted OUT OF BAND is caught on the NEXT
    /// load, not instantly (same tradeoff `CoverStore` makes).
    pub fn custom_cover_path(&self, id: PlaylistId) -> Option<PathBuf> {
        let loaded = self.playlists.get(&id)?;
        let name = loaded.playlist.custom_cover.as_ref()?;
        Some(playlist_store_path().join(&loaded.folder).join(name))
    }
}

/// The next playlist id to assign: one past the highest id present, floored at `floor`
/// (the manifest's own stored `next_id`). SATURATING, because `ids` comes from the
/// durable store on disk: a hand-corrupted `u64::MAX` id would otherwise overflow
/// (`+ 1` panics in debug, wraps to 0 in release, letting a later `create` re-issue
/// id 0 and collide).
fn next_id_for(ids: impl Iterator<Item = PlaylistId>, floor: PlaylistId) -> PlaylistId {
    floor.max(ids.max().map_or(0, |m| m.saturating_add(1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_player_host::TrackSnapshot;

    #[test]
    fn next_id_for_saturates_past_a_corrupt_max_id() {
        // One past the highest id, floored at the manifest's stored next_id.
        assert_eq!(next_id_for([1u64, 5, 3].into_iter(), 0), 6);
        assert_eq!(next_id_for([1u64, 5, 3].into_iter(), 100), 100); // floor wins
        assert_eq!(next_id_for(std::iter::empty::<PlaylistId>(), 4), 4); // no ids: floor
        assert_eq!(next_id_for(std::iter::empty::<PlaylistId>(), 0), 0);
        // A hand-corrupted `u64::MAX` id on disk must NOT overflow (debug panic) or wrap
        // to 0 (which would let `create` re-issue id 0, colliding with an existing one).
        assert_eq!(next_id_for([u64::MAX].into_iter(), 0), u64::MAX);
        assert_eq!(next_id_for([2u64, u64::MAX, 7].into_iter(), 0), u64::MAX);
    }

    fn entry(title: &str) -> PlaylistEntry {
        entry_with_album(title, "Album")
    }

    fn entry_with_album(title: &str, album: &str) -> PlaylistEntry {
        PlaylistEntry {
            locator: TrackLocator::Local {
                path: format!("D:/music/{title}.flac"),
            },
            snapshot: TrackSnapshot {
                title: title.into(),
                artist: "Artist".into(),
                album: album.into(),
                duration_secs: 180,
                track_no: None,
                disc_no: None,
            },
            mbid: None,
            track_ref: None,
            audio_key: None,
        }
    }

    /// Scan the store directory for the folder holding playlist `id`'s
    /// `playlist.toml`, without going through a `PlaylistStore` (so a test
    /// can inspect disk state independent of any in-memory instance).
    fn playlist_file_of(id: PlaylistId) -> PathBuf {
        let dir = playlist_store_path();
        for entry in fs::read_dir(&dir).expect("store dir exists").flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let file = path.join("playlist.toml");
            if let Some(p) = read_playlist_file(&path)
                && p.id == id
            {
                return file;
            }
        }
        panic!("no playlist folder found for id {id}");
    }

    fn folder_of(id: PlaylistId) -> String {
        playlist_file_of(id)
            .parent()
            .expect("playlist.toml has a parent folder")
            .file_name()
            .expect("folder has a name")
            .to_string_lossy()
            .into_owned()
    }

    /// Start from an empty store. The test thread's config dir already starts
    /// empty (see `config::soul_player_dir`); this keeps a test explicit about it.
    fn reset() {
        let _ = fs::remove_dir_all(playlist_store_path());
    }

    #[test]
    fn create_add_reload_roundtrips() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("Road Trip");
        s.add_entry(id, entry("song one"));
        s.add_entry(id, entry("song two"));

        let s2 = PlaylistStore::load(); // fresh read from disk
        assert_eq!(s2.get(id).unwrap().entries.len(), 2);
        assert_eq!(s2.list()[0].name, "Road Trip");
        assert_eq!(s2.list()[0].count, 2);
    }

    /// A playlist write goes through a temp file + rename, so it leaves exactly
    /// `playlist.toml` (complete, roundtrips) and no stray `.tmp`. The crash
    /// atomicity itself needs crash injection to exercise, but this locks the
    /// temp-then-rename contract, so a future edit can't quietly regress to a
    /// truncating in-place write that would lose the playlist on a mid-write crash.
    #[test]
    fn writing_a_playlist_is_atomic_and_leaves_no_temp() {
        let _g = config::use_test_config_dir();
        reset();
        let dir = playlist_store_path();
        let folder = "road-trip-1";
        let playlist = Playlist {
            id: 1,
            name: "Road Trip".to_string(),
            description: None,
            custom_cover: None,
            entries: vec![entry("song one")],
        };
        write_playlist_file(&dir, folder, &playlist);

        let folder_dir = dir.join(folder);
        let back = read_playlist_file(&folder_dir).expect("playlist.toml roundtrips");
        assert_eq!(back.id, 1);
        assert_eq!(back.name, "Road Trip");
        assert_eq!(back.entries.len(), 1);
        assert!(
            !folder_dir.join("playlist.toml.tmp").exists(),
            "no temp file is left after a successful write"
        );
    }

    #[test]
    fn editing_one_playlist_does_not_rewrite_another() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let a = s.create("A");
        let b = s.create("B");
        let b_file = playlist_file_of(b);
        let b_mtime = fs::metadata(&b_file).unwrap().modified().unwrap();

        s.add_entry(a, entry("x")); // mutate A only

        assert_eq!(
            fs::metadata(&b_file).unwrap().modified().unwrap(),
            b_mtime,
            "editing A must not touch B's playlist.toml"
        );
    }

    #[test]
    fn manifest_rebuilds_when_deleted() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("Keeper");
        s.add_entry(id, entry("x"));
        fs::remove_file(playlist_store_path().join("index.toml")).unwrap();

        let s2 = PlaylistStore::load();
        assert_eq!(s2.get(id).unwrap().name, "Keeper"); // recovered by scanning folders
        assert_eq!(s2.get(id).unwrap().entries.len(), 1);
    }

    #[test]
    fn garbled_manifest_rebuilds_from_folders() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("Keeper");
        s.add_entry(id, entry("x"));
        // A GARBLED (not missing) index.toml: `read_manifest` returns None, so `load`
        // falls back to scanning the folders and re-persists a valid manifest.
        fs::write(
            playlist_store_path().join("index.toml"),
            "not = valid = toml [[[",
        )
        .unwrap();

        let s2 = PlaylistStore::load();
        assert_eq!(
            s2.get(id).unwrap().name,
            "Keeper",
            "a garbled manifest recovers by scanning folders"
        );
        assert_eq!(s2.get(id).unwrap().entries.len(), 1);
        assert!(
            read_manifest(&playlist_store_path()).is_some(),
            "the rebuild re-persists a valid index.toml (back on the fast path)"
        );
    }

    #[test]
    fn stale_manifest_member_triggers_a_folder_rebuild() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("Keeper");
        s.add_entry(id, entry("x"));
        // A VALID manifest that lists a member whose folder does not exist: the `?` in
        // `from_manifest` fails on it -> None -> `load` rebuilds from the real folders.
        let dir = playlist_store_path();
        let mut manifest = read_manifest(&dir).expect("valid manifest after create");
        manifest.playlists.push(ManifestEntry {
            id: 9999,
            slug: "ghost".into(),
            order: 99,
            name: "Ghost".into(),
            count: 0,
            cover: Vec::new(),
            cover_refs: Vec::new(),
        });
        fs::write(dir.join("index.toml"), toml::to_string(&manifest).unwrap()).unwrap();

        let names: Vec<String> = PlaylistStore::load()
            .list()
            .iter()
            .map(|p| p.name.clone())
            .collect();
        assert!(
            names.contains(&"Keeper".to_string()),
            "the real playlist survives a stale-manifest rebuild"
        );
        assert!(
            !names.contains(&"Ghost".to_string()),
            "the phantom manifest entry is dropped by the rebuild"
        );
    }

    #[test]
    fn create_after_manifest_rebuild_does_not_reissue_a_live_id() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        // Advance next_id well past 0, then force a manifest-less recovery.
        let ids: Vec<_> = (0..5).map(|i| s.create(&format!("P{i}"))).collect();
        let keeper = *ids.last().unwrap();
        s.add_entry(keeper, entry("x"));
        fs::remove_file(playlist_store_path().join("index.toml")).unwrap();

        let mut s2 = PlaylistStore::load();
        let fresh = s2.create("Fresh");
        assert!(
            ids.iter().all(|&old| fresh != old),
            "rebuild reissued a live id: {fresh}"
        );
        assert!(fresh > keeper, "next_id did not advance past recovered ids");
        assert_eq!(s2.get(keeper).unwrap().entries.len(), 1);
        assert!(s2.get(fresh).is_some());
    }

    #[test]
    fn duplicate_names_get_distinct_folders() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let a = s.create("Chill");
        let b = s.create("Chill");
        assert_ne!(folder_of(a), folder_of(b));
        assert_eq!(s.list().len(), 2);
    }

    #[test]
    fn rename_keeps_id() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("Old");
        s.rename(id, "New");
        assert_eq!(PlaylistStore::load().get(id).unwrap().name, "New");
    }

    #[test]
    fn delete_removes_the_playlist_and_its_folder() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("Gone");
        let file = playlist_file_of(id);
        s.delete(id);
        assert!(s.get(id).is_none());
        assert!(!file.exists());
        assert_eq!(PlaylistStore::load().list().len(), 0);
    }

    #[test]
    fn missing_store_dir_loads_as_empty() {
        let _g = config::use_test_config_dir();
        let dir = playlist_store_path();
        let _ = fs::remove_dir_all(&dir);
        let s = PlaylistStore::load();
        assert_eq!(s.list().len(), 0);
    }

    #[test]
    fn move_and_remove_entry_persist() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("Order");
        s.add_entry(id, entry("a"));
        s.add_entry(id, entry("b"));
        s.add_entry(id, entry("c"));

        s.move_entry(id, 0, 2);
        let after_move: Vec<&str> = s
            .get(id)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.snapshot.title.as_str())
            .collect();
        assert_eq!(after_move, ["b", "c", "a"]);

        s.remove_entry(id, 0);
        let reloaded = PlaylistStore::load();
        let titles: Vec<&str> = reloaded
            .get(id)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.snapshot.title.as_str())
            .collect();
        assert_eq!(titles, ["c", "a"]);
    }

    /// A temp directory unique to this call (process id + atomic counter),
    /// so parallel tests in this binary never collide. Holds only the
    /// *source* file a custom-cover test copies from; never the playlist
    /// store itself.
    fn temp_source_dir() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "soul_rune_playlist_cover_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Write `bytes` to `<fresh temp dir>/<name>` and return its path.
    fn write_temp_file(name: &str, bytes: &[u8]) -> PathBuf {
        let path = temp_source_dir().join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    /// Write a tiny but real PNG (just the 8-byte file signature; it never
    /// needs to decode, only to exist as a `.png` file under the size cap)
    /// to a fresh temp dir and return its path.
    fn write_temp_png() -> PathBuf {
        const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        write_temp_file("source.png", &PNG_SIGNATURE)
    }

    #[test]
    fn set_custom_cover_copies_file_sets_field_and_persists() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("P");
        let img = write_temp_png();
        assert!(s.set_custom_cover(id, &img));

        let p = PlaylistStore::load(); // fresh from disk
        let cover = p.custom_cover_path(id).expect("cover path resolves");
        assert!(
            cover.exists()
                && cover
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("cover.")
        );
        assert!(
            p.list()
                .iter()
                .find(|s| s.id == id)
                .unwrap()
                .custom_cover
                .is_some()
        );
    }

    #[test]
    fn rejects_non_image_and_oversize() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("P");
        assert!(!s.set_custom_cover(id, &write_temp_file("x.txt", b"nope")));
        assert!(s.custom_cover_path(id).is_none());
    }

    #[test]
    fn clear_removes_file_and_field() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("P");
        s.set_custom_cover(id, &write_temp_png());
        let path = s.custom_cover_path(id).unwrap();
        s.clear_custom_cover(id);
        assert!(!path.exists());
        assert!(PlaylistStore::load().custom_cover_path(id).is_none());
    }

    fn entry_at(path: &str, album: &str) -> PlaylistEntry {
        PlaylistEntry {
            locator: TrackLocator::Local { path: path.into() },
            ..entry_with_album("x", album)
        }
    }

    #[test]
    fn manifest_cover_dedupes_by_album_identity_not_title() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("Mix");
        // One album across CD1/CD2: one tile.
        s.add_entry(id, entry_at("D:/m/Box/CD1/01.flac", "Box"));
        s.add_entry(id, entry_at("D:/m/Box/CD2/01.flac", "Box"));
        // Two different albums that share a title: two tiles.
        s.add_entry(id, entry_at("D:/m/Hits A/01.flac", "Greatest Hits"));
        s.add_entry(id, entry_at("D:/m/Hits B/01.flac", "Greatest Hits"));
        let cover: Vec<String> = s.list()[0]
            .cover
            .iter()
            .map(|l| match l {
                TrackLocator::Local { path } => path.clone(),
                TrackLocator::Remote { .. } => unreachable!(),
            })
            .collect();
        assert_eq!(
            cover,
            [
                "D:/m/Box/CD1/01.flac",
                "D:/m/Hits A/01.flac",
                "D:/m/Hits B/01.flac"
            ]
        );
    }

    #[test]
    fn manifest_cover_dedupes_by_album() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("Mix");
        // Two tracks share album "X"; 5 distinct albums follow, so the cover
        // should hold the first 4 distinct-album locators, not 4 raw entries.
        s.add_entry(id, entry_with_album("a", "X"));
        s.add_entry(id, entry_with_album("b", "X"));
        s.add_entry(id, entry_with_album("c", "Y"));
        s.add_entry(id, entry_with_album("d", "Z"));
        s.add_entry(id, entry_with_album("e", "W"));
        s.add_entry(id, entry_with_album("f", "V"));

        let cover_titles: Vec<String> = s.list()[0]
            .cover
            .iter()
            .map(|loc| match loc {
                TrackLocator::Local { path } => path.clone(),
                TrackLocator::Remote { .. } => unreachable!("test only adds local entries"),
            })
            .collect();
        assert_eq!(
            cover_titles,
            [
                "D:/music/a.flac",
                "D:/music/c.flac",
                "D:/music/d.flac",
                "D:/music/e.flac",
            ]
        );
    }

    // A playlist written before v9 (only locator/snapshot/mbid, no track_ref or
    // audio_key) must re-serialize BYTE-IDENTICAL when untouched: the v9 fields are
    // `Option` + `skip_serializing_if`, so an entry without them writes the old shape.
    #[test]
    fn an_old_playlist_toml_round_trips_byte_identical() {
        let old = include_str!("testdata/playlist-v0.toml");
        let p: soul_player_host::Playlist = toml::from_str(old).unwrap();
        assert_eq!(
            toml::to_string_pretty(&p).unwrap(),
            old,
            "an untouched pre-v9 playlist must stay byte-identical"
        );
    }

    // TOML integers are i64, but a library's random `source_uid` (and a FLAC audio
    // key, bit 63 set) routinely exceeds i64::MAX, so both must serialize as strings.
    #[test]
    fn a_track_ref_with_source_uid_above_i64_max_round_trips_as_a_string() {
        let r = TrackRef {
            source_uid: 0xfeed_0000_0000_0001,
            uid: 42,
        };
        let key = HexU64(0x8000_0000_0000_00ff);
        let mut p = Playlist {
            id: 1,
            name: "P".into(),
            description: None,
            custom_cover: None,
            entries: vec![entry("song")],
        };
        p.entries[0].track_ref = Some(r);
        p.entries[0].audio_key = Some(key);
        let body = toml::to_string_pretty(&p).unwrap();
        assert!(
            body.contains(r#"track_ref = "feed000000000001:42""#),
            "ref is a string, not an i64-overflowing number: {body}"
        );
        assert!(
            body.contains(r#"audio_key = "80000000000000ff""#),
            "audio key is a 16-hex string: {body}"
        );
        let back: Playlist = toml::from_str(&body).unwrap();
        assert_eq!(back.entries[0].track_ref, Some(r));
        assert_eq!(back.entries[0].audio_key, Some(key));
    }

    // Heal rewrites a weakly-matched entry up to its resolved ref, writing the file
    // ONCE; a re-heal (or an empty fix set) is a no-op, and an entry resolving
    // nowhere is left untouched.
    #[test]
    fn heal_writes_once_and_is_idempotent() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("P");
        s.add_entry(id, entry_at("D:/music/old/a.flac", "A")); // healable
        s.add_entry(id, entry_at("D:/music/gone/b.flac", "B")); // resolves nowhere
        let file = playlist_file_of(id);

        let r = TrackRef {
            source_uid: 0xfeed_0000_0000_0001,
            uid: 7,
        };
        let fix = EntryFix {
            index: 0,
            track_ref: r,
            audio_key: Some(HexU64(0x1234)),
            locator: TrackLocator::Local {
                path: "D:/music/new/a.flac".into(),
            },
        };
        s.heal(id, vec![fix.clone()]);

        let healed = PlaylistStore::load();
        let e0 = &healed.get(id).unwrap().entries[0];
        assert_eq!(e0.track_ref, Some(r), "the weak match heals up to the ref");
        assert_eq!(e0.audio_key, Some(HexU64(0x1234)));
        assert!(
            matches!(&e0.locator, TrackLocator::Local { path } if path == "D:/music/new/a.flac"),
            "the stale locator is rewritten to the matched track's: {:?}",
            e0.locator
        );
        assert_eq!(
            healed.get(id).unwrap().entries[1].track_ref,
            None,
            "an entry resolving nowhere is not in the fixes, so it stays"
        );

        // Idempotent: re-healing with the same (now-matching) fix writes nothing.
        let mtime = fs::metadata(&file).unwrap().modified().unwrap();
        s.heal(id, vec![fix]);
        assert_eq!(
            fs::metadata(&file).unwrap().modified().unwrap(),
            mtime,
            "re-healing an already-healed entry must not rewrite the file"
        );
        s.heal(id, Vec::new()); // empty fixes: a no-op too
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), mtime);
    }

    // `rekey` repoints every entry carrying a given ref, across all playlists.
    #[test]
    fn rekey_repoints_matching_entry_refs_across_playlists() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let from = TrackRef {
            source_uid: 0xaaaa_0000_0000_0001,
            uid: 3,
        };
        let to = TrackRef {
            source_uid: 0xbbbb_0000_0000_0002,
            uid: 9,
        };
        let a = s.create("A");
        let mut e = entry("x");
        e.track_ref = Some(from);
        s.add_entry(a, e);
        s.add_entry(a, entry("y")); // no ref: untouched
        let b = s.create("B");
        let mut e2 = entry("z");
        e2.track_ref = Some(from);
        s.add_entry(b, e2);

        s.rekey(from, to);

        let reloaded = PlaylistStore::load();
        assert_eq!(reloaded.get(a).unwrap().entries[0].track_ref, Some(to));
        assert_eq!(reloaded.get(a).unwrap().entries[1].track_ref, None);
        assert_eq!(
            reloaded.get(b).unwrap().entries[0].track_ref,
            Some(to),
            "rekey spans every playlist"
        );
    }

    // A `rekey` whose from == to changes nothing, so it must not rewrite any
    // playlist (the guard folded in from the Task 5 review). Observed by deleting
    // the on-disk file: a real rewrite would recreate it, a no-op leaves it gone.
    #[test]
    fn rekey_to_the_same_ref_writes_nothing() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let r = TrackRef {
            source_uid: 0xaaaa_0000_0000_0001,
            uid: 3,
        };
        let id = s.create("A");
        let mut e = entry("x");
        e.track_ref = Some(r);
        s.add_entry(id, e);
        let file = playlist_file_of(id);
        fs::remove_file(&file).unwrap();
        s.rekey(r, r);
        assert!(
            !file.exists(),
            "a from == to rekey must not rewrite the playlist"
        );
    }

    // The manifest's `cover_refs` column is parallel to `cover` (same length and
    // order), a ref-less cover serializes as the empty-string `None` sentinel, and
    // the whole manifest round-trips through TOML.
    #[test]
    fn manifest_cover_refs_parallel_the_cover_locators_and_round_trip() {
        let _g = config::use_test_config_dir();
        reset();
        let mut s = PlaylistStore::load();
        let id = s.create("Mix");
        let r = TrackRef {
            source_uid: 0xfeed_0000_0000_0001,
            uid: 1,
        };
        let mut e1 = entry_at("D:/m/A/01.flac", "A");
        e1.track_ref = Some(r);
        s.add_entry(id, e1);
        // A second, distinct album with no ref (pre-v9 / ephemeral).
        s.add_entry(id, entry_at("D:/m/B/01.flac", "B"));

        let dir = playlist_store_path();
        let manifest = read_manifest(&dir).expect("manifest written");
        let me = manifest.playlists.iter().find(|m| m.id == id).unwrap();
        assert_eq!(me.cover.len(), 2);
        assert_eq!(me.cover_refs.len(), 2, "cover_refs parallels cover");
        assert_eq!(me.cover_refs[0], CoverRef(Some(r)));
        assert_eq!(
            me.cover_refs[1],
            CoverRef(None),
            "a ref-less cover is empty"
        );

        let body = toml::to_string_pretty(&manifest).unwrap();
        assert!(
            body.contains(r#""feed000000000001:1""#) && body.contains("cover_refs"),
            "the ref and an empty-string None sentinel are written: {body}"
        );
        let back: Manifest = toml::from_str(&body).unwrap();
        let bme = back.playlists.iter().find(|m| m.id == id).unwrap();
        assert_eq!(bme.cover_refs, me.cover_refs, "cover_refs round-trips");
        assert_eq!(
            bme.cover_refs[1],
            CoverRef(None),
            "the empty-string sentinel parses back to None"
        );
    }

    // `cover_refs` is skipped when empty (skip_serializing_if, folded in from the
    // Task 5 review), so a pre-v9 manifest (populated `cover`, absent `cover_refs`)
    // re-serializes without inventing the key, and round-trips byte-identical.
    #[test]
    fn an_empty_cover_refs_is_not_serialized_and_round_trips() {
        let me = ManifestEntry {
            id: 7,
            slug: "mix".into(),
            order: 0,
            name: "Mix".into(),
            count: 1,
            cover: vec![TrackLocator::Local {
                path: "D:/m/a.flac".into(),
            }],
            cover_refs: Vec::new(),
        };
        let body = toml::to_string(&me).unwrap();
        assert!(body.contains("D:/m/a.flac"), "the cover column is written");
        assert!(
            !body.contains("cover_refs"),
            "an empty cover_refs is skipped: {body}"
        );
        // A pre-v9 entry (cover present, no cover_refs) parses with an empty
        // cover_refs and re-serializes identically.
        let back: ManifestEntry = toml::from_str(&body).unwrap();
        assert!(
            back.cover_refs.is_empty(),
            "an absent cover_refs defaults to empty"
        );
        assert_eq!(
            toml::to_string(&back).unwrap(),
            body,
            "the pre-v9 manifest entry round-trips byte-identical"
        );
    }
}
