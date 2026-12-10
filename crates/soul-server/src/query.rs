//! Read-only JSON query layer over the library catalog, for the admin UI's
//! Library browser (search, inspect, browse). Maps the in-memory
//! [`TrackView`]s a [`CoreIndex`] exposes into `Serialize` DTOs; the HTTP
//! adapter ([`crate::proto::native`]) wraps these in `Json`. Nothing here
//! writes: it only reads the current catalog snapshot plus, for a single track
//! detail, that track's file size.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde::Serialize;
use soul_player_backend::TrackView;

use crate::domain::ports::IndexPort;
use crate::index::CoreIndex;

/// Default page size for list/search endpoints when the client sends none.
pub const DEFAULT_LIMIT: usize = 50;
/// Hard cap on a page size, so one request can never materialize an unbounded
/// response however large `limit` is asked for.
pub const MAX_LIMIT: usize = 200;

/// Clamp a caller-supplied `limit` to `[1, MAX_LIMIT]`, defaulting when absent.
#[must_use]
pub fn clamp_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
}

/// Upper bound on an album-list page. Albums are far fewer than tracks and each
/// summary is tiny, and the admin grid virtualizes, so the whole album list can
/// be returned in one request; this just caps a pathological ask.
pub const MAX_ALBUMS: usize = 100_000;

/// Clamp an album-list `limit`, defaulting to "all albums" ([`MAX_ALBUMS`]).
#[must_use]
pub fn clamp_album_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(MAX_ALBUMS).clamp(1, MAX_ALBUMS)
}

/// Unpack the year from a `soul_audio_catalog::PackedDate` (`year << 9 | ...`);
/// `0` (unknown) becomes `None`.
fn year_of(packed: u32) -> Option<u16> {
    let year = (packed >> 9) as u16;
    (year != 0).then_some(year)
}

/// The best-known year for a track: its original release year, falling back to
/// the reissue date.
fn track_year(t: &TrackView) -> Option<u16> {
    year_of(t.original_date).or_else(|| year_of(t.release_date))
}

fn arc_opt(value: &Option<std::sync::Arc<str>>) -> Option<String> {
    value.as_ref().map(|s| s.to_string())
}

/// A track in a list or search result: identity and the display fields, no
/// path and no per-file IO.
#[derive(Serialize)]
pub struct TrackSummaryDto {
    id: u32,
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    album_artist: Option<String>,
    track_no: u16,
    disc_no: u16,
    duration_secs: f64,
    format: Option<String>,
}

impl TrackSummaryDto {
    fn from_view(t: &TrackView) -> Self {
        Self {
            id: t.id,
            title: t.title.clone(),
            artist: arc_opt(&t.artist),
            album: arc_opt(&t.album),
            album_artist: arc_opt(&t.album_artist),
            track_no: t.track_no,
            disc_no: t.disc_no,
            duration_secs: t.duration_secs,
            format: arc_opt(&t.format),
        }
    }
}

/// Full track detail for the inspect panel: the summary fields plus genre,
/// year, disc count, the resolved file path, and its size on disk.
#[derive(Serialize)]
pub struct TrackDetailDto {
    id: u32,
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    album_artist: Option<String>,
    genre: Option<String>,
    year: Option<u16>,
    track_no: u16,
    disc_no: u16,
    disc_count: u16,
    duration_secs: f64,
    format: Option<String>,
    path: Option<String>,
    file_size: Option<u64>,
    source_uid: Option<String>,
    album_uid: Option<u32>,
}

/// One album as a browse/search result: its volatile catalog key, title,
/// album-artist, year, track count, and whether it has real cover art.
#[derive(Serialize)]
pub struct AlbumSummaryDto {
    album_key: u32,
    title: Option<String>,
    album_artist: Option<String>,
    year: Option<u16>,
    track_count: usize,
    has_art: bool,
    /// The album's durable `(source_uid, album_uid)` address, for the cover
    /// endpoint. `None` on an ephemeral source (a stateless scan).
    source_uid: Option<String>,
    album_uid: Option<u32>,
}

/// Full album detail: the summary plus its tracks in disc/track order.
#[derive(Serialize)]
pub struct AlbumDetailDto {
    album_key: u32,
    title: Option<String>,
    album_artist: Option<String>,
    year: Option<u16>,
    track_count: usize,
    has_art: bool,
    source_uid: Option<String>,
    album_uid: Option<u32>,
    tracks: Vec<TrackSummaryDto>,
}

/// One artist as a search result: the credited name and how many tracks carry
/// it.
#[derive(Serialize)]
pub struct ArtistSummaryDto {
    name: String,
    track_count: usize,
}

/// The grouped result of a `search`: matching tracks, albums, and artists,
/// each already capped at the request's limit.
#[derive(Serialize)]
pub struct SearchResults {
    query: String,
    tracks: Vec<TrackSummaryDto>,
    albums: Vec<AlbumSummaryDto>,
    artists: Vec<ArtistSummaryDto>,
}

/// Aggregate library-content counts for the dashboard: the "what is in this
/// server" numbers, computed in one pass over the catalog snapshot.
#[derive(Serialize)]
pub struct LibraryStatsDto {
    /// Total indexed tracks.
    track_count: usize,
    /// Distinct albums (by catalog album key).
    album_count: usize,
    /// Distinct album artists (credited names; tracks with no album artist are
    /// not counted).
    artist_count: usize,
    /// Distinct genres present on at least one track.
    genre_count: usize,
    /// Summed playing time of every indexed track, in seconds.
    total_duration_secs: f64,
    /// The catalog version these counts were taken from.
    index_version: u64,
}

/// A read-only query facade over a [`CoreIndex`] snapshot.
pub struct LibraryQuery<'a> {
    index: &'a CoreIndex,
}

impl<'a> LibraryQuery<'a> {
    /// Build a query view over `index`'s current catalog.
    #[must_use]
    pub fn new(index: &'a CoreIndex) -> Self {
        Self { index }
    }

    /// Case-insensitive search over track title/artist/album, album
    /// title/album-artist, and artist name. Each category is independently
    /// capped at `limit`. A blank query returns empty results.
    #[must_use]
    pub fn search(&self, query: &str, limit: usize) -> SearchResults {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return SearchResults {
                query: query.to_string(),
                tracks: Vec::new(),
                albums: Vec::new(),
                artists: Vec::new(),
            };
        }
        let views = self.index.track_views();

        let tracks: Vec<TrackSummaryDto> = views
            .iter()
            .filter(|t| {
                contains(&t.title, &needle)
                    || contains_arc(&t.artist, &needle)
                    || contains_arc(&t.album, &needle)
            })
            .take(limit)
            .map(TrackSummaryDto::from_view)
            .collect();

        // Albums: dedupe by album_key, keep those whose title/album-artist match.
        let counts = album_track_counts(views);
        let mut seen_albums: BTreeMap<u32, &TrackView> = BTreeMap::new();
        for t in views {
            seen_albums.entry(t.album_key).or_insert(t);
        }
        let albums: Vec<AlbumSummaryDto> = seen_albums
            .values()
            .filter(|t| contains_arc(&t.album, &needle) || contains_arc(&t.album_artist, &needle))
            .take(limit)
            .map(|t| {
                album_summary(
                    t.album_key,
                    t,
                    counts.get(&t.album_key).copied().unwrap_or(0),
                )
            })
            .collect();

        // Artists: distinct credited names that match.
        let mut artist_counts: BTreeMap<String, usize> = BTreeMap::new();
        for t in views {
            if let Some(name) = &t.artist
                && name.to_lowercase().contains(&needle)
            {
                *artist_counts.entry(name.to_string()).or_default() += 1;
            }
        }
        let artists: Vec<ArtistSummaryDto> = artist_counts
            .into_iter()
            .take(limit)
            .map(|(name, track_count)| ArtistSummaryDto { name, track_count })
            .collect();

        SearchResults {
            query: query.to_string(),
            tracks,
            albums,
            artists,
        }
    }

    /// Aggregate library-content counts, computed in a single pass over the
    /// catalog. `index_version` is the version the caller read the snapshot at,
    /// carried through so the dashboard can show which catalog it is counting.
    #[must_use]
    pub fn stats(&self, index_version: u64) -> LibraryStatsDto {
        let views = self.index.track_views();
        let mut albums: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut artists: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut genres: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut total_duration_secs = 0.0_f64;
        for t in views {
            albums.insert(t.album_key);
            if let Some(a) = t.album_artist.as_deref() {
                artists.insert(a);
            }
            if let Some(g) = t.genre.as_deref() {
                genres.insert(g);
            }
            total_duration_secs += t.duration_secs;
        }
        LibraryStatsDto {
            track_count: views.len(),
            album_count: albums.len(),
            artist_count: artists.len(),
            genre_count: genres.len(),
            total_duration_secs,
            index_version,
        }
    }

    /// All albums, title-sorted, paged by `offset`/`limit`.
    #[must_use]
    pub fn albums(&self, limit: usize, offset: usize) -> Vec<AlbumSummaryDto> {
        let views = self.index.track_views();
        let counts = album_track_counts(views);
        let mut first: BTreeMap<u32, &TrackView> = BTreeMap::new();
        for t in views {
            first.entry(t.album_key).or_insert(t);
        }
        let mut summaries: Vec<AlbumSummaryDto> = first
            .values()
            .map(|t| {
                album_summary(
                    t.album_key,
                    t,
                    counts.get(&t.album_key).copied().unwrap_or(0),
                )
            })
            .collect();
        summaries.sort_by(|a, b| a.title.cmp(&b.title).then(a.album_key.cmp(&b.album_key)));
        summaries.into_iter().skip(offset).take(limit).collect()
    }

    /// One album's detail plus its tracks in disc/track order, or `None` when no
    /// track carries `album_key`.
    #[must_use]
    pub fn album(&self, album_key: u32) -> Option<AlbumDetailDto> {
        let views = self.index.track_views();
        let members: Vec<&TrackView> = views.iter().filter(|t| t.album_key == album_key).collect();
        let first = *members.first()?;
        let mut sorted = members.clone();
        sorted.sort_by_key(|t| {
            (
                t.disc_no.max(1),
                if t.track_no == 0 {
                    u16::MAX
                } else {
                    t.track_no
                },
            )
        });
        Some(AlbumDetailDto {
            album_key,
            title: arc_opt(&first.album),
            album_artist: arc_opt(&first.album_artist),
            year: track_year(first),
            track_count: members.len(),
            has_art: first.has_art,
            source_uid: first.album_ref.map(|r| format!("{:x}", r.source_uid)),
            album_uid: first.album_ref.map(|r| r.album_uid),
            tracks: sorted.into_iter().map(TrackSummaryDto::from_view).collect(),
        })
    }

    /// One track's full detail including its on-disk path and size, or `None`
    /// when `id` is unknown.
    #[must_use]
    pub fn track(&self, id: u32) -> Option<TrackDetailDto> {
        let views = self.index.track_views();
        let t = views.iter().find(|t| t.id == id)?;
        let path: Option<PathBuf> = self.index.locate(id);
        let file_size = path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len());
        Some(TrackDetailDto {
            id: t.id,
            title: t.title.clone(),
            artist: arc_opt(&t.artist),
            album: arc_opt(&t.album),
            album_artist: arc_opt(&t.album_artist),
            genre: arc_opt(&t.genre),
            year: track_year(t),
            track_no: t.track_no,
            disc_no: t.disc_no,
            disc_count: t.disc_count,
            duration_secs: t.duration_secs,
            format: arc_opt(&t.format),
            path: path.map(|p| p.display().to_string()),
            file_size,
            source_uid: t.album_ref.map(|r| format!("{:x}", r.source_uid)),
            album_uid: t.album_ref.map(|r| r.album_uid),
        })
    }
}

fn contains(field: &Option<String>, needle: &str) -> bool {
    field
        .as_ref()
        .is_some_and(|s| s.to_lowercase().contains(needle))
}

fn contains_arc(field: &Option<std::sync::Arc<str>>, needle: &str) -> bool {
    field
        .as_ref()
        .is_some_and(|s| s.to_lowercase().contains(needle))
}

/// Track count per `album_key` in a single pass over `views`, so building album
/// summaries is O(n) total instead of O(albums x n): the previous per-summary
/// `views.iter().filter().count()` rescanned the whole catalog once per album.
fn album_track_counts(views: &[TrackView]) -> HashMap<u32, usize> {
    let mut counts: HashMap<u32, usize> = HashMap::new();
    for t in views {
        *counts.entry(t.album_key).or_default() += 1;
    }
    counts
}

fn album_summary(album_key: u32, first: &TrackView, track_count: usize) -> AlbumSummaryDto {
    AlbumSummaryDto {
        album_key,
        title: arc_opt(&first.album),
        album_artist: arc_opt(&first.album_artist),
        year: track_year(first),
        track_count,
        has_art: first.has_art,
        source_uid: first.album_ref.map(|r| format!("{:x}", r.source_uid)),
        album_uid: first.album_ref.map(|r| r.album_uid),
    }
}

/// Whether a folder entry is a directory or a file.
#[derive(Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FolderKind {
    /// A subdirectory.
    Dir,
    /// A regular file.
    File,
}

/// One entry in a folder listing.
#[derive(Serialize)]
pub struct FolderEntryDto {
    name: String,
    path: String,
    kind: FolderKind,
    is_audio: bool,
    indexed_track_id: Option<u32>,
}

/// Why a folder listing was refused.
#[derive(Debug)]
pub enum FolderError {
    /// The requested path is not inside any managed root (or does not exist).
    Outside,
    /// The directory could not be read.
    Io(std::io::Error),
}

/// List one directory level for the admin folder browser.
///
/// `path == None` returns the managed `roots` themselves as the tree's top
/// level. A `Some(path)` must resolve, canonically (so `..` and symlink escapes
/// are collapsed and caught), inside one of `roots`, or [`FolderError::Outside`]
/// is returned; a path that does not exist is also `Outside`. Otherwise its
/// immediate children are listed (directories and files, audio files flagged,
/// each cross-linked to its indexed track id when the scanner knows the path).
/// Reads a single level, never recursing: the client expands lazily.
pub fn list_folder(
    roots: &[PathBuf],
    path: Option<&Path>,
    index: &CoreIndex,
) -> Result<Vec<FolderEntryDto>, FolderError> {
    let Some(path) = path else {
        return Ok(roots
            .iter()
            .map(|r| FolderEntryDto {
                name: r.file_name().map_or_else(
                    || r.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                ),
                path: r.display().to_string(),
                kind: FolderKind::Dir,
                is_audio: false,
                indexed_track_id: None,
            })
            .collect());
    };

    // Safety gate: the resolved (symlink- and `..`-collapsed) target must sit
    // inside a managed root. Canonicalize both sides; a path that cannot be
    // canonicalized (missing, unreadable) is treated as outside.
    let canon_target = path.canonicalize().map_err(|_| FolderError::Outside)?;
    let inside = roots.iter().any(|root| {
        root.canonicalize()
            .map(|cr| canon_target.starts_with(cr))
            .unwrap_or(false)
    });
    if !inside {
        return Err(FolderError::Outside);
    }

    // Reverse map (scanner's track path -> id) for the file cross-link. Keyed by
    // the stored path and matched against the ORIGINAL (root-derived) listing
    // path, so the frontend's root-rooted navigation lines up without a per-file
    // canonicalize. Memoized on the index (built once, not per folder listing).
    let path_ids = index.path_ids();

    let mut entries: Vec<FolderEntryDto> = Vec::new();
    for entry in std::fs::read_dir(path).map_err(FolderError::Io)? {
        let entry = entry.map_err(FolderError::Io)?;
        let file_type = entry.file_type().map_err(FolderError::Io)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let full = path.join(&name);
        let is_dir = file_type.is_dir();
        let is_audio = !is_dir && crate::command::is_audio_ext(&full);
        entries.push(FolderEntryDto {
            name,
            path: full.display().to_string(),
            kind: if is_dir {
                FolderKind::Dir
            } else {
                FolderKind::File
            },
            is_audio,
            indexed_track_id: path_ids.get(&full).copied(),
        });
    }
    // Directories first, then files, each case-insensitively alphabetical.
    entries.sort_by(|a, b| {
        (a.kind != FolderKind::Dir, a.name.to_lowercase())
            .cmp(&(b.kind != FolderKind::Dir, b.name.to_lowercase()))
    });
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn testdata_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata")
    }

    fn index() -> CoreIndex {
        CoreIndex::scan(vec![testdata_dir()]).expect("scan testdata")
    }

    #[test]
    fn search_finds_a_known_track_by_a_substring_of_its_title() {
        let idx = index();
        let q = LibraryQuery::new(&idx);
        let views = idx.track_views();
        assert!(!views.is_empty(), "testdata must contain tracks");
        let title = views
            .iter()
            .find_map(|t| t.title.clone())
            .expect("at least one track has a title");
        // A substring of a real title (case-flipped) must match that track.
        let frag = &title[..title.len().min(4)];
        let results = q.search(&frag.to_uppercase(), DEFAULT_LIMIT);
        assert!(
            results
                .tracks
                .iter()
                .any(|t| t.title.as_deref() == Some(title.as_str())),
            "search for {frag:?} should surface the track titled {title:?}"
        );
    }

    #[test]
    fn a_blank_or_missing_query_returns_no_results() {
        let idx = index();
        let q = LibraryQuery::new(&idx);
        let results = q.search("   ", DEFAULT_LIMIT);
        assert!(
            results.tracks.is_empty() && results.albums.is_empty() && results.artists.is_empty()
        );
    }

    #[test]
    fn a_gibberish_query_returns_empty() {
        let idx = index();
        let q = LibraryQuery::new(&idx);
        let results = q.search("zzzqqq-no-such-term-xyzzy", DEFAULT_LIMIT);
        assert!(results.tracks.is_empty());
    }

    #[test]
    fn search_respects_the_limit() {
        let idx = index();
        let q = LibraryQuery::new(&idx);
        // Search by a single very common character region: use the first letter
        // of some title, capped at 1 result.
        let views = idx.track_views();
        let any_title = views.iter().find_map(|t| t.title.clone()).unwrap();
        let frag = &any_title[..any_title.len().min(1)];
        let results = q.search(frag, 1);
        assert!(
            results.tracks.len() <= 1,
            "limit must cap the track results"
        );
    }

    #[test]
    fn albums_lists_and_album_detail_round_trip() {
        let idx = index();
        let q = LibraryQuery::new(&idx);
        let albums = q.albums(MAX_LIMIT, 0);
        assert!(
            !albums.is_empty(),
            "testdata must contain at least one album"
        );
        let key = albums[0].album_key;
        let detail = q.album(key).expect("album detail for a known key");
        assert_eq!(detail.album_key, key);
        assert!(!detail.tracks.is_empty(), "an album must have tracks");
        assert_eq!(detail.track_count, detail.tracks.len());
        // The album-list summary count (single-pass `album_track_counts`) must
        // agree with the detail count (`members.len()`), which is computed by a
        // wholly independent path: the regression guard for the O(albums x n) ->
        // O(n) counting change.
        assert_eq!(
            albums[0].track_count, detail.track_count,
            "album-list summary track_count must match the album detail's count"
        );
        assert!(
            q.album(u32::MAX).is_none(),
            "an unknown album key has no detail"
        );
    }

    #[test]
    fn track_detail_resolves_a_path_and_size() {
        let idx = index();
        let q = LibraryQuery::new(&idx);
        let id = idx.track_views()[0].id;
        let detail = q.track(id).expect("track detail for a known id");
        assert_eq!(detail.id, id);
        assert!(detail.path.is_some(), "a local track resolves to a path");
        assert!(detail.file_size.is_some(), "a resolved path has a size");
        assert!(q.track(u32::MAX).is_none(), "an unknown id has no detail");
    }

    #[test]
    fn stats_count_the_catalog_in_one_pass() {
        let idx = index();
        let q = LibraryQuery::new(&idx);
        let views = idx.track_views();
        let stats = q.stats(7);
        assert_eq!(stats.track_count, views.len(), "track count is every view");
        assert!(stats.track_count > 0, "testdata has tracks");
        assert!(
            stats.album_count >= 1 && stats.album_count <= stats.track_count,
            "albums are between 1 and track_count"
        );
        assert!(
            stats.artist_count <= stats.track_count,
            "distinct artists cannot exceed track count"
        );
        assert!(stats.total_duration_secs > 0.0, "real tracks have duration");
        assert_eq!(stats.index_version, 7, "the version is carried through");
    }

    #[test]
    fn folders_lists_the_roots_at_the_top_level() {
        let idx = index();
        let roots = vec![testdata_dir()];
        let entries = list_folder(&roots, None, &idx).expect("top level");
        assert_eq!(entries.len(), 1);
        assert!(entries[0].kind == FolderKind::Dir);
    }

    #[test]
    fn folders_lists_a_directory_within_a_root() {
        let idx = index();
        let roots = vec![testdata_dir()];
        let entries = list_folder(&roots, Some(&testdata_dir()), &idx).expect("list root");
        assert!(!entries.is_empty(), "testdata has children");
    }

    #[test]
    fn folders_rejects_a_path_outside_every_root() {
        let idx = index();
        let roots = vec![testdata_dir()];
        let parent = testdata_dir().parent().unwrap().to_path_buf();
        assert!(matches!(
            list_folder(&roots, Some(&parent), &idx),
            Err(FolderError::Outside)
        ));
    }

    #[test]
    fn folders_rejects_a_dotdot_escape() {
        let idx = index();
        let roots = vec![testdata_dir()];
        let escape = testdata_dir().join("..").join("..");
        assert!(matches!(
            list_folder(&roots, Some(&escape), &idx),
            Err(FolderError::Outside)
        ));
    }

    #[test]
    fn folders_rejects_a_nonexistent_path() {
        let idx = index();
        let roots = vec![testdata_dir()];
        let missing = testdata_dir().join("no-such-subdir-xyz-123");
        assert!(matches!(
            list_folder(&roots, Some(&missing), &idx),
            Err(FolderError::Outside)
        ));
    }
}
