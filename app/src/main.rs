//! Rune UI head for Soul Player, the one desktop UI. Wires
//! `soul_player_host::PlayerHandle` into a Rune `App`: builds the host, autoloads
//! a library from `SOUL_PLAYER_FOLDER`, and folds backend `Tick`/`Queue` events
//! into `State` via `AppHandle::update`. The view is a two-region shell: a
//! fixed-width `views::sidebar` (Library/Settings nav, `views::queue`,
//! `views::player` panel) on the left, and the routed main area, the
//! `views::library` track list or `views::settings`, filling the rest.
#![forbid(unsafe_code)]

#[macro_use]
extern crate rust_i18n;

// Compile-time-embed the translations in `locales/app.yml`; the crate-wide
// `t!("key")` macro then resolves against the current locale (set per the saved
// pref / OS language in `apply_locale`), falling back to English.
i18n!("locales", fallback = "en");

// Install the counting pass-through allocator in the TEST build only, so the 1M
// profiling run (`bench_browse_1m_end_to_end`) can measure allocations per frame and
// prove the per-frame memoization holds. Declaring a `#[global_allocator]` is SAFE;
// only the trait impl (in `alloc-probe`) is `unsafe`, so this crate stays unsafe-free.
#[cfg(test)]
#[global_allocator]
static PROFILE_PROBE: alloc_probe::Counting = alloc_probe::Counting;

use std::path::PathBuf;

use rune::{App, AppSpec, Cx, El, Key, KeyEvent, Titlebar, Tx, Waker, col, el, row};
// Linked only to union parley_engine's `complex-scripts` feature on (see
// Cargo.toml), enables CJK text segmentation. Not called directly.
use parley_engine as _;
use soul_player_host::{
    AlbumUidRef, Band, BandKind, BrowseAxis, Command, DspUnit, EqUnit, Event, FREQ_MAX, FREQ_MIN,
    GAIN_LIMIT_DB, IndexingMode, LoudnessAnalysisMode, MAX_BANDS, PlayState, PlayerHandle, Q_MAX,
    Q_MIN, RepeatMode, ReplayGainMode, SPECTRUM_COLS, ScanProgress, SignalPath, SkippedGroup,
    SourceCodec, SourceFormat, SourceKind, SourceStatus, TrackLoudness, TrackView, WatchUpdate,
    default_bands,
    organize::{self, Strategy},
    remote::{KeyringStore, TokenStore},
};

mod app_location;
#[cfg(test)]
mod arch_tests;
mod config;
mod covers;
#[cfg(test)]
mod i18n_tests;
mod logging;
mod media;
#[cfg(test)]
mod media_bench;
#[cfg(unix)]
mod signal_quit;
mod uninstall;
mod updater;
// Installed on macOS only; compiled everywhere, so its pure item behaviour is
// unit-tested on Linux/Windows CI too and `State` can name its types.
mod macos_menu;
mod media_session;
mod missing;
mod notify;
mod open_files;
mod organize_job;
mod playlists;
mod plural;
mod report;
mod scans;
mod shortcuts;
#[cfg(test)]
mod test_fixtures;
// The tray (Rune `Tray`) has Linux/Windows backends only; macOS uses `macos_menu`.
#[cfg(any(not(target_os = "macos"), test))]
mod systray;
mod theme;
mod ui;
mod update;
mod views;
mod warm;

/// The UI locales shipped besides the English fallback (see `locales/app.yml`).
pub(crate) const LOCALES: &[&str] = &["en", "de", "es", "zh", "cs", "ja"];

/// Resolve a locale preference to a concrete locale code. A supported pref
/// ("de", "zh", …) is used as-is; "system", or anything unsupported, matches
/// the OS language via `sys-locale`, falling back to English.
fn resolve_locale(pref: &str) -> &'static str {
    if let Some(&code) = LOCALES.iter().find(|&&c| c == pref) {
        return code;
    }
    let sys = system_locale();
    let lang = sys.split(['-', '_']).next().unwrap_or("en").to_lowercase();
    LOCALES
        .iter()
        .copied()
        .find(|&c| c == lang.as_str())
        .unwrap_or("en")
}

/// The OS locale tag (`en-US`, `cs-CZ`, ...), empty when unknown.
#[cfg(not(test))]
fn system_locale() -> String {
    sys_locale::get_locale().unwrap_or_default()
}

/// Test builds read the "system" language as English, so a test never renders
/// in the language of the machine it runs on.
#[cfg(test)]
fn system_locale() -> String {
    "en".to_string()
}

/// Point the global `rust_i18n` locale at `pref`'s resolved code, so the next
/// render's `t!` calls translate against it.
fn apply_locale(pref: &str) {
    rust_i18n::set_locale(resolve_locale(pref));
}

/// Switch the UI language (Settings → Language): remember the pref, apply it, and
/// persist. The next frame re-renders in the new locale.
pub(crate) fn set_locale_pref(s: &mut State, pref: &str) {
    s.locale_pref = pref.to_string();
    apply_locale(pref);
    config::save_locale(pref);
    // The menu bar is native, not re-rendered: rebuild it in the new language.
    #[cfg(target_os = "macos")]
    macos_menu::sync(s);
}

/// Which page the main area shows. The sidebar switches it; `view` dispatches on it.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Route {
    /// The landing page (library overview + quick actions).
    Home,
    Library,
    Albums,
    /// An album's detail page; which album is in [`State::open_album`] (a unit
    /// variant keeps `Route: Copy`).
    Album,
    Artists,
    /// An artist's detail page; which artist is in [`State::open_artist`].
    Artist,
    Genres,
    /// A genre's detail page; which genre is in [`State::open_genre`].
    Genre,
    Playlists,
    /// A playlist's detail page; which playlist is in [`State::open_playlist`].
    /// Not yet reachable outside tests and the stub dispatch below: a playlist
    /// row's click (the real `navigate_to(.., Route::Playlist, ..)` call site)
    /// lands in Task 8/9, once `views::playlists::page` has real rows to click.
    #[allow(
        dead_code,
        reason = "constructed by tests until Task 8/9 wires a playlist row's click"
    )]
    Playlist,
    Settings,
}

/// Which album a detail page shows: its identity (`TrackView::album_key`, so two
/// same-title albums are different pages) plus its title, the fallback
/// `views::albums::resolve_album` uses when a rescan re-numbers album ids.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AlbumRef {
    pub key: u32,
    pub name: String,
    /// The album's durable [`AlbumUidRef`] (`source_uid` + stable `album_uid`), when
    /// known. [`views::albums::resolve_album`] resolves by this FIRST, so an open
    /// album page survives a rescan that renumbered the volatile `key`; it falls
    /// back to `key`/`name` when absent (an ephemeral source, or a pre-v9 route).
    pub album: Option<AlbumUidRef>,
}

#[cfg(test)]
impl AlbumRef {
    /// A title-only reference (key 0 never matches a real key, so it resolves by
    /// title), for tests written against album names.
    pub(crate) fn by_name(name: &str) -> Self {
        Self {
            key: 0,
            name: name.to_string(),
            album: None,
        }
    }
}

/// The open fullscreen scans viewer: which album's gallery, and the index (into the
/// role-ordered `ScanModel::items`) of the page being shown. Opened by a grid cell
/// (`open_scans_viewer`); the overlay renders it and the keyboard (`handle_key`) drives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScansViewer {
    pub album: AlbumUidRef,
    pub cur: usize,
    /// Whether the arrow keys wrap past the ends (D3: default `false`, so the ends clamp and
    /// Home/End are the way to jump to the first/last scan). Left reachable for a future toggle.
    pub wrap: bool,
}

/// Open the fullscreen scans viewer at page `cur` of `album`'s gallery.
pub(crate) fn open_scans_viewer(s: &mut State, album: AlbumUidRef, cur: usize) {
    s.scans_viewer = Some(ScansViewer {
        album,
        cur,
        wrap: false,
    });
}

/// Close the fullscreen scans viewer (back to the album page).
pub(crate) fn close_scans_viewer(s: &mut State) {
    s.scans_viewer = None;
}

/// Warm the full-size textures around the viewer's current page: the shown scan and its two
/// immediate neighbours, so Previous/Next (and the keyboard, Task 6) land on a decoded image
/// without a wait. A no-op when the viewer is closed or the album has no scan model. The
/// request keys are shared with the viewer's own `request`, so a warmed neighbour is reused,
/// not re-decoded.
pub(crate) fn prefetch_viewer(s: &State) {
    let Some(v) = s.scans_viewer else {
        return;
    };
    let Some(model) = s.scan_model(&v.album) else {
        return;
    };
    let host = s.host.clone();
    let last = model.items.len().saturating_sub(1);
    for i in [v.cur.saturating_sub(1), v.cur, (v.cur + 1).min(last)] {
        if let Some(item) = model.items.get(i) {
            let _ = s.media.scan_image(
                item,
                v.album,
                &host,
                s.app_handle.clone(),
                media::DisplaySize {
                    px: 2048.0,
                    scale: 2.0,
                },
            );
        }
    }
}

/// Drive the fullscreen scans viewer from the keyboard WHILE IT IS OPEN: the arrows page
/// Previous/Next (clamping at the ends unless `ScansViewer::wrap`), Home/End jump to the first
/// and last scan, and Escape closes the viewer. Each page move warms the new neighbours through
/// [`prefetch_viewer`] so the next step lands on a decoded image. Returns `true` when it consumed
/// the key. A no-op returning `false` when the viewer is closed (so the caller's transport/other
/// handlers still see the key) and for Ctrl-chorded Left/Right (left to the transport's prev/next
/// track). Shared by [`handle_key`] (the app shortcut path) and the overlay's own `El::on_key`,
/// which runs ahead of the modal's focus traversal when one of the viewer controls holds focus,
/// so it is a free function rather than a closure.
pub(crate) fn viewer_key(s: &mut State, key: &Key, ctrl: bool) -> bool {
    let Some(v) = s.scans_viewer else {
        return false;
    };
    let len = s.scan_model(&v.album).map_or(0, |m| m.items.len());
    match key {
        Key::Escape => {
            close_scans_viewer(s);
            true
        }
        Key::Left if !ctrl => {
            if let Some(vv) = s.scans_viewer.as_mut() {
                vv.cur = scans::prev_index(vv.cur, len, v.wrap);
            }
            prefetch_viewer(s);
            true
        }
        Key::Right if !ctrl => {
            if let Some(vv) = s.scans_viewer.as_mut() {
                vv.cur = scans::next_index(vv.cur, len, v.wrap);
            }
            prefetch_viewer(s);
            true
        }
        Key::Home => {
            if let Some(vv) = s.scans_viewer.as_mut() {
                vv.cur = 0;
            }
            prefetch_viewer(s);
            true
        }
        Key::End => {
            if len > 0
                && let Some(vv) = s.scans_viewer.as_mut()
            {
                vv.cur = len - 1;
            }
            prefetch_viewer(s);
            true
        }
        _ => false,
    }
}

/// One entry in the navigation back-stack: a full location (route + which
/// album/artist/genre is open). Pushed by `navigate_to`, restored by `go_back`.
#[derive(Clone, PartialEq)]
pub(crate) struct NavEntry {
    pub route: Route,
    pub open_album: Option<AlbumRef>,
    pub open_artist: Option<String>,
    pub open_genre: Option<String>,
    pub open_playlist: Option<playlists::PlaylistId>,
}

/// The current location as a `NavEntry`.
fn here(s: &State) -> NavEntry {
    NavEntry {
        route: s.route,
        open_album: s.open_album.clone(),
        open_artist: s.open_artist.clone(),
        open_genre: s.open_genre.clone(),
        open_playlist: s.open_playlist,
    }
}

/// Open a detail location, remembering where we were so `go_back` can return. The
/// five "open a detail" interactions (album/artist/genre cards, the Discography
/// card, and the now-playing → album link) route through this.
pub(crate) fn navigate_to(
    s: &mut State,
    route: Route,
    open_album: Option<AlbumRef>,
    open_artist: Option<String>,
    open_genre: Option<String>,
    open_playlist: Option<playlists::PlaylistId>,
) {
    let target = NavEntry {
        route,
        open_album: open_album.clone(),
        open_artist: open_artist.clone(),
        open_genre: open_genre.clone(),
        open_playlist,
    };
    let current = here(s);
    if current != target {
        s.nav_history.push(current);
    }
    s.route = route;
    s.open_album = open_album;
    s.open_artist = open_artist;
    s.open_genre = open_genre;
    s.open_playlist = open_playlist;
    // A fresh visit: the album-detail Scans gallery must re-validate its side set off the UI
    // thread (F-P1), so a side-file-only change since the last visit cannot serve stale.
    s.scan_revalidated.set(false);
    s.mobile_show_content = true;
    // Navigating (a nav click, a card open, the menu's own Go-to-artist/album) closes an
    // open track context menu so it never lingers over the new page.
    s.track_menu = None;
    s.genre_search = rune::TextEdit::new("");
    s.album_search = rune::TextEdit::new("");
    s.artist_search = rune::TextEdit::new("");
    s.albums_filters_open = false;
    s.tracks_sort_open = false;
    s.album_genre_filter.clear();
    // A playlist's inline new/rename/delete-confirm fields are page-scoped
    // ephemeral UI, same as `genre_search` above; reset rather than carried to
    // wherever we land next (including back onto the same detail page via a
    // fresh open).
    s.playlist_new_buf = rune::TextEdit::new("");
    s.playlist_search = rune::TextEdit::new("");
    s.playlists_adding = false;
    s.playlist_renaming = None;
    s.playlist_rename_buf = rune::TextEdit::new("");
    s.playlist_delete_confirm = None;
}

/// The detail back button: pop to the previous location, or, if the stack is
/// empty, fall back to the current page's browse parent so back is never a dead
/// end.
pub(crate) fn go_back(s: &mut State) {
    s.genre_search = rune::TextEdit::new("");
    s.album_search = rune::TextEdit::new("");
    s.artist_search = rune::TextEdit::new("");
    s.albums_filters_open = false;
    s.tracks_sort_open = false;
    s.album_genre_filter.clear();
    // A fresh visit: re-validate the album-detail Scans gallery's side set off-thread (F-P1).
    s.scan_revalidated.set(false);
    s.playlist_new_buf = rune::TextEdit::new("");
    s.playlist_search = rune::TextEdit::new("");
    s.playlists_adding = false;
    s.playlist_renaming = None;
    s.playlist_rename_buf = rune::TextEdit::new("");
    s.playlist_delete_confirm = None;
    if let Some(prev) = s.nav_history.pop() {
        s.route = prev.route;
        s.open_album = prev.open_album;
        s.open_artist = prev.open_artist;
        s.open_genre = prev.open_genre;
        s.open_playlist = prev.open_playlist;
    } else {
        s.route = match s.route {
            Route::Album | Route::Albums => Route::Albums,
            Route::Artist | Route::Artists => Route::Artists,
            Route::Genre | Route::Genres => Route::Genres,
            Route::Playlist | Route::Playlists => Route::Playlists,
            _ => Route::Home,
        };
    }
}

/// Which Settings category the content pane shows, a sub-navigation inside the
/// Settings route, mirroring the original soul-player's settings rail
/// (Appearance / Music Data / Audio / Keyboard / About). Ephemeral UI state (not
/// persisted); defaults to `Appearance` each launch.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum SettingsTab {
    Appearance,
    MusicData,
    Audio,
    Keyboard,
    Updates,
    About,
}

/// The managed-library "Add music → organize" flow as an explicit phase machine,
/// driven entirely by direct state transitions (the pure `organize_*` helpers
/// below) so it is fully headless-testable. `State::organize` holds the current
/// phase (`None` = the flow is idle, no modal). Worker threads do the real work
/// (`organize_job::plan_import`, which calls `organize::plan_with` with the picked
/// folder as source root, then `organize_job::run_apply`) and post their results
/// back through these transitions; this type carries only the UI state machine.
pub(crate) enum OrganizePhase {
    /// Scanning the picked folder and computing the plan (`plan_import`, off-thread).
    Planning,
    /// The plan is ready; the user confirms or cancels before anything is written.
    /// `summary` is computed once from the plan (the modal only renders it).
    Confirm {
        plan: organize::OrganizePlan,
        summary: organize_job::PlanSummary,
    },
    /// The plan is being applied; progress ticks in per finished entry.
    Applying {
        done: usize,
        total: usize,
        current: String,
    },
    /// The run finished; the outcome tally is shown, with the first failures
    /// (`failed`, precomputed from `summary.failed`).
    Done {
        summary: organize::Summary,
        failed: organize_job::FailedPreview,
    },
}

impl OrganizePhase {
    /// The Confirm phase for `plan` (made with the stored `template_id`), with its
    /// summary precomputed.
    pub(crate) fn confirm(plan: organize::OrganizePlan, template_id: &str) -> Self {
        let summary = organize_job::summarize(&plan, template_id);
        OrganizePhase::Confirm { plan, summary }
    }

    /// The Done phase for an apply's `summary`, with its failure list precomputed.
    pub(crate) fn done(summary: organize::Summary) -> Self {
        let failed = organize_job::failed_preview(&summary.failed);
        OrganizePhase::Done { summary, failed }
    }
}

/// A memoized `track id -> library index` map (see [`State::track_positions`]).
type TrackIndexMap = std::rc::Rc<std::collections::HashMap<u32, usize>>;

/// The virtualized Tracks list's memoized `(visible indices, play-context ids)`
/// (see [`State::visible_tracks`]).
type VisibleTracks = (std::rc::Rc<[usize]>, std::rc::Rc<[u32]>);

/// The memoized `visible_genre_tracks` entry: its cache key (library fingerprint,
/// genre name, lowercased query, active loudness sort) paired with the result (see
/// [`State::visible_genre_tracks`]).
type GenreTracksCache = Option<(u64, String, String, Option<LoudnessKey>, VisibleTracks)>;

/// The Albums grid's memoized visible-index cache keyed by
/// `(library fingerprint, lowercased query, genre filter)` (see
/// [`State::visible_albums`]).
type VisibleAlbumsCache = Option<(
    u64,
    String,
    std::collections::BTreeSet<String>,
    std::rc::Rc<[usize]>,
)>;

/// A browse grid's memoized visible-index cache keyed by `(library fingerprint,
/// lowercased query)` (see [`State::visible_artists`] / [`State::visible_genres`]).
type VisibleIndexCache = Option<(u64, String, std::rc::Rc<[usize]>)>;

/// Memoized playlist resolution: `(library_fp, playlist_id, entries_fp, resolved)`
/// (see [`State::resolved_playlist`]).
type ResolvedPlaylistCache = std::cell::RefCell<
    Option<(
        u64,
        soul_player_host::PlaylistId,
        u64,
        std::rc::Rc<soul_player_host::ResolvedPlaylist>,
    )>,
>;

/// Memoized playlist-cover resolution: `(library_fp, playlists_fp, id -> cover ids)`
/// (see [`State::playlist_cover_ids`]).
type PlaylistCoverCache = std::cell::RefCell<
    Option<(
        u64,
        u64,
        std::rc::Rc<std::collections::HashMap<soul_player_host::PlaylistId, std::rc::Rc<[u32]>>>,
    )>,
>;

/// Memoized album page: `(library_fp, album ref, page)` (see [`State::album_page`]).
type AlbumPageCache =
    std::cell::RefCell<Option<(u64, AlbumRef, std::rc::Rc<views::albums::AlbumPage>)>>;

/// Memoized scan (side-image) model: `(side-set digest, album ref, model)` (see
/// [`State::scan_model`]). Keyed on a digest of the album's side-file SET (not the
/// track-only `library_fingerprint`), so a side-file-only change invalidates it; the
/// `None` (no-images) result is cached too, so a per-frame "show the section?" check does
/// not rebuild the model every frame.
type ScanModelCache =
    std::cell::RefCell<Option<(u64, AlbumUidRef, Option<std::rc::Rc<scans::ScanModel>>)>>;

/// Memoized ASYNC scan model for the album-detail VIEW: `(side-set digest, album, model)`,
/// filled off the UI thread by the warmer (F-P1). The digest is computed off-thread (listing
/// an album's side set must not block the UI thread), so the UI thread cannot re-key on it
/// directly; instead each VISIT re-validates: a navigation clears [`State::scan_revalidated`],
/// and the first request of a fresh visit re-lists + re-digests the album's side set off the
/// UI thread (deduped) and rebuilds the model only when the digest moved. Staleness is thus
/// BOUNDED to the last visit, matching the digest-exact sync [`State::scan_model`] intent (a
/// side-file-only change the track-only `library_fingerprint` never reflects); that sync path
/// still backs scenes / commands / tests / the fullscreen viewer.
type ScanModelAsyncCache =
    std::cell::RefCell<Option<(u64, AlbumUidRef, Option<std::rc::Rc<scans::ScanModel>>)>>;

/// The album-detail view's scan-model state (see [`State::scan_model_ready`]):
/// `Pending` while the off-thread build runs (F-P1), else `Ready` with the model (or
/// `None` when the album has no browsable image sides).
pub(crate) enum ScanReady {
    Pending,
    Ready(Option<std::rc::Rc<scans::ScanModel>>),
}

struct State {
    /// Read by the view's command handlers (click-to-play, transport).
    host: PlayerHandle,
    library: Vec<TrackView>,
    /// Memoized library groupings for the browse grids. Grouping the whole
    /// library (`group_albums`/`group_artists`/`group_genres`) is O(n) and was
    /// being done every frame inside the page views, ~260 ms per frame at 100k
    /// tracks, ~2 s at 1M, which is unusable. These cache the result keyed by a
    /// cheap library fingerprint ([`State::library_fingerprint`]) so the grouping
    /// runs only when the library actually changes. Interior mutability
    /// (`RefCell`) so the `&State` views can fill the cache lazily on the first
    /// frame after a change.
    albums_cache: std::cell::RefCell<Option<(u64, std::rc::Rc<[views::albums::Album]>)>>,
    artists_cache: std::cell::RefCell<Option<(u64, std::rc::Rc<[views::artists::Artist]>)>>,
    genres_cache: std::cell::RefCell<Option<(u64, std::rc::Rc<[views::genres::Genre]>)>>,
    /// The open Artist detail page's discography (its tracks grouped into albums,
    /// chronologically sorted), memoized by (library fingerprint, artist name,
    /// album-year source). The artist detail otherwise CLONED every one of the
    /// artist's `TrackView`s into a scratch Vec and re-grouped them into albums EVERY
    /// frame (a prolific artist = thousands of clones + a regroup per frame).
    /// Recomputed only when the library, the open artist, or the year source changes.
    #[allow(clippy::type_complexity)]
    artist_discography_cache: std::cell::RefCell<
        Option<(
            u64,
            String,
            crate::config::AlbumYearSource,
            std::rc::Rc<[views::albums::Album]>,
        )>,
    >,
    /// The open album page's content (members, disc sections, play list),
    /// memoized by (library fingerprint, album ref). `album_detail` otherwise
    /// re-resolved every member and rebuilt the tracklist EVERY frame.
    album_page_cache: AlbumPageCache,
    /// The open album's scan (side-image) model, memoized by (side-set digest, album
    /// ref). Lazily filled by [`State::scan_model`]; consumed by the scans gallery
    /// section + viewer (Phase 1 Tasks 4-6).
    #[allow(dead_code)] // read by `scan_model`, whose callers land in Tasks 4-6
    scan_model_cache: ScanModelCache,
    /// The album-detail view's off-thread scan model (see [`ScanModelAsyncCache`] and
    /// [`State::scan_model_ready`]). Filled by the warmer so the first album-detail
    /// paint shows the tracklist immediately and the Scans section streams in.
    scan_model_async_cache: ScanModelAsyncCache,
    /// Whether [`State::scan_model_async_cache`] has been re-validated since the last
    /// navigation (the F-P1 staleness fix). Cleared by [`navigate_to`] / [`go_back`] so the
    /// first album-detail request of a fresh visit re-lists the album's side set off the UI
    /// thread and rebuilds the cached model when its digest moved; set once that lands.
    scan_revalidated: std::cell::Cell<bool>,
    /// A shared `Rc` snapshot of the library for the virtualized Tracks list, so its
    /// per-row closures index the track data by `Rc` instead of CLONING every
    /// visible track every frame, a million clones/frame otherwise. Rebuilt only
    /// when the library changes (keyed by the same fingerprint as the groupings).
    library_rc_cache: std::cell::RefCell<Option<(u64, std::rc::Rc<[TrackView]>)>>,
    /// A `Send` `Arc` snapshot of the library for the off-thread warm builders (the
    /// `Rc` snapshot above is `!Send`). Rebuilt only when the library changes (same
    /// fingerprint key), so a warm build borrows nothing from `State` and the snapshot
    /// copy is paid once per change, off any per-frame path.
    library_arc_cache: std::cell::RefCell<Option<(u64, std::sync::Arc<[TrackView]>)>>,
    /// The off-UI-thread builder for the cold first-visit models (album/artist
    /// groupings, playlist resolution, album scan model). See [`warm::Warmer`]. Wired
    /// in `setup_art`; unwired in headless tests, where the `*_ready` accessors build
    /// synchronously instead.
    warmer: warm::Warmer,
    /// A memoized `track id -> library index` map so [`State::track`] (and the
    /// detail pages) resolve a track in O(1) instead of an O(n) `library.iter().find`,
    /// that linear scan, run per queue row and per now-playing lookup, was ~150M
    /// scans/frame at a million tracks. Rebuilt only when the library changes.
    track_index_cache: std::cell::RefCell<Option<(u64, TrackIndexMap)>>,
    /// The virtualized Tracks list's `(visible indices, play-context ids)`,
    /// memoized by the library fingerprint AND the lowercased search query.
    /// `track_list` otherwise re-filtered the WHOLE library every frame (O(n) per
    /// frame during a search, ~1M `track_matches`/frame at a million tracks) and
    /// built a million-element index Vec per frame even with no query. Recomputed
    /// only when the library or the query changes.
    visible_tracks_cache: std::cell::RefCell<Option<(u64, String, VisibleTracks)>>,
    /// The open Genre detail page's filtered track list `(library indices, ids)`,
    /// memoized by (library fingerprint, genre name, lowercased query). The genre
    /// detail otherwise re-filtered and re-collected the genre's whole id list EVERY
    /// frame (and, with a search active, ran `track_matches` over every track in the
    /// genre each frame, ~most of the library for a genre like "Rock"). Recomputed
    /// only when the library, the open genre, or the query changes.
    visible_genre_tracks_cache: std::cell::RefCell<GenreTracksCache>,
    /// The Albums grid's visible album indices, memoized by (library fingerprint,
    /// lowercased query, genre filter). The genre/search filter otherwise rebuilt
    /// its index Vec, allocating a lowercased `String` per album, EVERY frame over
    /// the (up to hundreds of thousands) grouped albums. Recomputed only when the
    /// library, the query, or the genre filter changes.
    visible_albums_cache: std::cell::RefCell<VisibleAlbumsCache>,
    /// The Albums Filters panel's genre-chip set, memoized by the library
    /// fingerprint. The chip row otherwise re-scanned the WHOLE library (every
    /// track's genre, sorted + deduped) every frame while the panel was open.
    album_genre_set_cache: std::cell::RefCell<Option<(u64, std::rc::Rc<[String]>)>>,
    /// The Artists grid's visible-artist indices, memoized by (library fingerprint,
    /// lowercased query). Same per-frame `to_lowercase`-per-artist cost the Albums
    /// grid had; recomputed only when the library or the query changes.
    visible_artists_cache: std::cell::RefCell<VisibleIndexCache>,
    /// The Genres grid's visible-genre indices, memoized by (library fingerprint,
    /// lowercased query).
    visible_genres_cache: std::cell::RefCell<VisibleIndexCache>,
    /// The current playlist's resolution against the live library (per-entry
    /// availability, the available play context, total duration), memoized by
    /// (library fingerprint, playlist id, entries fingerprint). Resolving rebuilds a
    /// whole-catalog locator map (O(library)), which the detail page otherwise paid
    /// EVERY frame; recomputed only when the library or the playlist changes.
    resolved_playlist_cache: ResolvedPlaylistCache,
    /// Every playlist's resolved cover track ids, memoized by (library fingerprint,
    /// playlists fingerprint). The Playlists LIST grid otherwise rebuilt a full
    /// catalog locator map PER CARD PER FRAME (`host.resolve_locators` inside
    /// `playlist_cover`); this resolves all covers in ONE pass per change, so a card
    /// is a lookup per frame.
    playlist_cover_cache: PlaylistCoverCache,
    /// User-created playlists, loaded from the on-disk store at startup
    /// ([`playlists::PlaylistStore::load`]). Every mutation
    /// (create/rename/delete/reorder) persists through the store itself.
    playlists: playlists::PlaylistStore,
    /// User-uploaded custom covers for artists/albums (the old app's "Edit
    /// Artwork"), loaded from `<config>/covers` at startup. A set cover wins
    /// over the generated/embedded art everywhere that artist/album appears
    /// (grid cards + detail heroes). Mirrors the playlist custom-cover store.
    covers: covers::CoverStore,
    /// The text buffer the Playlists list page's inline "New playlist" field
    /// draws and the user types into. Confirming (Enter or the button)
    /// creates a playlist named by the trimmed text and resets this buffer;
    /// a blank/whitespace-only name is a no-op. Also reset when
    /// `navigate_to`/`go_back`/sidebar nav leaves the page, so stale text never
    /// resurfaces. One dedicated buffer per inline editor, like
    /// `dsp_rename_buf`/`remote_url_buf`.
    playlist_new_buf: rune::TextEdit,
    /// The Playlists grid's in-page search box (ephemeral): filters the grid by
    /// playlist name. Same convention as `album_search`/`genre_search`, reset
    /// whenever we navigate (see [`navigate_to`]/[`go_back`]).
    playlist_search: rune::TextEdit,
    /// Whether the Playlists page's inline "New playlist" name field is revealed
    /// (toggled by the top bar's New-playlist button). Page-scoped ephemeral UI,
    /// reset on nav like `playlist_new_buf`; confirming a new playlist navigates
    /// away, which clears it.
    playlists_adding: bool,
    /// Which playlist's inline rename field (on its detail page) is open, or
    /// `None`. Mirrors `dsp_rename`; its buffer is `playlist_rename_buf`. Reset
    /// (not committed) on cancel and whenever `navigate_to`/`go_back` leaves the
    /// current location, so a stale buffer never resurfaces on the next visit
    /// (the same page-scoped reset `playlist_new_buf` gets).
    playlist_renaming: Option<playlists::PlaylistId>,
    /// The text buffer the inline playlist-rename editor draws. Seeded from the
    /// playlist's current name when a rename opens; ignored while
    /// `playlist_renaming` is `None`.
    playlist_rename_buf: rune::TextEdit,
    /// Which playlist's delete action is pending the confirm step (its detail
    /// page shows "Delete this playlist?" plus Delete/Cancel in place of the
    /// Rename/Delete icons), or `None`. A single stray click never deletes.
    /// Reset the same way as `playlist_renaming`.
    playlist_delete_confirm: Option<playlists::PlaylistId>,
    /// The track ids pending an "Add to playlist" pick, or empty (closed). A
    /// single id is the usual track-level add; several ids come from an album or
    /// artist card's menu, which adds the whole set. A non-empty vec opens
    /// `views::add_to_playlist::overlay`, mounted at the window root like
    /// `signal_path_open`/`remote_health_open`: it survives a route change (a
    /// global action, not a page-local widget) and is reset only by
    /// `open_add_to_playlist`(`_many`)/`close_add_to_playlist`.
    add_to_playlist_for: Vec<u32>,
    /// The open track context menu (`views::track_menu`), or `None` when closed. A
    /// window-root overlay like `add_to_playlist_for`, set by the row's ⋯ button and
    /// right-click, cleared by a pick / outside press / Escape.
    track_menu: Option<views::track_menu::TrackMenu>,
    /// The overlay's inline "New playlist..." field, bound the same way
    /// `playlist_new_buf` binds the Playlists page's own field.
    add_to_playlist_buf: rune::TextEdit,
    /// The overlay's "Search playlists..." filter box, narrowing the
    /// membership list by name. Reset alongside the pending track so the
    /// overlay always opens with an empty filter.
    add_to_playlist_search: rune::TextEdit,
    /// The in-progress "Edit Artwork" crop (the old app's cover-crop step), or
    /// `None` (closed). `Some` opens `views::artwork_crop::overlay`, mounted at
    /// the window root like `add_to_playlist_for`: it carries the picked source
    /// image plus the live pan/zoom, and confirming crops + stores it as the
    /// target album/artist's custom cover (non-destructively). Reset only by
    /// `edit_artwork_control`'s pick and `close_artwork_crop`.
    artwork_crop: Option<crate::views::detail_page::ArtworkCrop>,
    /// The "Edit Artwork" MANAGE dialogue (the old app's 'select' state), or
    /// `None` (closed). `Some(target)` is opened by the hero's pencil control and
    /// offers Change (pick an image -> the crop step) and, when a custom cover is
    /// already set, Delete. `artwork_edit` and `artwork_crop` are never both
    /// `Some`: Change clears this and sets `artwork_crop`.
    artwork_edit: Option<crate::views::detail_page::ArtworkTarget>,
    now_playing_id: Option<u32>,
    position_secs: f64,
    duration_secs: f64,
    playing: bool,
    /// Whether the window is maximized (or full screen), so the title bar can
    /// show the RESTORE glyph in place of maximize, the same swap Windows
    /// makes on its native caption button.
    ///
    /// Mirrored into `State` rather than read from the window inside the view:
    /// a view runs on every frame and must stay pure, and the authoritative
    /// answer is an OS query behind a mutex. `sync_window_maximized` refreshes
    /// it from the live window each frame instead.
    maximized: bool,
    /// The backend's full three-way playback state, as `Tick` reports it.
    ///
    /// `playing` is the bool the UI draws from (play icon vs pause icon), but it
    /// collapses Paused and Stopped into the same `false`. The OS media session
    /// has to tell them apart, MPRIS has a distinct `Stopped` status, and
    /// reporting `Paused` after a Stop is a spec violation a Linux desktop's
    /// lock screen shows, so the unreduced state is kept alongside it.
    play_state: PlayState,
    volume: f32,
    /// Whether the output is muted, mirrored from `Tick.muted`. The backend owns
    /// the mute state and the pre-mute level; the UI just sends `ToggleMute` and
    /// reflects this flag.
    muted: bool,
    shuffle: bool,
    repeat: RepeatMode,
    /// The manual queue ("Next in queue"): tracks the user queued via
    /// `PlayNext`/`Enqueue`, in play order. Reorderable and removable.
    up_next: Vec<u32>,
    /// The real upcoming CONTEXT tracks (shuffle-correct) after the manual queue,
    /// from the backend's `QueueState`, the "Next from <context>" band. This
    /// replaces the old synthesis from `library` order (wrong under shuffle).
    context_ids: Vec<u32>,
    /// Transient drag-reorder state for the Up-Next band: `Some((from, to))` while
    /// a row is being dragged, `None` at rest. Drives the drop indicator; the
    /// commit (`Command::MoveInQueue`) fires on release.
    queue_drag: Option<(usize, usize)>,
    context_pos: u32,
    context_len: u32,
    /// The current track's decode→output chain (source/rate/bits/ReplayGain/
    /// resample), from the backend's `Event::SignalPath`. `None` when nothing
    /// plays. Rendered as the now-playing signal-path line.
    signal_path: Option<SignalPath>,
    /// Whether the expanded signal-path panel (the stage-by-stage view) is open,
    /// toggled by pressing the now-playing signal-path line.
    signal_path_open: bool,
    /// Current page (Library vs Settings).
    route: Route,
    /// The album whose detail page is open (identity + title fallback), when
    /// `route == Route::Album`. Set from an album card's body click.
    open_album: Option<AlbumRef>,
    /// Which artist's detail page is showing, when `route == Route::Artist`.
    /// Set from an artist card's body click.
    open_artist: Option<String>,
    /// Which genre's detail page is showing, when `route == Route::Genre`.
    /// Set from a genre row's click.
    open_genre: Option<String>,
    /// Which playlist's detail page is showing, when `route == Route::Playlist`.
    /// Like `open_album` (an [`AlbumRef`]: album identity plus title) and unlike
    /// `open_artist`/`open_genre` (keyed by display name), this is the playlist's
    /// stable [`playlists::PlaylistId`]: a playlist has no natural unique name, so
    /// the id is the only durable key.
    /// Set from a playlist row's click.
    open_playlist: Option<playlists::PlaylistId>,
    /// The navigation back-stack (ephemeral): locations behind the current one, so
    /// a detail's back button returns to where you came from rather than a
    /// hardcoded parent. Pushed by [`navigate_to`], popped by [`go_back`]; cleared
    /// by a top-level sidebar nav.
    nav_history: Vec<NavEntry>,
    /// Artist-page Discography view mode (ephemeral): `false` = album-card grid
    /// (default), `true` = compact row list. Toggled by the grid/list buttons.
    discography_list: bool,
    /// The Genre-detail in-page search box (ephemeral): filters the open genre's
    /// track list. Separate from the library search so the two never cross over;
    /// reset whenever we navigate (see [`navigate_to`]/[`go_back`]).
    genre_search: rune::TextEdit,
    /// The Albums grid's in-page search box (ephemeral): filters the grid by
    /// album name or artist. Same convention as `genre_search`, reset whenever
    /// we navigate (see [`navigate_to`]/[`go_back`]).
    album_search: rune::TextEdit,
    /// Whether the Albums page's genre-Filters chip row is expanded.
    albums_filters_open: bool,
    /// Whether the Tracks page's sort-pill bar is revealed (the "Sort" toggle in
    /// its top bar). Closed by default + on nav, so Tracks opens clean.
    tracks_sort_open: bool,
    /// Genres selected in the Albums page's Filters (empty = no genre filter).
    album_genre_filter: std::collections::BTreeSet<String>,
    /// The Artists grid's in-page search box (ephemeral): filters the grid by
    /// artist name. Same convention as `genre_search`, reset whenever we
    /// navigate (see [`navigate_to`]/[`go_back`]).
    artist_search: rune::TextEdit,
    /// Whether the artist detail's "Top Songs" section is expanded past the first
    /// five (toggled by its Show more/less link). Reset when a new artist opens.
    artist_top_expanded: bool,
    /// Which Settings category the content pane shows (ephemeral; defaults to
    /// `Appearance`). Switched by the settings page's own category rail.
    settings_tab: SettingsTab,
    /// Selected theme (persisted): `system` | `day` | `night` | a custom id.
    active_theme: String,
    /// User-created themes, loaded from `<config>/soul-player/themes/*.json`.
    custom_themes: Vec<theme::ThemeSpec>,
    /// Feedback from the last theme import (errors or low-contrast warnings),
    /// shown as a banner under the theme grid. Cleared on the next selection.
    theme_feedback: Option<theme::ValidationResult>,
    /// The custom theme id whose Delete is awaiting confirmation (its card shows
    /// Confirm/Cancel instead of the normal actions).
    theme_delete_confirm: Option<String>,
    /// The open theme editor (New or Edit), if any.
    theme_editor: Option<ThemeEditState>,
    /// The editor's name input buffer.
    theme_name_buf: rune::TextEdit,
    /// The shared hex input buffer for whichever token row is being edited.
    theme_edit_buf: rune::TextEdit,
    /// Which token (0..13, in `theme::TOKEN_NAMES` order) has the colour picker
    /// open. `None` when no picker is open.
    theme_edit_token: Option<usize>,
    /// The picker's working HSV `[hue 0..360, sat 0..1, val 0..1]` for the open
    /// token. Kept alongside the hex so the hue survives a greyscale stop (where
    /// hue is otherwise undefined) and the sliders don't snap. `None` when the
    /// picker is closed; seeded from the token's hex when it opens.
    theme_edit_hsv: Option<[f32; 3]>,
    /// Which date an album's "year" is read from (persisted): the original
    /// first-release date, or this particular release's own date. Consumed by
    /// the library/discography display and sort.
    album_year: config::AlbumYearSource,
    /// Whether the library track list shows the per-track loudness columns (DR + LUFS)
    /// and their sort pills. User preference (Settings -> Appearance), persisted.
    show_loudness_columns: bool,
    /// Settings -> Behavior: when the window is closed, keep running in the system tray
    /// (still playing) instead of quitting. Persisted; drives [`close_action`] in `on_close`.
    minimize_to_tray: bool,
    /// Whether the one-time "still running in the tray" hint has been shown (persisted),
    /// so it never repeats across sessions.
    tray_hint_seen: bool,
    /// Runtime-only: set when the window hides to the tray for the first time, so the
    /// one-time "minimized to tray" toast (`views::toast`) shows the next time the window is
    /// visible. Not persisted (the persisted `tray_hint_seen` gates re-arming).
    tray_hint_pending: bool,
    /// The update version whose "update available" toast the user dismissed, so it is not
    /// re-raised for the SAME version (a newer one re-raises it). Runtime-only.
    update_toast_dismissed: Option<String>,
    /// Which baked axis the library list is ordered by.
    sort_axis: BrowseAxis,
    /// An optional client-side loudness sort layered over `sort_axis` (DR or Integrated
    /// LUFS). `None` = the plain baked-axis order. Loudness is joined from the live cache,
    /// not a baked axis, so this sort runs in memory and is re-applied on each refresh.
    loudness_sort: Option<LoudnessKey>,
    /// Set when a `TrackLoudnessAnalyzed` event arrives; the next Tick re-fetches the library
    /// so the loudness/DR column fills in, coalescing a sweep's event burst.
    loudness_dirty: bool,
    /// The background loudness sweep's remaining work (from `Tick.analysis_pending`), shown as
    /// an "Analyzing N tracks" line in the Settings loudness section while > 0.
    analysis_pending: u32,
    /// The configured sources with their per-source status (from the host),
    /// rendered by Settings → Sources: each carries its path, enabled flag,
    /// current availability (an unreachable root shows "offline"), and track count.
    /// A `Remote` source's entry also carries its last-probed [`RemoteHealth`]
    /// (latency/version/online/last-checked), kept fresh by the periodic poller
    /// spawned in `main` plus an on-demand refresh (see [`refresh_remote_health`]).
    sources: Vec<SourceStatus>,
    /// Whether a remote-health refresh (the periodic poller or an on-demand one
    /// from opening Settings → Music Data) is in flight on a background thread.
    /// Guards against two overlapping probes, see [`refresh_remote_health`].
    remote_health_refreshing: bool,
    /// Whether the title-bar remote-health popover is open, toggled by
    /// pressing the title-bar indicator (`views::titlebar::remote_health_indicator`),
    /// closed by an outside press/Escape (`El::modal`) or the popover's own
    /// "Open sources settings" action. Ephemeral; mirrors `signal_path_open`.
    remote_health_open: bool,
    /// The grouped, selectable Missing files model (every vanished track across
    /// every source), rebuilt from `host.ghosts()` on each [`apply_watch`]. The
    /// Sources "Missing files" card and its review sub-view render from it;
    /// relink/purge mutate it and the host. Pure ([`crate::missing`]), so a
    /// snapshot scene seeds it directly without a scan.
    missing: missing::MissingFilesModel,
    /// Whether the Missing files review sub-view (an overlay over the Sources
    /// page) is open. Ephemeral; the card's "Review" action opens it.
    settings_missing_open: bool,
    /// A localized message for the last relink attempt that was refused (a file
    /// outside the source, an unreadable pick, a failed save, …), shown in the
    /// review sub-view until the next action. `None` when the last relink
    /// succeeded or none has been tried.
    missing_error: Option<String>,
    /// A transient "N files missing" notice for the Sources page, set from the
    /// host's [`Event::TracksMissing`] when a rescan finds files that vanished
    /// (`(root, count)`; `root` is kept for the Task 9 "Review" action). Cleared on
    /// the next Sources refresh ([`apply_watch`]) so it reads as a notice about the
    /// *last* scan, not a permanent banner.
    missing_notice: Option<(PathBuf, usize)>,
    /// A transient "N missing files found again" notice, set from the host's
    /// [`Event::TracksRelinked`] when a rescan matched ghosts back to a path.
    /// Same last-scan lifecycle as [`missing_notice`](Self::missing_notice).
    found_again_notice: Option<(PathBuf, usize)>,
    /// A one-time "library identity for %{name} was rebuilt" notice for the Sources
    /// page, set from the host's [`Event::LibraryIdentityRebuilt`] when a root's
    /// durable identity was lost and a cold scan minted a new `source_uid`. Holds
    /// the re-minted root (its display name fills the notice). Shown once (the host
    /// fires the event exactly once per reset) and cleared on the next scan with no
    /// reset. Distinct from the transient missing notices: this one survives the
    /// [`apply_watch`] of the scan that set it (the event lands *before* that
    /// apply), the re-attach having already run.
    ///
    /// Global, not per-root: two concurrent resets of DIFFERENT roots in one scan
    /// would show only the last one's name in the notice. Harmless for the data,
    /// the re-attach (below) runs over the WHOLE live library, so every reset root
    /// is re-attached regardless of which name the notice shows.
    identity_rebuilt_notice: Option<PathBuf>,
    /// Set by the same [`Event::LibraryIdentityRebuilt`] and consumed by the next
    /// [`apply_watch`]: the trigger to re-attach user data (playlists + covers) to
    /// the fresh identity by file path, against the freshly published library. A
    /// one-shot so a normal rescan never re-attaches (which would, e.g., resurrect
    /// a cleared cover from the `covers/index.tsv` hint). Global, not per-root: one
    /// flag re-attaches the whole library, so concurrent multi-root resets coalesce.
    identity_reset_pending: bool,
    /// What the most recent scan passed over, for the Sources page: the source
    /// root and the per-extension groups with their reason, from the host's
    /// [`Event::TracksSkipped`]. `None` when the last scan imported everything it
    /// found. Cleared on the next Sources refresh ([`apply_watch`]) so it reads as
    /// a notice about the *last* scan rather than a permanent banner.
    skip_notice: Option<(PathBuf, Vec<SkippedGroup>)>,
    /// Set when the user hit the configured-source cap (`soul_player_host::MAX_SOURCES`) while
    /// trying to add another source: the Sources page shows a notice instead of opening the add
    /// menu (a 17th source would panic the scan). Cleared when the source set changes
    /// (`apply_watch`), e.g. after removing one.
    source_limit_notice: bool,
    /// A "couldn't play that track" banner (from the host's [`Event::PlaybackFailed`]): the
    /// user asked to play something that failed to start, so playback produced silence. Set
    /// from the event, auto-cleared when a track actually plays (a Playing `Tick`), and
    /// dismissable by clicking the banner. `None` when the last track-start succeeded.
    playback_notice: Option<PlaybackNotice>,
    /// Whether the Remote server connect form is open (Settings → Add Source →
    /// Remote server). Opened by `open_remote_form` (which also closes the
    /// add-source menu), closed by Cancel/Escape/a successful connect.
    remote_form_open: bool,
    /// The connect form's server-URL buffer. Follows the `dsp_rename_buf`
    /// lifecycle: a fresh, empty, focused buffer when the form opens; read
    /// (trimmed) on Connect; ignored while the form is closed. There is no
    /// username/password buffer, the login itself happens in the system
    /// browser (OAuth), so the app never holds a password.
    remote_url_buf: rune::TextEdit,
    /// The most recent connect attempt's failure message (the host's
    /// `anyhow::Error`, rendered), shown inline in the form. `None` when the
    /// form is closed, just opened, or the last attempt succeeded.
    remote_error: Option<String>,
    /// Whether a connect attempt is in flight on the background thread
    /// `connect_remote_source` spawns (waiting on the browser round-trip).
    /// Disables the Connect button and switches the form to a "waiting for
    /// your browser" status line while `true`. Cleared when the thread's
    /// result lands back on the UI thread via `AppHandle::update`.
    remote_connecting: bool,
    /// Every remote URL persisted via `config::save_remote` (seeded from
    /// `config::load_remotes()` by [`reconnect_remotes_on_startup`], kept in
    /// step by a successful connect/[`disconnect_remote_source`]). Used by
    /// `views::settings::merged_source_rows` (Inc 6) to render an offline row
    /// for a configured remote that has no live entry in `sources`, one
    /// that failed to reconnect at launch, or is still mid-reconnect, so it
    /// never silently vanishes from the Sources list.
    remote_urls: Vec<String>,
    /// URLs currently mid a manual reconnect/re-sync attempt, started by
    /// [`reconnect_remote_now`] (an offline row's Reconnect action, or a
    /// connected row's "update available" Sync-now action). Drives that
    /// row's transient "reconnecting…" state; cleared whichever way the
    /// attempt ends. A url present here is guarded against a second
    /// concurrent attempt.
    remote_reconnecting: Vec<String>,
    /// The `index_version` each remote was last actually synced at, the
    /// Inc 6 "update available" cue's baseline. A health probe only fills a
    /// MISSING entry (the first reading after a connect establishes the
    /// baseline); only a real sync, a connect, or [`reconnect_remote_now`]
    /// succeeding, overwrites it (see `record_synced_index` /
    /// `seed_synced_baseline`). `views::settings::remote_update_available`
    /// compares this against the live health's `index_version` to decide
    /// whether a re-sync would pick up fresh tracks.
    remote_synced_index: std::collections::HashMap<String, u64>,
    /// The library indexing-speed mode (persisted), rendered by Settings → Sources.
    /// Drives how much parallelism the scanner uses; `Automatic` follows CPU load.
    indexing_mode: IndexingMode,
    /// How the background loudness sweep runs (persisted): Off / Throttled / Full. Drives the
    /// scan-time Tier-2 analysis that fills the library loudness/DR column; Throttled yields
    /// to active playback so it never causes dropouts.
    loudness_mode: LoudnessAnalysisMode,
    /// Live progress of a running library scan (from the host's `on_scan_progress`),
    /// rendered as the title-bar activity widget. `None` when no scan is in flight;
    /// set per tick while an off-UI-thread scan runs and cleared on the completing
    /// [`apply_watch`]. Only off-thread scans (the live watcher, a threaded add)
    /// animate it, a scan that blocks the UI thread fills it in one step at the end.
    scan_progress: Option<ScanProgress>,
    /// Free-running phase (seconds) advancing while `scan_progress` is `Some`, driven
    /// by the per-frame poll; the activity icon's pulse is a function of it.
    scan_anim: f32,
    /// The chosen output device (persisted), rendered by Settings → Output;
    /// `None` = follow the system default. Applies to the next playback session.
    output_device: Option<String>,
    /// The output devices enumerated from the host, the picker's choices. Enumerated
    /// OFF the UI thread (cpal's WASAPI enumeration can take seconds on a Bluetooth-heavy
    /// system) and refreshed on a loop, so this starts seeded with just the selected device
    /// and fills in once the first enumeration lands.
    output_devices: Vec<String>,
    /// True until the first off-thread device enumeration has landed, the picker shows a
    /// "scanning" row instead of an empty/"none" state while the (possibly multi-second)
    /// enumeration is still in flight, so the list never looks mistakenly empty.
    output_devices_loading: bool,
    /// How each output device is connected (AirPlay / Bluetooth / USB …), filled in
    /// off the UI thread after startup (macOS; empty elsewhere), lets the picker flag
    /// devices that can never be bit-perfect before the user picks one.
    output_transports:
        std::collections::HashMap<String, soul_player_host::device_transport::Transport>,
    /// Files the OS asked us to open that weren't in the library yet: held while their
    /// folders are added and scanned, then played (`open_files`).
    pending_open: Vec<PathBuf>,
    /// The restored library's first scan hasn't landed yet. Files opened meanwhile wait in
    /// `pending_open` (their track ids would be resolved against a library that's about to
    /// be replaced) and are opened when it lands (`apply_startup_scan`).
    startup_scan_pending: bool,
    /// The incomplete sources last logged as deferring the retirement of legacy
    /// title-keyed covers (see [`deferral_changed`]); empty when nothing waits.
    cover_retirement_waiting: Vec<String>,
    /// Whether **exclusive** (bit-perfect) output is requested (persisted), rendered
    /// as a toggle in Settings → Output. Applies to the next playback session; the
    /// device may fall back to shared if it can't open exclusive (reflected live in
    /// the signal path's Exclusive stage).
    exclusive: bool,
    /// Whether **strict** exclusive (exclusive-or-stop) is requested (persisted). With
    /// `exclusive`, the next session won't fall back to shared if exclusive can't open,
    /// playback stops instead (the purist stance). Only meaningful when `exclusive`.
    exclusive_strict: bool,
    /// ReplayGain normalization mode (persisted), rendered by Settings →
    /// ReplayGain; `Off` = no normalization.
    replaygain_mode: ReplayGainMode,
    /// ReplayGain preamp in dB (persisted), a constant offset on top of the mode's
    /// gain. Rendered as a slider in Settings → ReplayGain.
    replaygain_preamp: f32,
    /// Saved audio profiles: each a named snapshot of the whole DSP chain, with one
    /// active. The *active* one's chain is the live `dsp_units`; editing writes back
    /// through to it (auto-save). The set, its switching and the exchange format all
    /// live in the shared `soul-audio-dsp` crate (reused by the DAP); this holds one and
    /// wraps each mutation with persist + engine-push. Always non-empty.
    profile_set: soul_player_host::ProfileSet,
    /// Which profile's name is being renamed inline (the Rename button opens a text
    /// field over the switcher), or `None`. Mirrors `dsp_rename`; its buffer is
    /// `profile_rename_buf`.
    profile_rename: Option<usize>,
    /// The text buffer the inline profile-rename editor draws. Seeded from the
    /// profile's current name when a rename opens; ignored while `profile_rename`
    /// is `None`.
    profile_rename_buf: rune::TextEdit,
    /// The DSP chain (persisted): an ordered list of typed DSP units (EQ is the only
    /// kind today); the signal flows through them in order. This is the active
    /// profile's chain, `apply_dsp` writes it back into `profiles[active_profile]`.
    /// Rendered as the reorderable unit list in the Settings → Audio DSP/EQ card.
    dsp_units: Vec<DspUnit>,
    /// Per-unit card expand/collapse flags, parallel to `dsp_units` (same length,
    /// same order). `true` = that unit's card is open (its preamp + response graph +
    /// band table show). Every `dsp_units` mutator keeps it in sync; the first card
    /// starts open. Every EQ mutator takes an explicit unit index, each card passes
    /// its own position `i`.
    dsp_expanded: Vec<bool>,
    /// Per-unit band-table expand flags, parallel to `dsp_units`. `true` = the band
    /// list under that unit's graph is shown; `false` collapses it to just its header.
    /// Kept in sync alongside `dsp_expanded`; defaults open.
    eq_bands_expanded: Vec<bool>,
    /// In-flight unit-list reorder drag: `(from, to)` indices, or `None`.
    dsp_drag: Option<(usize, usize)>,
    /// In-flight playlist-entry reorder drag: `(from, to)` entry indices while a
    /// detail-row grip is dragged, or `None`. Committed via `move_entry` on
    /// release. Mirrors `dsp_drag`.
    playlist_drag: Option<(usize, usize)>,
    /// In-flight EQ-graph node drag: `(unit, band, band state at press)`, so the
    /// drag applies absolutely from the press point. `None` when not dragging.
    eq_drag: Option<(usize, usize, Band)>,
    /// The `(unit, band)` whose handle is selected/focused (shows its per-band curve
    /// + a readout). `None` when nothing is selected.
    eq_selected: Option<(usize, usize)>,
    /// Which DSP unit's card is "active" (armed): the unit index, or `None`. A card is
    /// armed by clicking into it and disarmed by clicking outside (or its pencil
    /// toggle). Only an armed card's node / number-box WHEEL gestures adjust values;
    /// over an unarmed card the wheel falls through to the page scroll, so scrolling
    /// past the EQ never changes a value by accident. Shifted/cleared alongside the
    /// other `dsp_*` indices when units are removed or reordered.
    dsp_active: Option<usize>,
    /// In-flight Ableton-style number-box drag in the band table: `(unit, band,
    /// which number, the value at the press)`, so the vertical drag applies
    /// absolutely from the press point. `None` when not dragging a number.
    eq_num_drag: Option<(usize, usize, NumField, f32)>,
    /// Which band-table number is being typed into (double-click a value to open an
    /// inline text field): `(unit, band, which number)`, or `None`. The buffer it
    /// edits is `eq_edit_buf` (kept separate so the field's `on_edit` accessor always
    /// has a live `TextEdit` to return, even the frame the edit closes).
    eq_edit: Option<(usize, usize, NumField)>,
    /// The text buffer the inline number editor draws and the user types into. Reset
    /// to the current value when an edit opens; ignored while `eq_edit` is `None`.
    eq_edit_buf: rune::TextEdit,
    /// Which DSP unit's title is being renamed (double-click a card title to open an
    /// inline text field): the unit index, or `None`. The buffer it edits is
    /// `dsp_rename_buf` (kept separate, like `eq_edit`/`eq_edit_buf`, so the field's
    /// `on_edit` accessor always has a live `TextEdit` even the frame the edit closes).
    dsp_rename: Option<usize>,
    /// The text buffer the inline rename editor draws and the user types into. Seeded
    /// from the unit's current name when a rename opens; ignored while `dsp_rename`
    /// is `None`.
    dsp_rename_buf: rune::TextEdit,
    /// Accumulated wheel travel over a band-table number box, so a trackpad's many
    /// small `precise` deltas add up to discrete steps (a notched mouse wheel still
    /// steps once per detent). Self-draining; no reset needed.
    eq_wheel_accum: f32,
    /// Whether Shift is held (tracked via `Key::Modifier`), so a number drag can
    /// fine-tune, the `Drag` event carries no modifiers, unlike the wheel's.
    shift_held: bool,
    /// The live, rebindable keyboard-shortcut table (defaults + the user's overrides).
    /// `handle_key` dispatches through it and Settings → Keyboard edits it.
    shortcuts: shortcuts::Shortcuts,
    /// The action whose Settings → Keyboard row is "listening" for a new chord, or `None`.
    /// While set, the next real key press is captured as that action's binding.
    kbd_capturing: Option<shortcuts::ShortcutAction>,
    /// The last rejected rebind, `(the action being bound, the action that already owns the
    /// key)`, so the pane can note the clash. Cleared on the next successful bind or capture.
    kbd_conflict: Option<(shortcuts::ShortcutAction, shortcuts::ShortcutAction)>,
    /// The latest spectrum-analyzer columns (smoothed dBFS, 20 Hz…20 kHz log) the
    /// EQ graph draws behind the curve. Empty when not playing / tab hidden. Pulled
    /// from the host by `spectrum_poll` at frame rate.
    spectrum: Vec<f32>,
    /// The sequence of the last spectrum frame copied into `spectrum`, so the poll
    /// only re-renders on a genuinely new FFT.
    spectrum_seq: u64,
    /// Managed-library destination folder (persisted; `None` = unset), where the
    /// write-path organizer will copy / move added music. Set in Settings → Music
    /// Data. Configuring only: the "Add music…" apply flow is separate.
    managed_dest: Option<PathBuf>,
    /// Managed-library template preset id (persisted), the folder layout the
    /// organizer arranges into. Chosen from presets (Rune's IME is pre-release, so
    /// there's no free-text template entry).
    managed_template: String,
    /// Managed-library file strategy (persisted): `Copy` keeps the source file,
    /// `Move` removes it.
    managed_strategy: Strategy,
    /// The in-flight "Add music → organize" flow, or `None` when idle. Drives the
    /// centered organize modal (`views::settings::organize_overlay`); the pure
    /// `organize_*` transitions move it through its phases. Ephemeral.
    organize: Option<OrganizePhase>,
    /// A self-handle onto this app, stashed once at startup (`main`), so the
    /// managed-library organize flow's worker threads can post plan/apply progress
    /// back onto the main thread via `AppHandle::update`. `None` in headless tests
    /// (and until `main` sets it), where the organize transitions stay pure.
    app_handle: Option<rune::AppHandle<State>>,
    /// What the installed macOS menu bar shows (checkmarks, language), so
    /// `macos_menu::sync` only re-installs it when that changes.
    menu_shown: Option<(macos_menu::Shown, String)>,
    /// Channel to the OS media-session thread (`media_session::spawn`), set once
    /// the window is ready (`main`'s `on_ready`). `None` in headless tests / where
    /// the OS session couldn't start; feeding it is then a no-op.
    media_tx: Option<std::sync::mpsc::Sender<media_session::Update>>,
    /// Last now-playing id / play-state / push time pushed to the media session,
    /// for change detection + the periodic refresh (`media_session::decide_push`).
    media_last_id: Option<u32>,
    media_last_playing: bool,
    media_last_stopped: bool,
    media_last_push: Option<std::time::Instant>,
    /// Last now-playing id / play-state reflected in the system-tray menu (its header +
    /// Play/Pause label), so a tray refresh only rebuilds the native menu on a real change.
    /// No tray on macOS, so these do not exist there (the refresh is `cfg`-gated to match).
    #[cfg(not(target_os = "macos"))]
    tray_last_id: Option<u32>,
    #[cfg(not(target_os = "macos"))]
    tray_last_playing: bool,
    /// Whether the window currently has OS focus (`App::on_focus`). Gates
    /// now-playing toasts: foreground users already see the UI. Starts `true`.
    focused: bool,
    /// Last track id a now-playing toast was considered for, independent of the
    /// media session (`media_last_id`) so the toast fires on every platform.
    notify_last_id: Option<u32>,
    /// The unified media-loading cache (`media::MediaCache`): covers, artists, generated,
    /// custom images AND the album-scans gallery decode through one priority pool into a
    /// byte-budgeted LRU + content-addressed disk thumb cache, with ThumbHash placeholders.
    /// Wired with the app's `Waker` in `setup_art`.
    media: media::MediaCache,
    /// The open fullscreen scans viewer (`None` = closed), opened from a grid cell
    /// (`open_scans_viewer`). The overlay compositing + keyboard navigation land in
    /// Task 5; the grid's cell `on_press` already routes here (writes it), but nothing
    /// reads it until the Task 5 overlay composites from it.
    #[allow(dead_code)] // read by the Task 5 fullscreen viewer overlay
    scans_viewer: Option<ScansViewer>,
    /// The content pane's laid-out device-independent width, cached each frame from
    /// `cx.layout_size("content")` so render-only sections off the `cx` path (the album
    /// Scans grid, via [`State::content_pane_w`]) can size their responsive flow without
    /// a `Cx`. Interior-mutable (set through `&State` in `content_pane`); previous-frame
    /// layout, like the zoom wrapper, so the first frame uses the stored default.
    content_pane_w_px: std::cell::Cell<f32>,
    /// Settings → Updates: the update flow's status and its two switches (see
    /// `updater`). Fed by the background schedule and the page's buttons.
    update: updater::UpdateUi,
    /// Set at startup (`logging::begin_session`) when the previous session ended
    /// without a clean exit, surfaces the dismissible "report this crash" banner.
    crashed_last_session: bool,
    /// macOS: the app runs from outside Applications (a disk image, Downloads, a
    /// translocated copy), the "Move to Applications" prompt. `None` once
    /// answered, in tests, and on other platforms.
    move_offer: Option<MoveOffer>,
    /// macOS: the Intel build is running under Rosetta on Apple silicon, the
    /// "Switch to the Apple silicon version" prompt. Cleared when answered.
    rosetta_offer: bool,
    /// Settings → About → "Uninstall…" pressed: the confirmation is open.
    uninstall_confirm: bool,
    /// The Tracks page filter: a live text field like the other browse pages'
    /// search (case-insensitive substring over title/artist/album; empty = no
    /// filter). `/` on the Tracks page focuses it.
    library_search: rune::TextEdit,
    /// The resizable sidebar's width (clamped 240–480) and whether it's collapsed
    /// to a thin rail. Persisted via [`config::load_sidebar`]/[`config::save_sidebar`]
    /// and driven by the drag handle in `views::sidebar`.
    sidebar_width: f32,
    sidebar_collapsed: bool,
    /// Content-pane zoom factor (Ctrl +/-/0), 1.0 = 100%. Persisted via
    /// [`config::load_ui_zoom`]/[`config::save_ui_zoom`], adjusted by the Ctrl chords
    /// in [`handle_key`], and applied to the content pane in [`content_pane`].
    ui_zoom: f32,
    /// Mobile (narrow window) single-pane state: `false` shows the sidebar
    /// (nav + queue + player), `true` shows the content page with a back bar,
    /// the old app's `mobileShowContent`. Ignored on desktop (both panes show).
    mobile_show_content: bool,
    /// Primary nav items the user has hidden (by id, see `sidebar::NAV_DEFS`);
    /// empty = all shown. Toggled from Settings → Navigation, persisted.
    nav_hidden: Vec<String>,
    /// Per-nav-item reveal progress (0 = gone, 1 = shown), advanced each poll
    /// frame by `views::reveal::tick` so a Settings toggle fades-then-collapses the
    /// item instead of snapping. An id absent from the map sits at its target.
    nav_reveal: std::collections::HashMap<&'static str, f32>,
    /// Reveal progress (0 = collapsed, 1 = shown) for the Albums genre-filter chip
    /// row, advanced each poll frame by `views::reveal::tick` toward
    /// `albums_filters_open`. A dedicated f32 (not a `nav_reveal` entry) because the
    /// chips are NOT a nav item: their resting default is 0 (closed), whereas
    /// `nav_reveal`'s default for any non-hidden id is 1 (shown).
    albums_filters_reveal: f32,
    /// The absolute poll clock seen last frame, so [`views::reveal::frame_delta`]
    /// can recover the real per-frame delta (Rune's poll arg is the absolute clock,
    /// not a delta). Drives every manual, time-based animation (the nav reveal).
    reveal_clock: f64,
    /// UI language preference ("system"/"en"/"de"/…); drives the global
    /// `rust_i18n` locale via [`apply_locale`]. Changed by Settings → Language.
    locale_pref: String,
    /// Which in-app dropdown is open, by its key (`None` = none). Ephemeral UI
    /// state: the themed `views::dropdown` component reads it to show its panel,
    /// and a full-window backdrop closes it on an outside click.
    open_dropdown: Option<String>,
    /// The key of the slider being dragged right now (`None` = none), so it alone
    /// shows the horizontal-drag cursor. Ephemeral.
    dragging_slider: Option<String>,
    /// While the seek bar is being scrubbed, the previewed position in seconds,
    /// the knob and the elapsed-time label follow it, and the real `Seek` fires
    /// only on release. `None` when not scrubbing. Ephemeral.
    scrub_secs: Option<f64>,
}

impl State {
    fn new(host: PlayerHandle) -> Self {
        let library = host.views();
        // Load user-created playlists from the on-disk store (empty store if none
        // exist yet, or the folder hasn't been created).
        let playlists = playlists::PlaylistStore::load();
        // Load user-uploaded custom artist/album covers from `<config>/covers`
        // (empty if the folder doesn't exist / nothing has been set yet).
        let covers = covers::CoverStore::load();
        // Seed the per-source status from the host (its configured set, each with
        // live availability). Counts are 0 until the first rescan's WatchUpdate,
        // live edits refresh the full status via apply_watch.
        let sources = host.sources();
        // The output-device list is enumerated OFF the UI thread after the window opens and
        // refreshed on a gentle loop (see the device-refresh thread in `main`): cpal's WASAPI
        // enumeration can block for several seconds on a Bluetooth endpoint, so it must never
        // sit on the init/first-paint path, and polling it keeps the picker current when a
        // device is plugged/unplugged. Seed with the currently-selected device so the picker
        // shows that one immediately; the refresh fills in the rest a moment later.
        let output_devices: Vec<String> = config::load_output_device().into_iter().collect();
        // Restore the persisted ReplayGain choice (defaults: Off, 0 dB); main()
        // has already pushed the same value to the host before the first spawn.
        let (replaygain_mode, replaygain_preamp) = config::load_replaygain();
        // Restore the persisted DSP chain (defaults: one off, flat unit); main() has
        // already pushed the same chain to the host before the first spawn. Each
        // card edits `dsp_units[i]` directly (no mirror).
        // Load the saved profiles (always ≥1, a "Default" is migrated from the legacy
        // chain); the active profile's chain is the live `dsp_units`.
        let profile_set = config::load_profiles();
        let dsp_units = profile_set
            .active_chain()
            .map_or_default(|c| c.units.clone());
        // One expand flag per unit; the first card starts open, the rest collapsed.
        let dsp_expanded: Vec<bool> = (0..dsp_units.len()).map(|i| i == 0).collect();
        // Band tables default open within an expanded card.
        let eq_bands_expanded: Vec<bool> = vec![true; dsp_units.len()];
        let (sidebar_width, sidebar_collapsed) = config::load_sidebar();
        // Applied by the app's `init` (not here), so building a `State` never
        // flips the process-global locale.
        let locale_pref = config::load_locale();
        // Restore the managed-library choice (defaults: unset dest, "artist-album"
        // template, Copy); the stored strategy id maps to the organizer enum.
        let (managed_dest, managed_template, managed_strategy_id) = config::load_managed_library();
        // Migrate the stored template id (old preset ids stay; an impossible
        // `+disc-folders` id keeps its layout; an unknown id falls back).
        let managed_template = organize_job::normalize_template_id(&managed_template);
        let managed_strategy = if managed_strategy_id == "move" {
            Strategy::Move
        } else {
            Strategy::Copy
        };
        Self {
            host,
            library,
            albums_cache: std::cell::RefCell::new(None),
            artists_cache: std::cell::RefCell::new(None),
            genres_cache: std::cell::RefCell::new(None),
            artist_discography_cache: std::cell::RefCell::new(None),
            album_page_cache: std::cell::RefCell::new(None),
            scan_model_cache: std::cell::RefCell::new(None),
            scan_model_async_cache: std::cell::RefCell::new(None),
            scan_revalidated: std::cell::Cell::new(false),
            library_rc_cache: std::cell::RefCell::new(None),
            library_arc_cache: std::cell::RefCell::new(None),
            warmer: warm::Warmer::new(),
            track_index_cache: std::cell::RefCell::new(None),
            visible_tracks_cache: std::cell::RefCell::new(None),
            visible_genre_tracks_cache: std::cell::RefCell::new(None),
            visible_albums_cache: std::cell::RefCell::new(None),
            album_genre_set_cache: std::cell::RefCell::new(None),
            visible_artists_cache: std::cell::RefCell::new(None),
            visible_genres_cache: std::cell::RefCell::new(None),
            resolved_playlist_cache: std::cell::RefCell::new(None),
            playlist_cover_cache: std::cell::RefCell::new(None),
            playlists,
            covers,
            playlist_new_buf: rune::TextEdit::new(""),
            playlist_search: rune::TextEdit::new(""),
            playlists_adding: false,
            playlist_renaming: None,
            playlist_rename_buf: rune::TextEdit::new(""),
            playlist_delete_confirm: None,
            add_to_playlist_for: Vec::new(),
            track_menu: None,
            add_to_playlist_buf: rune::TextEdit::new(""),
            add_to_playlist_search: rune::TextEdit::new(""),
            artwork_crop: None,
            artwork_edit: None,
            now_playing_id: None,
            position_secs: 0.0,
            duration_secs: 0.0,
            playing: false,
            maximized: false,
            play_state: PlayState::Stopped,
            volume: 1.0,
            muted: false,
            shuffle: false,
            repeat: RepeatMode::Off,
            up_next: Vec::new(),
            context_ids: Vec::new(),
            queue_drag: None,
            context_pos: 0,
            context_len: 0,
            signal_path: None,
            signal_path_open: false,
            route: Route::Library,
            open_album: None,
            open_artist: None,
            open_genre: None,
            open_playlist: None,
            nav_history: Vec::new(),
            discography_list: false,
            genre_search: rune::TextEdit::new(""),
            album_search: rune::TextEdit::new(""),
            albums_filters_open: false,
            tracks_sort_open: false,
            album_genre_filter: std::collections::BTreeSet::new(),
            artist_search: rune::TextEdit::new(""),
            artist_top_expanded: false,
            settings_tab: SettingsTab::Appearance,
            active_theme: config::load_active_theme(),
            custom_themes: config::load_custom_themes(),
            theme_feedback: None,
            theme_delete_confirm: None,
            theme_editor: None,
            theme_name_buf: rune::TextEdit::new(""),
            theme_edit_buf: rune::TextEdit::new(""),
            theme_edit_token: None,
            theme_edit_hsv: None,
            album_year: config::load_album_year(),
            show_loudness_columns: config::load_show_loudness_columns(),
            minimize_to_tray: config::load_minimize_to_tray(),
            tray_hint_seen: config::load_tray_hint_seen(),
            tray_hint_pending: false,
            update_toast_dismissed: None,
            sort_axis: BrowseAxis::ArtistAlbumTrack,
            loudness_sort: None,
            loudness_dirty: false,
            analysis_pending: 0,
            sources,
            remote_health_refreshing: false,
            remote_health_open: false,
            missing: missing::MissingFilesModel::default(),
            settings_missing_open: false,
            missing_error: None,
            missing_notice: None,
            found_again_notice: None,
            identity_rebuilt_notice: None,
            identity_reset_pending: false,
            skip_notice: None,
            source_limit_notice: false,
            playback_notice: None,
            remote_form_open: false,
            remote_url_buf: rune::TextEdit::new(""),
            remote_error: None,
            remote_connecting: false,
            // Seeded by `reconnect_remotes_on_startup` at real launch (which
            // reads `config::load_remotes()` there, not here, so an ordinary
            // `State::new()` in a unit test never reads the remote list unless
            // the test calls that function itself).
            remote_urls: Vec::new(),
            remote_reconnecting: Vec::new(),
            remote_synced_index: std::collections::HashMap::new(),
            scan_progress: None,
            scan_anim: 0.0,
            indexing_mode: IndexingMode::from_config(&config::load_indexing_mode()),
            loudness_mode: LoudnessAnalysisMode::from_config(&config::load_loudness_analysis()),
            // Restore the persisted device choice (None = system default); the
            // enumerated list came from `host` just above.
            output_device: config::load_output_device(),
            output_devices,
            // Cleared when the first off-thread enumeration lands (see the device-refresh
            // loop in `main`); until then the picker shows a "scanning" row.
            output_devices_loading: true,
            output_transports: Default::default(),
            pending_open: Vec::new(),
            startup_scan_pending: false,
            cover_retirement_waiting: Vec::new(),
            exclusive: config::load_output_exclusive(),
            exclusive_strict: config::load_output_exclusive_strict(),
            replaygain_mode,
            replaygain_preamp,
            dsp_units,
            dsp_expanded,
            eq_bands_expanded,
            dsp_drag: None,
            playlist_drag: None,
            eq_drag: None,
            eq_selected: None,
            dsp_active: None,
            eq_num_drag: None,
            eq_edit: None,
            eq_edit_buf: rune::TextEdit::new(""),
            dsp_rename: None,
            dsp_rename_buf: rune::TextEdit::new(""),
            profile_set,
            profile_rename: None,
            profile_rename_buf: rune::TextEdit::new(""),
            eq_wheel_accum: 0.0,
            shift_held: false,
            shortcuts: shortcuts::Shortcuts::from_overrides(&config::load_keybinds()),
            kbd_capturing: None,
            kbd_conflict: None,
            spectrum: Vec::new(),
            spectrum_seq: 0,
            managed_dest,
            managed_template,
            managed_strategy,
            organize: None,
            // Set once in `main` (a self-posting update); stays `None` in tests.
            app_handle: None,
            menu_shown: None,
            media_tx: None,
            media_last_id: None,
            media_last_playing: false,
            media_last_stopped: true,
            media_last_push: None,
            #[cfg(not(target_os = "macos"))]
            tray_last_id: None,
            #[cfg(not(target_os = "macos"))]
            tray_last_playing: false,
            focused: true,
            notify_last_id: None,
            media: media::MediaCache::new(),
            scans_viewer: None,
            // A sane desktop default until the first layout measures the real pane.
            content_pane_w_px: std::cell::Cell::new(900.0),
            update: updater::UpdateUi::load(),
            // Set from `logging::begin_session()` in `main`; `false` in tests.
            crashed_last_session: false,
            move_offer: None,
            rosetta_offer: false,
            uninstall_confirm: false,
            library_search: rune::TextEdit::new(""),
            sidebar_width,
            sidebar_collapsed,
            ui_zoom: sane_zoom(config::load_ui_zoom()),
            // The menu is the mobile home view; a nav tap flips this true.
            mobile_show_content: false,
            nav_hidden: config::load_nav_hidden(),
            nav_reveal: std::collections::HashMap::new(),
            albums_filters_reveal: 0.0,
            reveal_clock: 0.0,
            locale_pref,
            open_dropdown: None,
            dragging_slider: None,
            scrub_secs: None,
        }
    }

    /// Whether the primary nav item `id` is currently shown.
    pub(crate) fn nav_visible(&self, id: &str) -> bool {
        !self.nav_hidden.iter().any(|h| h == id)
    }

    /// The reveal progress (0..1) for nav item `id`: the stored animation value, or,
    /// before it has ever animated, its resting target (1 shown, 0 hidden).
    pub(crate) fn nav_reveal(&self, id: &str) -> f32 {
        self.nav_reveal
            .get(id)
            .copied()
            .unwrap_or(if self.nav_visible(id) { 1.0 } else { 0.0 })
    }

    /// A cheap fingerprint of the current library that changes whenever the set,
    /// ORDER, or per-track LOUDNESS of tracks changes, used to invalidate the
    /// grouping / `library_rc` caches. Samples ~16 tracks at even strides plus the
    /// length rather than hashing every track, so it stays O(1)-ish even at a
    /// million tracks. A scan (content change) moves the length/ids (and the sampled
    /// album keys, which a rescan can re-group under the same ids); a sort
    /// (reorder) moves the sampled ids; a background loudness sweep landing values
    /// (which refills the library with same-id, same-order tracks that now carry
    /// DR) moves the sampled loudness, so the DR-bearing caches (album badges, the
    /// Tracks DR/LUFS cells) refresh instead of serving the pre-analysis blanks.
    pub(crate) fn library_fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let lib = &self.library;
        lib.len().hash(&mut h);
        let n = lib.len();
        if n > 0 {
            let step = (n / 16).max(1);
            let mut i = 0;
            while i < n {
                lib[i].id.hash(&mut h);
                // A rescan can re-group albums under the same sampled ids.
                lib[i].album_key.hash(&mut h);
                lib[i]
                    .loudness
                    .as_ref()
                    .map(|l| l.dr.to_bits())
                    .hash(&mut h);
                i += step;
            }
            lib[n - 1].id.hash(&mut h);
            lib[n - 1].album_key.hash(&mut h);
            lib[n - 1]
                .loudness
                .as_ref()
                .map(|l| l.dr.to_bits())
                .hash(&mut h);
        }
        h.finish()
    }

    /// The library grouped into albums, memoized against [`library_fingerprint`]
    /// so the O(n) grouping runs only when the library changes, not every frame.
    /// Returns a cheap `Rc` clone of the shared grouping.
    pub(crate) fn grouped_albums(&self) -> std::rc::Rc<[views::albums::Album]> {
        let fp = self.library_fingerprint();
        if let Some((cfp, rc)) = self.albums_cache.borrow().as_ref()
            && *cfp == fp
        {
            return rc.clone();
        }
        let mut albums = views::albums::group_albums(&self.library);
        self.stamp_album_identities(&mut albums);
        let grouped: std::rc::Rc<[views::albums::Album]> = albums.into();
        *self.albums_cache.borrow_mut() = Some((fp, grouped.clone()));
        grouped
    }

    /// A `Send` `Arc` snapshot of the library for the off-thread warm builders, memoized
    /// like [`library_rc`](Self::library_rc) by the library fingerprint.
    fn library_arc(&self) -> std::sync::Arc<[TrackView]> {
        let fp = self.library_fingerprint();
        if let Some((cfp, rc)) = self.library_arc_cache.borrow().as_ref()
            && *cfp == fp
        {
            return rc.clone();
        }
        let rc: std::sync::Arc<[TrackView]> = self.library.as_slice().into();
        *self.library_arc_cache.borrow_mut() = Some((fp, rc.clone()));
        rc
    }

    /// The album grouping if it is READY (warm for the current library), else `None`
    /// after ensuring an off-thread build is scheduled, so the grid paints a skeleton
    /// this frame and fills in when the build lands (F-P1). An UNWIRED warmer (headless
    /// tests / command handlers) builds synchronously and returns the real grouping, so
    /// their behaviour is unchanged.
    pub(crate) fn grouped_albums_ready(&self) -> Option<std::rc::Rc<[views::albums::Album]>> {
        let fp = self.library_fingerprint();
        if let Some((cfp, rc)) = self.albums_cache.borrow().as_ref()
            && *cfp == fp
        {
            return Some(rc.clone());
        }
        if !self.warmer.is_wired() {
            return Some(self.grouped_albums());
        }
        self.warmer
            .ensure_albums(fp, &self.host, self.library_arc(), self.app_handle.clone());
        None
    }

    /// The artist grouping if READY, else `None` after scheduling the off-thread build
    /// (F-P1). See [`grouped_albums_ready`](Self::grouped_albums_ready).
    pub(crate) fn grouped_artists_ready(&self) -> Option<std::rc::Rc<[views::artists::Artist]>> {
        let fp = self.library_fingerprint();
        if let Some((cfp, rc)) = self.artists_cache.borrow().as_ref()
            && *cfp == fp
        {
            return Some(rc.clone());
        }
        if !self.warmer.is_wired() {
            return Some(self.grouped_artists());
        }
        self.warmer
            .ensure_artists(fp, self.library_arc(), self.app_handle.clone());
        None
    }

    /// The resolved playlist if READY, else `None` after scheduling the off-thread
    /// whole-catalog resolution (F-P1): the virtualized detail page paints its hero +
    /// placeholder rows until it lands. Unwired -> synchronous (unchanged for tests).
    pub(crate) fn resolved_playlist_ready(
        &self,
        id: soul_player_host::PlaylistId,
    ) -> Option<std::rc::Rc<soul_player_host::ResolvedPlaylist>> {
        let Some(playlist) = self.playlists.get(id) else {
            return Some(std::rc::Rc::new(
                soul_player_host::ResolvedPlaylist::default(),
            ));
        };
        let lib_fp = self.library_fingerprint();
        let ent_fp = crate::playlists::entries_fingerprint(playlist);
        if let Some((clib, cid, cent, rc)) = self.resolved_playlist_cache.borrow().as_ref()
            && *clib == lib_fp
            && *cid == id
            && *cent == ent_fp
        {
            return Some(rc.clone());
        }
        if !self.warmer.is_wired() {
            return Some(self.resolved_playlist(id));
        }
        self.warmer.ensure_playlist(
            lib_fp,
            id,
            ent_fp,
            &self.host,
            playlist.entries.clone(),
            self.app_handle.clone(),
        );
        None
    }

    /// The album scan model for the detail VIEW: `Ready(model)` once the off-thread build has
    /// landed (F-P1), else `Pending` while the FIRST build runs (the Scans section paints a
    /// stride-matched placeholder meanwhile). A cached model is served on a revisit while its
    /// side set is re-validated off the UI thread (see [`ScanModelAsyncCache`]), so a
    /// side-file-only change can never leave the gallery stale past the next visit. Unwired ->
    /// build synchronously via [`scan_model`](Self::scan_model), so scenes / tests are unchanged.
    pub(crate) fn scan_model_ready(&self, album: &AlbumUidRef) -> ScanReady {
        // Unwired (headless tests / command handlers): the digest-exact sync path, which
        // re-lists + re-digests on every call, so it is never stale.
        if !self.warmer.is_wired() {
            return ScanReady::Ready(self.scan_model(album));
        }
        // A model cached for THIS album. Snapshot it (and its digest) and drop the borrow
        // before scheduling, so a re-validation never re-enters the RefCell.
        let cached = {
            let c = self.scan_model_async_cache.borrow();
            match c.as_ref() {
                Some((digest, ca, model)) if ca == album => Some((*digest, model.clone())),
                _ => None,
            }
        };
        if let Some((digest, model)) = cached {
            // Not yet re-validated this visit: re-list + re-digest the side set off the UI
            // thread (deduped), serving the cached model meanwhile (no skeleton flash). A
            // digest match keeps this model; a change swaps the rebuild in via `pump_warm`.
            if !self.scan_revalidated.get() {
                self.warmer
                    .ensure_scan(*album, Some(digest), &self.host, self.app_handle.clone());
            }
            return ScanReady::Ready(model);
        }
        // Nothing cached for this album yet: build it off the UI thread, placeholder meanwhile.
        self.warmer
            .ensure_scan(*album, None, &self.host, self.app_handle.clone());
        ScanReady::Pending
    }

    /// Drain the warmer's mailbox into the memo caches on the UI thread, dropping a
    /// result whose fingerprint has moved on (the library / playlist changed under the
    /// build). Called at the top of every frame (like `media.pump`) and poked by a
    /// worker via `AppHandle::update` the moment a build lands.
    pub(crate) fn pump_warm(&self) {
        for r in self.warmer.drain() {
            match r {
                warm::WarmResult::Albums { fp, albums } => {
                    if fp == self.library_fingerprint() {
                        let rc: std::rc::Rc<[views::albums::Album]> = albums.into();
                        *self.albums_cache.borrow_mut() = Some((fp, rc));
                    }
                }
                warm::WarmResult::Artists { fp, artists } => {
                    if fp == self.library_fingerprint() {
                        let rc: std::rc::Rc<[views::artists::Artist]> = artists.into();
                        *self.artists_cache.borrow_mut() = Some((fp, rc));
                    }
                }
                warm::WarmResult::Playlist {
                    lib_fp,
                    id,
                    ent_fp,
                    resolved,
                } => {
                    if lib_fp == self.library_fingerprint() {
                        *self.resolved_playlist_cache.borrow_mut() =
                            Some((lib_fp, id, ent_fp, std::rc::Rc::new(resolved)));
                    }
                }
                warm::WarmResult::Scan {
                    album,
                    digest,
                    build,
                } => {
                    match build {
                        warm::ScanBuild::Rebuilt(model) => {
                            *self.scan_model_async_cache.borrow_mut() =
                                Some((digest, album, model.map(std::rc::Rc::new)));
                        }
                        // The side set was unchanged: keep the cached model, just re-stamp its
                        // (equal) digest on the matching entry.
                        warm::ScanBuild::Unchanged => {
                            if let Some((cd, ca, _)) =
                                self.scan_model_async_cache.borrow_mut().as_mut()
                                && *ca == album
                            {
                                *cd = digest;
                            }
                        }
                    }
                    // The cache now reflects this album's side set as of this visit.
                    self.scan_revalidated.set(true);
                }
            }
        }
    }

    /// Block until every scheduled warm build has landed and been pumped into its memo
    /// cache, so a headless caller (the benches / skeleton tests) can observe the result
    /// deterministically. Mirrors `media.settle`. Test-only: the running app never blocks
    /// on a warm build (it drains via `pump_warm` each frame + the worker's repaint poke).
    #[cfg(test)]
    pub(crate) fn settle_warm(&self) {
        loop {
            self.pump_warm();
            if self.warmer.idle() {
                return;
            }
            std::thread::yield_now();
        }
    }

    /// The album title an identity is keyed by: track `rep`'s album tag, `""`
    /// when untagged (matching the host's untitled reading).
    fn identity_title(&self, rep: u32) -> &str {
        self.track(rep)
            .and_then(|t| t.album.as_deref())
            .unwrap_or("")
    }

    /// Replace each album's title-only identity with the durable one the host
    /// derives from its representative track's ([`identity_rep`]) locator (one host call, one lock). Runs
    /// only on a cache fill, i.e. once per library change.
    fn stamp_album_identities(&self, albums: &mut [views::albums::Album]) {
        // UI-thread path: resolve each rep's title via the memoized `track` index
        // (O(1) per album), then apply the host-derived durable identities.
        let reps: Vec<(u32, &str)> = albums
            .iter()
            .map(|a| {
                let rep = identity_rep(a);
                (rep, self.identity_title(rep))
            })
            .collect();
        apply_album_identities(&self.host, albums, &reps);
    }

    /// The album detail page's content for `r`, memoized against the library
    /// fingerprint and the album ref, so the members, disc sections and play list
    /// are rebuilt only when the library or the open album changes. `None` when
    /// the album is not in the library.
    pub(crate) fn album_page(&self, r: &AlbumRef) -> Option<std::rc::Rc<views::albums::AlbumPage>> {
        let fp = self.library_fingerprint();
        if let Some((cfp, cr, page)) = self.album_page_cache.borrow().as_ref()
            && *cfp == fp
            && cr == r
        {
            return Some(page.clone());
        }
        let albums = self.grouped_albums();
        let album = views::albums::resolve_album(&albums, r)?.clone();
        let members: Vec<&TrackView> = album.ids.iter().filter_map(|id| self.track(*id)).collect();
        let discs = soul_player_host::album_tracklist(&members);
        let play_ids: std::rc::Rc<[u32]> = discs
            .iter()
            .flat_map(|d| d.rows.iter().map(|row| row.0))
            .collect();
        let total_secs = members.iter().map(|t| t.duration_secs).sum();
        let page = std::rc::Rc::new(views::albums::AlbumPage {
            album,
            discs,
            play_ids,
            total_secs,
        });
        *self.album_page_cache.borrow_mut() = Some((fp, r.clone(), page.clone()));
        Some(page)
    }

    /// The open album's scan (side-image) model, or `None` when it has no image side
    /// files (the caller hides the Scans section). The host resolves the side-file listing
    /// under its lock, so this never touches the catalog. Memoized on `(side-set digest,
    /// AlbumUidRef)`: the listing is read every call (cheap, one album) and the `build`
    /// is skipped only when the digest and album both match, so a side-file-only change
    /// (a scan added or removed with the tracks unchanged) refreshes the model even though
    /// `library_fingerprint` would not move for it. The `None` result is cached too.
    pub(crate) fn scan_model(&self, album: &AlbumUidRef) -> Option<std::rc::Rc<scans::ScanModel>> {
        let views = self.host.album_side_views(*album);
        let digest = scans::side_set_digest(&views);
        if let Some((cdigest, ca, result)) = self.scan_model_cache.borrow().as_ref()
            && *cdigest == digest
            && ca == album
        {
            return result.clone();
        }
        // Drop the one side image the album HEADER already shows as its cover (when that
        // cover is a side file, not embedded), so it is not seen twice. Resolved only on a
        // memo MISS (one host lock + a path canonicalize per side), never on a cache hit.
        let result = if views
            .iter()
            .any(|v| v.kind == soul_player_host::SideKind::Image)
        {
            let cover_side = self.host.album_cover_side_index(*album);
            let model = scans::build_scan_model(&views, *album, cover_side);
            // When the album's ONLY image side is its cover, the grid has nothing left to
            // show: report no model so the caller hides the Scans section entirely.
            (!model.items.is_empty()).then(|| std::rc::Rc::new(model))
        } else {
            None
        };
        *self.scan_model_cache.borrow_mut() = Some((digest, *album, result.clone()));
        result
    }

    /// The album pane's inner width available to a render-only section below the
    /// tracklist (the Scans grid), in device-independent points. Derived from the
    /// content pane's measured width ([`State::content_pane_w_px`], cached each frame
    /// in `content_pane`): the album page lays out at `size / ui_zoom`, so divide by
    /// the zoom, then subtract the detail pane's `space::PANE` padding on each edge.
    /// Clamped to at least one cell so a mid-resize or first-frame measurement never
    /// yields a zero/negative width. The responsive flow reflows on the real container
    /// width via flex-wrap regardless; this only sizes each cell to fill a row evenly.
    pub(crate) fn content_pane_w(&self) -> f32 {
        let outer = self.content_pane_w_px.get() / self.ui_zoom;
        (outer - 2.0 * crate::ui::space::PANE).max(views::scans::CELL)
    }

    /// The open Artist detail page's discography: the artist's own tracks grouped into
    /// albums and sorted chronologically (via [`views::albums::discography_of`]),
    /// memoized by (library fingerprint, artist name, album-year source). Building it
    /// clones the artist's tracks and re-groups them, which the detail page otherwise
    /// paid EVERY frame; this recomputes only when the library, the open artist, or
    /// the year source changes, and the page reads a cheap `Rc` clone.
    pub(crate) fn artist_discography(
        &self,
        artist: &str,
        ids: &[u32],
        src: crate::config::AlbumYearSource,
    ) -> std::rc::Rc<[views::albums::Album]> {
        let fp = self.library_fingerprint();
        if let Some((cfp, ca, cs, d)) = self.artist_discography_cache.borrow().as_ref()
            && *cfp == fp
            && ca == artist
            && *cs == src
        {
            return d.clone();
        }
        // The artist's resolved tracks (O(1) id lookups), folded into the discography.
        let subset: Vec<TrackView> = ids
            .iter()
            .filter_map(|id| self.track(*id).cloned())
            .collect();
        let mut disc = views::albums::discography_of(&subset, src);
        self.stamp_album_identities(&mut disc);
        let disc: std::rc::Rc<[views::albums::Album]> = disc.into();
        *self.artist_discography_cache.borrow_mut() =
            Some((fp, artist.to_string(), src, disc.clone()));
        disc
    }

    /// The library grouped into artists, memoized like [`grouped_albums`].
    pub(crate) fn grouped_artists(&self) -> std::rc::Rc<[views::artists::Artist]> {
        let fp = self.library_fingerprint();
        if let Some((cfp, rc)) = self.artists_cache.borrow().as_ref()
            && *cfp == fp
        {
            return rc.clone();
        }
        let grouped: std::rc::Rc<[views::artists::Artist]> =
            views::artists::group_artists(&self.library).into();
        *self.artists_cache.borrow_mut() = Some((fp, grouped.clone()));
        grouped
    }

    /// The library grouped into genres, memoized like [`grouped_albums`].
    pub(crate) fn grouped_genres(&self) -> std::rc::Rc<[views::genres::Genre]> {
        let fp = self.library_fingerprint();
        if let Some((cfp, rc)) = self.genres_cache.borrow().as_ref()
            && *cfp == fp
        {
            return rc.clone();
        }
        let grouped: std::rc::Rc<[views::genres::Genre]> =
            views::genres::group_genres(&self.library).into();
        *self.genres_cache.borrow_mut() = Some((fp, grouped.clone()));
        grouped
    }

    /// A shared `Rc` snapshot of the library, memoized against the library
    /// fingerprint. The virtualized Tracks list indexes this instead of cloning
    /// every visible track every frame; the one copy here is rebuilt only when the
    /// library changes.
    pub(crate) fn library_rc(&self) -> std::rc::Rc<[TrackView]> {
        let fp = self.library_fingerprint();
        if let Some((cfp, rc)) = self.library_rc_cache.borrow().as_ref()
            && *cfp == fp
        {
            return rc.clone();
        }
        let rc: std::rc::Rc<[TrackView]> = self.library.as_slice().into();
        *self.library_rc_cache.borrow_mut() = Some((fp, rc.clone()));
        rc
    }

    /// A memoized `track id -> library index` map, rebuilt only when the library
    /// changes. Resolving a track by id through this is O(1); the previous
    /// `library.iter().find` was O(n) per lookup.
    pub(crate) fn track_positions(&self) -> TrackIndexMap {
        let fp = self.library_fingerprint();
        if let Some((cfp, rc)) = self.track_index_cache.borrow().as_ref()
            && *cfp == fp
        {
            return rc.clone();
        }
        let map: std::collections::HashMap<u32, usize> = self
            .library
            .iter()
            .enumerate()
            .map(|(i, t)| (t.id, i))
            .collect();
        let rc = std::rc::Rc::new(map);
        *self.track_index_cache.borrow_mut() = Some((fp, rc.clone()));
        rc
    }

    /// The virtualized Tracks list's `(visible indices, play-context ids)`, memoized
    /// by the library fingerprint AND the lowercased query `q`. The filter
    /// (`track_matches` over the whole library) and the index/id vectors are rebuilt
    /// only when the library or the query changes, not every frame: an O(n)-per-frame
    /// search (and a per-frame million-element index Vec even with no query) becomes a
    /// cache hit while scrolling or re-rendering at a fixed query.
    pub(crate) fn visible_tracks(&self, q: &str) -> VisibleTracks {
        let fp = self.library_fingerprint();
        if let Some((cfp, cq, vt)) = self.visible_tracks_cache.borrow().as_ref()
            && *cfp == fp
            && cq == q
        {
            return vt.clone();
        }
        let lib = &self.library;
        let visible: Vec<usize> = if q.is_empty() {
            (0..lib.len()).collect()
        } else {
            lib.iter()
                .enumerate()
                .filter(|(_, t)| views::library::track_matches(t, q))
                .map(|(i, _)| i)
                .collect()
        };
        let ids: std::rc::Rc<[u32]> = visible.iter().map(|&i| lib[i].id).collect();
        let vis: std::rc::Rc<[usize]> = visible.into();
        let vt: VisibleTracks = (vis, ids);
        *self.visible_tracks_cache.borrow_mut() = Some((fp, q.to_string(), vt.clone()));
        vt
    }

    /// The open Genre detail page's track list as aligned `(library indices, ids)`,
    /// filtered by the lowercased query `q` and memoized by (library fingerprint,
    /// genre name, query). Mirrors [`visible_tracks`](Self::visible_tracks) for the
    /// genre page: filtering a big genre (`track_matches` over every track in it) and
    /// collecting the index/id vectors runs only when the library, the open genre, or
    /// the query changes, not every frame, so a genre spanning most of the library is
    /// a cache hit while scrolling or re-rendering at a fixed query. `ids` is the
    /// genre's full id list (from the memoized grouping); `q` must already be
    /// lowercased, matching `track_matches`'s contract.
    pub(crate) fn visible_genre_tracks(&self, genre: &str, ids: &[u32], q: &str) -> VisibleTracks {
        let fp = self.library_fingerprint();
        let sort = self.loudness_sort;
        if let Some((cfp, cg, cq, cs, vt)) = self.visible_genre_tracks_cache.borrow().as_ref()
            && *cfp == fp
            && cg == genre
            && cq == q
            && *cs == sort
        {
            return vt.clone();
        }
        let positions = self.track_positions();
        let mut idxs: Vec<usize> = Vec::new();
        let mut kept: Vec<u32> = Vec::new();
        for &id in ids {
            // Skip a non-matching track BEFORE the O(1) position lookup; an empty
            // query keeps every track (no `track_matches` call at all).
            if !q.is_empty()
                && !self
                    .track(id)
                    .is_some_and(|t| views::library::track_matches(t, q))
            {
                continue;
            }
            if let Some(&pos) = positions.get(&id) {
                idxs.push(pos);
                kept.push(id);
            }
        }
        // Honor the shared Tracks loudness sort so toggling DR / Loudness reorders the
        // genre list exactly as it does the Tracks page. The base order (no loudness
        // sort) is the grouping's library order, which already follows `sort_axis`.
        // Stable, highest-value-first, un-analyzed last, mirroring `sort_by_loudness`.
        if let Some(key) = sort {
            use std::cmp::Ordering;
            let lib = &self.library;
            let mut order: Vec<usize> = (0..idxs.len()).collect();
            order.sort_by(|&a, &b| {
                match (
                    loudness_metric(&lib[idxs[a]], key),
                    loudness_metric(&lib[idxs[b]], key),
                ) {
                    (Some(x), Some(y)) => y.partial_cmp(&x).unwrap_or(Ordering::Equal),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => Ordering::Equal,
                }
            });
            idxs = order.iter().map(|&i| idxs[i]).collect();
            kept = order.iter().map(|&i| kept[i]).collect();
        }
        let vt: VisibleTracks = (idxs.into(), kept.into());
        *self.visible_genre_tracks_cache.borrow_mut() =
            Some((fp, genre.to_string(), q.to_string(), sort, vt.clone()));
        vt
    }

    /// The Albums grid's visible album indices (into the memoized `grouped_albums`),
    /// narrowed by the active genre filter and the lowercased query `q`, memoized by
    /// (library fingerprint, query, genre filter). The filter otherwise allocated a
    /// lowercased `String` per album EVERY frame over the whole grouping; this makes
    /// it a cache hit while scrolling or re-rendering at a fixed query/filter. `q`
    /// must already be lowercased, matching the caller's `album_search`.
    pub(crate) fn visible_albums(&self, q: &str) -> std::rc::Rc<[usize]> {
        let fp = self.library_fingerprint();
        if let Some((cfp, cq, cfilter, vis)) = self.visible_albums_cache.borrow().as_ref()
            && *cfp == fp
            && cq == q
            && *cfilter == self.album_genre_filter
        {
            return vis.clone();
        }
        let grouped = self.grouped_albums();
        let genre_filter = &self.album_genre_filter;
        let visible: std::rc::Rc<[usize]> = grouped
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                (genre_filter.is_empty() || a.genres.iter().any(|g| genre_filter.contains(g)))
                    && (q.is_empty()
                        || a.name.to_lowercase().contains(q)
                        || a.artist.to_lowercase().contains(q))
            })
            .map(|(i, _)| i)
            .collect();
        *self.visible_albums_cache.borrow_mut() =
            Some((fp, q.to_string(), genre_filter.clone(), visible.clone()));
        visible
    }

    /// The sorted, deduped set of non-empty genres across the library, for the
    /// Albums Filters chip row. Memoized by the library fingerprint so the panel
    /// doesn't re-scan the WHOLE library every frame while it is open.
    pub(crate) fn album_genre_set(&self) -> std::rc::Rc<[String]> {
        let fp = self.library_fingerprint();
        if let Some((cfp, set)) = self.album_genre_set_cache.borrow().as_ref()
            && *cfp == fp
        {
            return set.clone();
        }
        let mut genres: Vec<&str> = self
            .library
            .iter()
            .filter_map(|t| t.genre.as_deref())
            .filter(|g| !g.is_empty())
            .collect();
        genres.sort_unstable();
        genres.dedup();
        let set: std::rc::Rc<[String]> = genres.into_iter().map(String::from).collect();
        *self.album_genre_set_cache.borrow_mut() = Some((fp, set.clone()));
        set
    }

    /// The Artists grid's visible-artist indices (into the memoized `grouped_artists`),
    /// narrowed by the lowercased query `q`, memoized by (library fingerprint, query).
    /// Mirrors [`visible_albums`](Self::visible_albums): the search otherwise allocated
    /// a lowercased `String` per artist every frame over the whole grouping.
    pub(crate) fn visible_artists(&self, q: &str) -> std::rc::Rc<[usize]> {
        let fp = self.library_fingerprint();
        if let Some((cfp, cq, vis)) = self.visible_artists_cache.borrow().as_ref()
            && *cfp == fp
            && cq == q
        {
            return vis.clone();
        }
        let grouped = self.grouped_artists();
        let visible: std::rc::Rc<[usize]> = grouped
            .iter()
            .enumerate()
            .filter(|(_, a)| q.is_empty() || a.name.to_lowercase().contains(q))
            .map(|(i, _)| i)
            .collect();
        *self.visible_artists_cache.borrow_mut() = Some((fp, q.to_string(), visible.clone()));
        visible
    }

    /// The Genres grid's visible-genre indices (into the memoized `grouped_genres`),
    /// narrowed by the lowercased query `q`, memoized by (library fingerprint, query).
    pub(crate) fn visible_genres(&self, q: &str) -> std::rc::Rc<[usize]> {
        let fp = self.library_fingerprint();
        if let Some((cfp, cq, vis)) = self.visible_genres_cache.borrow().as_ref()
            && *cfp == fp
            && cq == q
        {
            return vis.clone();
        }
        let grouped = self.grouped_genres();
        let visible: std::rc::Rc<[usize]> = grouped
            .iter()
            .enumerate()
            .filter(|(_, g)| q.is_empty() || g.name.to_lowercase().contains(q))
            .map(|(i, _)| i)
            .collect();
        *self.visible_genres_cache.borrow_mut() = Some((fp, q.to_string(), visible.clone()));
        visible
    }

    /// The current playlist's resolution against the live library, per-entry
    /// availability, the available play/enqueue context + its index map, and the
    /// total duration, memoized by (library fingerprint, playlist id, entries
    /// fingerprint). Resolving rebuilds a whole-catalog locator map (O(library)), so
    /// the virtualized detail page must NOT call the host per frame: this recomputes
    /// only when the library or the playlist changes, and the rows index the cache.
    pub(crate) fn resolved_playlist(
        &self,
        id: soul_player_host::PlaylistId,
    ) -> std::rc::Rc<soul_player_host::ResolvedPlaylist> {
        let Some(playlist) = self.playlists.get(id) else {
            return std::rc::Rc::new(soul_player_host::ResolvedPlaylist::default());
        };
        let lib_fp = self.library_fingerprint();
        let ent_fp = crate::playlists::entries_fingerprint(playlist);
        if let Some((clib, cid, cent, rc)) = self.resolved_playlist_cache.borrow().as_ref()
            && *clib == lib_fp
            && *cid == id
            && *cent == ent_fp
        {
            return rc.clone();
        }
        let resolved = std::rc::Rc::new(self.host.resolve_playlist(&playlist.entries));
        *self.resolved_playlist_cache.borrow_mut() = Some((lib_fp, id, ent_fp, resolved.clone()));
        resolved
    }

    /// Every playlist's resolved cover track ids (`id -> ids`), memoized by (library
    /// fingerprint, playlists fingerprint). The Playlists list grid's cards index
    /// this instead of each calling `host.resolve_locators` (a full-catalog map
    /// build) every frame; the single resolve pass runs only when the library or the
    /// playlists' covers change. The fingerprint it hashes is O(playlists) (a small
    /// set), not O(library).
    pub(crate) fn playlist_cover_ids(
        &self,
    ) -> std::rc::Rc<std::collections::HashMap<soul_player_host::PlaylistId, std::rc::Rc<[u32]>>>
    {
        use std::hash::{Hash, Hasher};
        let summaries = self.playlists.list();
        let lib_fp = self.library_fingerprint();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for sum in &summaries {
            sum.id.hash(&mut h);
            for loc in &sum.cover {
                loc.key().hash(&mut h);
            }
        }
        let pl_fp = h.finish();
        if let Some((clib, cpl, rc)) = self.playlist_cover_cache.borrow().as_ref()
            && *clib == lib_fp
            && *cpl == pl_fp
        {
            return rc.clone();
        }
        // Resolve EVERY playlist's cover locators in one pass (one catalog map build),
        // then slice the flat result back out per playlist.
        let mut all_locs: Vec<soul_player_host::TrackLocator> = Vec::new();
        let mut spans: Vec<(soul_player_host::PlaylistId, usize, usize)> = Vec::new();
        for sum in &summaries {
            let start = all_locs.len();
            all_locs.extend(sum.cover.iter().cloned());
            spans.push((sum.id, start, sum.cover.len()));
        }
        let resolved = self.host.resolve_locators(&all_locs);
        let map: std::collections::HashMap<soul_player_host::PlaylistId, std::rc::Rc<[u32]>> =
            spans
                .into_iter()
                .map(|(id, start, len)| {
                    let ids: std::rc::Rc<[u32]> = resolved[start..start + len]
                        .iter()
                        .flatten()
                        .copied()
                        .collect();
                    (id, ids)
                })
                .collect();
        let rc = std::rc::Rc::new(map);
        *self.playlist_cover_cache.borrow_mut() = Some((lib_fp, pl_fp, rc.clone()));
        rc
    }

    /// Resolve a library track by id in O(1) via the memoized index map. Shared by
    /// the now-playing panel (`now_playing_id`) and the sidebar queue (`up_next`).
    fn track(&self, id: u32) -> Option<&TrackView> {
        let idx = *self.track_positions().get(&id)?;
        self.library.get(idx)
    }

    /// Fold one backend event into the UI state (the UI's event sink).
    fn apply(&mut self, ev: &Event) {
        match ev {
            Event::Tick(t) => {
                // A track change (next / prev / auto-advance) makes any held seek
                // preview stale: it points into the previous track, so the new
                // track's seek bar would freeze at the old position until live
                // playback happened to converge (or stay pinned if the new track is
                // shorter). Drop it on the change, unless the user is actively
                // dragging the seek knob (then the live preview is theirs to keep).
                let track_changed = self.now_playing_id != t.now_playing_id;
                self.now_playing_id = t.now_playing_id;
                self.position_secs = t.position_secs;
                if track_changed && self.dragging_slider.as_deref() != Some("seek") {
                    self.scrub_secs = None;
                }
                // Hold a committed seek's preview until playback reaches it (and
                // keep the live preview while still dragging), so the knob doesn't
                // flick to this stale position and back.
                self.scrub_secs = settle_scrub(
                    self.scrub_secs,
                    self.dragging_slider.as_deref() == Some("seek"),
                    t.position_secs,
                );
                self.duration_secs = t.duration_secs.unwrap_or(0.0);
                self.playing = matches!(t.state, PlayState::Playing);
                self.play_state = t.state;
                // Something is actually playing now, so any "couldn't play that track" banner
                // is stale (e.g. an auto-skip reached a playable track), retire it.
                if self.playing {
                    self.playback_notice = None;
                }
                // Don't let a stale tick overwrite the volume mid-drag (the drag
                // sets it optimistically; the host echo catches up after release).
                if self.dragging_slider.as_deref() != Some("volume") {
                    self.volume = t.volume;
                }
                // Mute lives in the backend (#105): reflect its `Tick.muted`.
                self.muted = t.muted;
                self.shuffle = t.shuffle;
                self.repeat = t.repeat;
                // The menu bar's Shuffle / Repeat / Mute checkmarks follow.
                #[cfg(target_os = "macos")]
                macos_menu::sync(self);
                // Background loudness sweep progress, for the Settings "Analyzing N" line.
                self.analysis_pending = t.analysis_pending;
                // Fresh loudness analysis arrived since the last tick: re-fetch the library
                // so the loudness/DR column fills in. Coalesced here (≤ tick rate) so a
                // full-library sweep doesn't re-project per track.
                if self.loudness_dirty {
                    self.library = self.host.views_by(self.sort_axis);
                    // Re-apply an active loudness sort so freshly-analyzed tracks slot into
                    // their place (and drop out of the un-analyzed tail) as values land.
                    if let Some(key) = self.loudness_sort {
                        sort_by_loudness(&mut self.library, key);
                    }
                    self.loudness_dirty = false;
                }
            }
            Event::Queue(q) => {
                self.up_next = q.up_next_ids.clone();
                self.context_ids = q.context_ids.clone();
                self.context_pos = q.context_pos;
                self.context_len = q.context_len;
            }
            Event::SignalPath(sp) => {
                self.signal_path = *sp;
            }
            // Persisted off-thread in the subscribe closure (see `main`). For the library
            // loudness/DR column, flag a refresh (coalesced on the next Tick, below) rather
            // than re-projecting the whole library per analyzed track during a sweep.
            Event::TrackLoudnessAnalyzed { .. } => {
                self.loudness_dirty = true;
            }
            // A rescan found files that vanished under an available source: stash the
            // missing-files notice for the Sources page (cleared on the next refresh
            // by `apply_watch`). The uids are kept as ghosts, so no user data is lost.
            Event::TracksMissing { root, count } => {
                self.missing_notice = Some((root.clone(), *count));
            }
            // A rescan matched files that had gone missing back to a path: a
            // reassuring "found again" notice, same last-scan lifecycle.
            Event::TracksRelinked { root, count } => {
                self.found_again_notice = Some((root.clone(), *count));
            }
            // Files moved within a source (a rename / reorganise), uids carried, so
            // nothing is lost. Informational only: logged, no user-facing notice.
            Event::TracksMoved { root, count } => {
                tracing::info!(?root, count, "tracks moved within a source");
            }
            // A rescan walked past files it could not import. Same lifecycle as the
            // deletion warning: a notice about THIS scan, cleared by the next one.
            Event::TracksSkipped { root, groups } => {
                self.skip_notice = Some((root.clone(), groups.clone()));
            }
            // A track the user tried to play could not start (so they got silence). Stand up a
            // banner saying why, distinguishing a format this build can't decode (gated-off
            // AAC) from another failure. Cleared when a track actually plays (the Tick handler)
            // or when the user clicks the banner.
            Event::PlaybackFailed { unsupported } => {
                self.playback_notice = Some(if *unsupported {
                    PlaybackNotice::Unsupported
                } else {
                    PlaybackNotice::Failed
                });
            }
            // A rescan baked a root but could not durably persist its scan state, so
            // that bake was NOT published (publishing unpersisted uids risks reuse):
            // the root kept its last saved state. Logged for now; a user-facing
            // "library could not be saved" notice (with its own localized strings) is
            // a later task.
            Event::LibraryStateNotSaved { root, error } => {
                tracing::error!(?root, %error, "library scan state was not saved");
            }
            // A root's durable identity was lost, so a cold scan minted a fresh
            // `source_uid`: every stored ref under the old uid is stale. Stash the
            // one-time notice and arm the re-attach; the `apply_watch` that follows
            // this event (events land before the scan's WatchUpdate) re-attaches
            // playlists + covers by file path against the freshly published library.
            Event::LibraryIdentityRebuilt { root } => {
                tracing::warn!(
                    ?root,
                    "library identity rebuilt; re-attaching user data by path"
                );
                self.identity_rebuilt_notice = Some(root.clone());
                self.identity_reset_pending = true;
            }
        }
    }
}

/// Fold a library swap's id remap into every `TrackId` the UI still holds, so they
/// keep pointing at the SAME songs after a rescan renumbered ids (v9 sorts ids by
/// artist/album, so inserting one album shifts every later id). `map` is the swap's
/// [`soul_player_host::IdRemap`] lookup (`old -> Some(new)`, or `None` when the
/// track is gone). The now-playing panel reads `now_playing_id` to render the
/// current track between the swap and the next `Tick`; without this it would show
/// whatever now sits at the stale id. The OS-media trackers follow so no stale
/// "now playing" toast fires. A ghost (gone) clears to `None`; the next `Tick`
/// confirms whatever the actor is actually playing.
pub(crate) fn remap_held_ids(s: &mut State, map: impl Fn(u32) -> Option<u32>) {
    s.now_playing_id = s.now_playing_id.and_then(&map);
    s.media_last_id = s.media_last_id.and_then(&map);
    s.notify_last_id = s.notify_last_id.and_then(&map);
}

/// Fold a `WatchUpdate` (from add/remove/set-folders) into UI state: refresh the
/// library + Sources list. Playback is deliberately left untouched, managing
/// what's watched is separate from what's playing (the host's own contract).
pub(crate) fn apply_watch(s: &mut State, up: WatchUpdate) {
    s.library = up.views;
    // `up.views` is the host's default (Artist-Album-Track) order; re-apply the
    // user's active sort so a rescan / Sources edit doesn't silently revert the
    // Tracks list while the sort pill stays highlighted.
    reapply_sort(s);
    s.sources = up.sources;
    // Rebuild the Missing files model from the host's ghost list so the Sources
    // card and its review sub-view reflect this scan (a relink/purge removes rows;
    // `set_ghosts` keeps any still-valid selection). Cheap: the ghost list is small
    // and only non-empty when something is actually missing.
    s.missing.set_ghosts(s.host.ghosts());
    // A rescan that renumbered ids (an inserted album shifts every later id):
    // translate the TrackIds the UI still holds (now-playing, OS-media trackers) so
    // they keep pointing at the same songs against the fresh library.
    if let Some(remap) = up.remap.as_ref() {
        remap_held_ids(s, |id| remap.get(id));
    }
    // Clear any stale missing / found-again notices; this scan's own
    // `TracksMissing` / `TracksRelinked` events (if any) are applied right after and
    // re-set them, so a notice always reflects the most recent scan.
    s.missing_notice = None;
    s.found_again_notice = None;
    // Same for the skip notice: this scan's own `TracksSkipped` (if any) lands
    // right after and re-sets it, so a format fixed since the last scan stops
    // being reported rather than lingering forever.
    s.skip_notice = None;
    // The source set just changed (e.g. one was removed): a "too many sources" notice from a
    // blocked add is no longer current.
    s.source_limit_notice = false;
    // A WatchUpdate marks a scan complete, retire the title-bar activity widget.
    s.scan_progress = None;
    adopt_legacy_album_covers(s);
    reconcile_loudness(s);
    // An identity reset this scan (the `Event::LibraryIdentityRebuilt` landed just
    // before this apply): re-attach user data to the fresh identity by file path,
    // now the new library is live and its path identities are recorded (the
    // `adopt_legacy_album_covers` pass above ran `note_album_identity` for every
    // album). Keep the one-time notice set so the Sources page shows it. A later
    // scan with no reset clears a stale notice (the event fires once per reset, so
    // the notice is only ever re-set by a genuine new reset).
    if s.identity_reset_pending {
        s.identity_reset_pending = false;
        reattach_after_identity_reset(s);
    } else {
        s.identity_rebuilt_notice = None;
    }
}

// ── Missing files review sub-view actions (Task 9) ───────────────────────────
//
// The view is render-only; these are the actions it dispatches. The grouping /
// selection / confirm logic lives in `crate::missing::MissingFilesModel`; the
// relink / purge logic lives in the host. These just route between the two.

/// Open the Missing files review sub-view (the Sources card's "Review" action).
pub(crate) fn open_missing_review(s: &mut State) {
    s.settings_missing_open = true;
    s.missing_error = None;
}

/// Close the review sub-view, dropping any pending "Forget…" confirmation, the
/// current selection, and the last error message, so it reopens clean.
pub(crate) fn close_missing_review(s: &mut State) {
    s.settings_missing_open = false;
    s.missing.cancel_confirm();
    s.missing.clear_selection();
    s.missing_error = None;
}

/// Tick / untick one missing row.
pub(crate) fn toggle_missing(s: &mut State, key: crate::missing::GhostKey) {
    s.missing.toggle(key);
}

/// Tick / untick every row in group `i`.
pub(crate) fn toggle_missing_group(s: &mut State, i: usize) {
    s.missing.toggle_group(i);
}

/// Open a "Forget…" confirmation over the current selection (clearing any stale
/// relink error so it does not linger behind the confirmation).
pub(crate) fn ask_forget_missing_selected(s: &mut State) {
    s.missing_error = None;
    s.missing.ask_forget_selected();
}

/// Open a "Forget…" confirmation over every row in group `i`.
pub(crate) fn ask_forget_missing_group(s: &mut State, i: usize) {
    s.missing_error = None;
    s.missing.ask_forget_group(i);
}

/// Dismiss the pending "Forget…" confirmation without forgetting anything.
pub(crate) fn cancel_forget_missing(s: &mut State) {
    s.missing_error = None;
    s.missing.cancel_confirm();
}

/// Confirm the pending "Forget…": purge exactly the confirmed ghosts, one call
/// per source root (nothing else is ever touched), then refresh the model so the
/// forgotten rows leave the list. Purge is a cache edit plus a durable identity
/// write (no rescan), so it runs inline. A root whose purge could not be
/// persisted is rolled back by the host and surfaced as a localized message, so a
/// confirmed Forget never silently reappears next scan: its row stays (the refresh
/// below reads the rolled-back cache) alongside the error.
pub(crate) fn confirm_forget_missing(s: &mut State) {
    let Some(by_root) = s.missing.take_confirm() else {
        return;
    };
    let mut failure: Option<soul_player_host::RelinkFailure> = None;
    for (root, uids) in by_root {
        if let Err(e) = s.host.purge_ghosts(&root, &uids) {
            failure = Some(e);
        }
    }
    let ghosts = s.host.ghosts();
    s.missing.set_ghosts(ghosts);
    s.missing_error =
        failure.map(|f| crate::missing::MissingFilesModel::relink_failure_message(&f));
}

/// Relink missing ghost `uid` in `root` to the file the user picked at `path`.
/// On success the host republishes the library (its watch broadcast refreshes the
/// rest of the UI) and the model is refreshed here so the row leaves the list at
/// once. On failure a localized message is shown and nothing changes.
pub(crate) fn relink_missing(s: &mut State, root: PathBuf, uid: u32, path: PathBuf) {
    match s.host.relink_ghost(&root, uid, &path) {
        Ok(_) => {
            s.missing_error = None;
            let ghosts = s.host.ghosts();
            s.missing.set_ghosts(ghosts);
        }
        Err(failure) => {
            s.missing_error = Some(crate::missing::MissingFilesModel::relink_failure_message(
                &failure,
            ));
        }
    }
}

/// Build the heal fixes for a resolved playlist: for each entry the resolver matched
/// onto a live track by a weaker key than its (now stale) ref (locator / audio key /
/// MBID, [`ResolvedPlaylist::healable`]), the current `(track_ref, audio_key,
/// locator)` of that track, so a later resolution goes straight by ref. An entry
/// that resolved by its ref, by nothing, or ambiguously yields no fix (stays
/// untouched). The caller applies these through [`PlaylistStore::heal`] (one write
/// per playlist, idempotent).
fn heal_fixes(
    host: &PlayerHandle,
    resolved: &soul_player_host::ResolvedPlaylist,
) -> Vec<playlists::EntryFix> {
    (0..resolved.resolved.len())
        .filter(|&i| resolved.healable(i))
        .filter_map(|i| {
            let id = resolved.resolved[i]?;
            Some(playlists::EntryFix {
                index: i,
                track_ref: host.persistent_ref(id)?,
                audio_key: host.audio_key(id).map(soul_player_host::HexU64),
                locator: host.locator_of(id)?,
            })
        })
        .collect()
}

/// Re-attach user data to a root's rebuilt identity BY FILE PATH, after an identity
/// reset re-minted its `source_uid` (so every stored `(source_uid, uid)` /
/// `(source_uid, album_uid)` ref is stale). Runs once per reset, from
/// [`apply_watch`], against the freshly published library:
///
/// - **Playlists** re-resolve each stale ref through the locator / audio-key / MBID
///   fallbacks ([`PlayerHandle::resolve_playlist`]) and HEAL onto the live track, so
///   the entry points at the same song under its new ref (not missing).
/// - **Custom album covers** re-attach from `covers/index.tsv` (the path identity a
///   cover was stored under) to the album's new uid stem
///   ([`covers::CoverStore::reattach_by_path`]), copied losslessly.
///
/// Nothing is read through the old uids: the new uids are resolved from the live
/// catalog, and only a path identity bridges the old and new covers.
fn reattach_after_identity_reset(s: &mut State) {
    // Heal every playlist against the new library. Clone each playlist's entries so
    // the resolve (borrows the host) and the heal (borrows the store mutably) don't
    // overlap the immutable store borrow.
    let ids: Vec<playlists::PlaylistId> = s.playlists.list().iter().map(|p| p.id).collect();
    for id in ids {
        let Some(entries) = s.playlists.get(id).map(|p| p.entries.clone()) else {
            continue;
        };
        let resolved = s.host.resolve_playlist(&entries);
        let fixes = heal_fixes(&s.host, &resolved);
        if !fixes.is_empty() {
            s.playlists.heal(id, fixes);
        }
    }
    // Re-attach custom album covers by their stable path identity. `grouped_albums`
    // has already stamped each album's fresh uid identity + path key (the cache was
    // refilled against the new library above).
    let albums = s.grouped_albums();
    let reattached = s.covers.reattach_by_path(
        albums
            .iter()
            .map(|a| (&a.identity, a.identity_key.as_str())),
    );
    if reattached > 0 {
        tracing::info!(
            reattached,
            "re-attached custom album covers by path after an identity reset"
        );
    }
}

/// After a scan lands, reconcile the loudness caches against the live library:
/// migrate any legacy path-keyed `loudness_cache.txt` entries into the audio-key
/// `loudness.v2.tsv` (one-time, lossless, idempotent), then re-seed the host's live
/// loudness map from v2 so a moved / retagged track keeps its measured loudness in the
/// column + the next bake, and warm the backend's path-keyed ReplayGain cache for the
/// untagged tracks now on disk (so a moved track's gain survives without a
/// re-analysis). A no-op on an empty library (headless unit tests).
fn reconcile_loudness(s: &State) {
    let live = s.host.library_audio_keys(); // (absolute path, audio key)
    if live.is_empty() {
        return;
    }
    config::migrate_legacy_loudness(&live);
    let v2 = config::load_loudness_v2();
    if v2.is_empty() {
        return;
    }
    // Overlay by audio key (display + the next bake).
    s.host.seed_loudness_v2(v2.clone());
    // Warm the backend's path-keyed RG cache for the tracks on disk now.
    let by_key: std::collections::HashMap<u64, TrackLoudness> = v2.into_iter().collect();
    let by_path: Vec<(PathBuf, TrackLoudness)> = live
        .iter()
        .filter_map(|(p, k)| by_key.get(k).map(|m| (p.clone(), *m)))
        .collect();
    if !by_path.is_empty() {
        s.host.seed_loudness(by_path);
    }
}

/// Whether every configured source has landed: the startup scan landed, no
/// scan running, no remote connect or reconnect in flight, every listed source enabled and reachable, and every configured
/// remote listed. Until then an album that showed a legacy title-keyed cover
/// may still be missing, so the legacy file is not retired yet.
#[cfg(test)]
fn source_set_complete(s: &State) -> bool {
    incomplete_sources(s).is_empty()
}

/// The track an album's durable identity is derived from: its first track in
/// disc/track order (`Album::ids` is sorted so), which no library sort axis
/// changes. Falls back to the cover track for an album without members.
fn identity_rep(album: &views::albums::Album) -> u32 {
    album.ids.first().copied().unwrap_or(album.cover_id)
}

/// Apply the host-derived durable [`covers::AlbumIdentity`] to each grouped album,
/// given its representative `(id, title)` pairs. The one host lock (over all albums)
/// lives here, so both the UI-thread stamp and the off-thread [`build_grouped_albums`]
/// share one rule.
fn apply_album_identities(
    host: &PlayerHandle,
    albums: &mut [views::albums::Album],
    reps: &[(u32, &str)],
) {
    let keys = host.album_identities(reps);
    for (album, key) in albums.iter_mut().zip(keys) {
        // A real album keys its cover on its durable (source_uid, album_uid) so
        // the cover follows a retag / renumber / move; an ephemeral source
        // (source_uid == 0) mints no uids, so it falls back to the path identity.
        album.identity = match album.album_ref {
            Some(r) if r.source_uid != 0 => covers::AlbumIdentity::Uid {
                source_uid: r.source_uid,
                album_uid: r.album_uid,
            },
            _ => covers::AlbumIdentity::new(key.clone()),
        };
        album.identity_key = key;
    }
}

/// Group the library into albums AND stamp their durable identities, OFF the UI thread
/// (the warm worker, F-P1). Mirrors the body of [`State::grouped_albums`] but takes its
/// inputs by value so it is `Send`: the representative titles come from a fresh
/// `id -> album title` map built from `lib` (the UI-thread path uses the memoized `track`
/// index instead, which a worker has no access to). Returns an owned `Vec<Album>` the
/// pump wraps in an `Rc` on the UI thread.
pub(crate) fn build_grouped_albums(
    lib: &[TrackView],
    host: &PlayerHandle,
) -> Vec<views::albums::Album> {
    use std::collections::HashMap;
    let mut albums = views::albums::group_albums(lib);
    let title_by_id: HashMap<u32, &str> = lib
        .iter()
        .map(|t| (t.id, t.album.as_deref().unwrap_or("")))
        .collect();
    let reps: Vec<(u32, &str)> = albums
        .iter()
        .map(|a| {
            let rep = identity_rep(a);
            (rep, *title_by_id.get(&rep).unwrap_or(&""))
        })
        .collect();
    apply_album_identities(host, &mut albums, &reps);
    albums
}

/// Group the library into artists OFF the UI thread (the warm worker, F-P1). A thin
/// wrapper over [`views::artists::group_artists`] (no identity stamping) kept here so
/// the warm module calls one build entry point per model.
pub(crate) fn build_grouped_artists(lib: &[TrackView]) -> Vec<views::artists::Artist> {
    views::artists::group_artists(lib)
}

/// Resolve a playlist's entries against the live library OFF the UI thread (the warm
/// worker, F-P1): `host.resolve_playlist` rebuilds a whole-catalog locator map
/// (O(library)), which the virtualized detail page must not pay on its first frame.
/// Returns the owned `ResolvedPlaylist` the pump wraps in an `Rc`.
pub(crate) fn build_resolved_playlist(
    host: &PlayerHandle,
    entries: &[soul_player_host::PlaylistEntry],
) -> soul_player_host::ResolvedPlaylist {
    host.resolve_playlist(entries)
}

/// Build an album's scan (side-image) model OFF the UI thread (the warm worker, F-P1) from an
/// ALREADY-LISTED side set, so the warm job lists the album's sides ONCE (for both the side-set
/// digest AND the model). Drops the side the header already shows as the cover, and returns
/// `None` when the album has no browsable image sides. Mirrors the build half of
/// [`State::scan_model`].
pub(crate) fn scan_model_from_views(
    host: &PlayerHandle,
    album: AlbumUidRef,
    views: &[soul_player_host::SideView],
) -> Option<scans::ScanModel> {
    if views
        .iter()
        .any(|v| v.kind == soul_player_host::SideKind::Image)
    {
        let cover_side = host.album_cover_side_index(album);
        let model = scans::build_scan_model(views, album, cover_side);
        (!model.items.is_empty()).then_some(model)
    } else {
        None
    }
}

/// What keeps the source set from being complete (see [`source_set_complete`]):
/// the restored library's startup scan still pending, a scan in progress, a
/// connect in flight, each reconnecting remote, each disabled or unreachable
/// source, and each configured remote not listed yet. Remote URLs compare
/// normalized (`views::settings::normalize_remote_url`, case-insensitive), so a
/// persisted `http://h/` and a live `http://h` are one source.
fn incomplete_sources(s: &State) -> Vec<String> {
    use views::settings::normalize_remote_url as norm;
    let same = |a: &str, b: &str| norm(a).eq_ignore_ascii_case(norm(b));
    let mut out = Vec::new();
    if s.startup_scan_pending {
        out.push("the restored library (startup scan pending)".to_string());
    }
    if s.scan_progress.is_some() {
        out.push("a library scan in progress".to_string());
    }
    if s.remote_connecting {
        out.push("a remote being added".to_string());
    }
    out.extend(
        s.remote_reconnecting
            .iter()
            .map(|u| format!("{u} (reconnecting)")),
    );
    for x in s.sources.iter().filter(|x| !(x.enabled && x.available)) {
        let name = match &x.kind {
            soul_player_host::SourceKind::Remote { url } => url.clone(),
            soul_player_host::SourceKind::Local { path } => path.display().to_string(),
        };
        let why = if x.enabled { "unreachable" } else { "disabled" };
        out.push(format!("{name} ({why})"));
    }
    for u in &s.remote_urls {
        let listed = s.sources.iter().any(
            |x| matches!(&x.kind, soul_player_host::SourceKind::Remote { url } if same(url, u)),
        );
        if !listed {
            out.push(format!("{u} (not connected yet)"));
        }
    }
    out
}

/// Record `now`, the sources a legacy-cover retirement waits for (empty when
/// none), in `last`; `true` when a non-empty set differs from the one recorded,
/// i.e. when the deferral is worth logging.
fn deferral_changed(last: &mut Vec<String>, now: &[String]) -> bool {
    if now.is_empty() {
        last.clear();
        return false;
    }
    if last.as_slice() == now {
        return false;
    }
    *last = now.to_vec();
    true
}

/// Reconcile the custom album covers against the albums now in the library: note
/// each album's stable path identity (so a freshly-set uid cover is recorded in
/// `covers/index.tsv` for a post-reset re-attach), then adopt any pre-v9
/// (`albumid-`/`album-`) covers to their album uid (see
/// `CoverStore::adopt_identity_covers`). A cheap no-op while the library is empty
/// and once no legacy covers remain, so every library replacement calls it.
pub(crate) fn adopt_legacy_album_covers(s: &mut State) {
    if s.library.is_empty() {
        return;
    }
    let albums = s.grouped_albums();
    for a in albums.iter() {
        s.covers.note_album_identity(&a.identity, &a.identity_key);
    }
    if !s.covers.has_legacy_album_covers() {
        return;
    }
    let incomplete = incomplete_sources(s);
    let out = s.covers.adopt_identity_covers(
        albums
            .iter()
            .map(|a| (&a.identity, a.identity_key.as_str(), a.name.as_str())),
        incomplete.is_empty(),
    );
    let waiting: &[String] = if out.kept > 0 { &incomplete } else { &[] };
    if deferral_changed(&mut s.cover_retirement_waiting, waiting) {
        tracing::info!(
            incomplete = %incomplete.join(", "),
            "deferring retirement of pre-v9 album covers until every source has landed"
        );
    }
    if out.adopted > 0 || out.retired > 0 {
        tracing::info!(
            adopted = out.adopted,
            retired = out.retired,
            kept = out.kept,
            "migrated pre-v9 album covers to album uids"
        );
    }
}

/// Apply a `WatchUpdate` and persist the new source set (with each source's
/// enabled flag), used by the Sources add/remove/enable handlers. Kept separate
/// from the pure `apply_watch` so unit tests never touch the user's config on disk.
pub(crate) fn apply_and_save(s: &mut State, up: WatchUpdate) {
    apply_watch(s, up);
    let entries: Vec<(PathBuf, bool)> = s
        .sources
        .iter()
        .map(|x| (x.path.clone(), x.enabled))
        .collect();
    config::save_sources_enabled(&entries);
    // The rescan this mutation triggered already persisted each root's identity
    // durably (persist before publish) and scheduled its metadata flush through the
    // host's `ScanStatePersister`, so there is nothing to save here any more.
}

/// Whether to pre-warm the output device at startup (see [`apply_startup_scan`]). Pre-warm
/// ONLY in shared mode: WASAPI exclusive output is one-client-per-device, so opening the
/// device before the user plays anything would seize the DAC from other apps the instant the
/// app launches. An exclusive user's device opens on their first play instead; the device-open
/// cache already trims that cost. No point pre-warming an empty library either (nothing to play).
fn should_prewarm(library_empty: bool, exclusive: bool) -> bool {
    !library_empty && !exclusive
}

/// The restored library's first scan landed: apply it like any Sources edit, then open any
/// files the OS handed us while it ran.
pub(crate) fn apply_startup_scan(s: &mut State, up: WatchUpdate) {
    // Cleared first: the apply below runs the legacy-cover adoption pass, which
    // may retire covers only once the restored library is in (see `incomplete_sources`).
    s.startup_scan_pending = false;
    apply_and_save(s, up);
    tracing::debug!(
        library = s.library.len(),
        queued = s.pending_open.len(),
        "startup scan landed"
    );
    // Pre-warm the audio pipeline now that a library exists: spawn the actor so the output
    // device opens in the BACKGROUND (the device open is seconds on a slow WASAPI/Bluetooth
    // endpoint), instead of making the user's FIRST play wait the whole open. Non-blocking:
    // it just spawns the pump thread; the open happens there, off the UI thread. Skipped in
    // exclusive mode so we don't seize the one-client-per-device DAC before the user plays
    // (see `should_prewarm`).
    if should_prewarm(s.library.is_empty(), s.exclusive) {
        s.host.prewarm();
    }
    let waiting = std::mem::take(&mut s.pending_open);
    if !waiting.is_empty() {
        open_files::open(s, waiting);
    }
}

/// Run a library-rescanning host op **off the UI thread**, then apply its result
/// back on the UI thread. The old synchronous Sources handlers ran the whole scan
/// inline, freezing the window; this keeps the UI responsive AND lets the title-bar
/// activity widget animate, the host broadcasts scan progress from the scanning
/// thread, and `on_scan_progress` marshals it onto the UI. Falls back to a
/// synchronous call when there is no `app_handle` (headless tests), so behaviour
/// there is unchanged.
pub(crate) fn scan_in_background(
    s: &mut State,
    op: impl FnOnce(&PlayerHandle) -> anyhow::Result<WatchUpdate> + Send + 'static,
    apply: fn(&mut State, WatchUpdate),
    on_err: fn(&mut State, anyhow::Error),
) {
    match s.app_handle.clone() {
        Some(handle) => {
            let host = s.host.clone();
            std::thread::spawn(move || match op(&host) {
                Ok(up) => handle.update(move |s: &mut State, _tx: &mut Tx| apply(s, up)),
                // A dropped Err used to be invisible AND could wedge gating state
                // (see `startup_scan_failed`); marshal it back so the handler runs on
                // the UI thread.
                Err(e) => handle.update(move |s: &mut State, _tx: &mut Tx| on_err(s, e)),
            });
        }
        None => match op(&s.host) {
            Ok(up) => apply(s, up),
            Err(e) => on_err(s, e),
        },
    }
}

/// Default failure handler for a background scan: record it. Most scans (a Sources
/// rescan, enable/disable, add/remove a folder) have no gating to unwind, so the only
/// bug was the silent drop that made a failure undiagnosable.
pub(crate) fn log_scan_error(_s: &mut State, e: anyhow::Error) {
    tracing::error!(error = %e, "background library scan failed");
}

/// Failure handler for the one-shot startup scan. Besides logging, it must release
/// the open gate: `startup_scan_pending` is otherwise cleared ONLY by
/// [`apply_startup_scan`], so a dropped Err left it stuck true forever, and every OS
/// "Open With" file queued to `pending_open` without ever playing (and prewarm never
/// ran). Mirror the success path's tail: release the gate, prewarm, and retry any
/// queued opens against whatever library we have.
pub(crate) fn startup_scan_failed(s: &mut State, e: anyhow::Error) {
    tracing::error!(
        error = %e,
        queued = s.pending_open.len(),
        "startup library scan failed; releasing the open gate"
    );
    s.startup_scan_pending = false;
    if should_prewarm(s.library.is_empty(), s.exclusive) {
        s.host.prewarm();
    }
    let waiting = std::mem::take(&mut s.pending_open);
    if !waiting.is_empty() {
        open_files::open(s, waiting);
    }
}

/// The palette for the currently selected theme.
pub(crate) fn current_palette(s: &State, system_dark: bool) -> theme::Palette {
    // Always the active theme, so the app chrome (and the editor modal, which
    // renders inside it) stays on one consistent theme. The theme being edited
    // is previewed in the editor's own preview pane + colour picker, not by
    // recolouring everything behind the modal (which read as "wrong theme" when
    // editing a theme other than the active one). On save the new theme becomes
    // active and applies everywhere at once.
    theme::resolve_palette(&s.active_theme, &s.custom_themes, system_dark)
}

/// Set + persist the selected theme (used by the Appearance theme picker).
pub(crate) fn set_active_theme(s: &mut State, id: String) {
    s.active_theme = id.clone();
    s.theme_feedback = None;
    config::save_active_theme(&id);
}

/// Parse + validate + add/replace a custom theme from JSON text, then select it.
/// Returns the validation result (errors or warnings) for the UI banner. On a
/// hard error nothing is added. The pure core, so it is unit-testable without a
/// file dialog.
pub(crate) fn import_theme_json(s: &mut State, json: &str) -> theme::ValidationResult {
    let spec: theme::ThemeSpec = match serde_json::from_str(json) {
        Ok(spec) => spec,
        Err(_) => {
            return theme::ValidationResult {
                errors: vec![theme::ThemeIssue::NotJson],
                warnings: Vec::new(),
            };
        }
    };
    let result = theme::validate_spec(&spec);
    if !result.errors.is_empty() {
        return result;
    }
    let _ = config::save_custom_theme(&spec);
    s.custom_themes.retain(|t| t.id != spec.id);
    s.custom_themes.push(spec.clone());
    s.custom_themes.sort_by_key(|t| t.name.to_lowercase());
    set_active_theme(s, spec.id);
    result
}

/// Import a theme from a file the user picked, surfacing the outcome as the
/// theme banner.
pub(crate) fn import_theme_file(s: &mut State, path: &std::path::Path) {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let result = import_theme_json(s, &text);
            s.theme_feedback = Some(result);
        }
        Err(_) => {
            s.theme_feedback = Some(theme::ValidationResult {
                errors: vec![theme::ThemeIssue::Unreadable],
                warnings: Vec::new(),
            });
        }
    }
}

/// Write a custom theme to the path the user chose (pretty-printed JSON).
pub(crate) fn export_theme_file(spec: &theme::ThemeSpec, path: &std::path::Path) {
    if let Ok(json) = serde_json::to_string_pretty(spec) {
        let _ = std::fs::write(path, json);
    }
}

/// Arm the in-card delete confirmation for a custom theme.
pub(crate) fn ask_delete_theme(s: &mut State, id: String) {
    s.theme_delete_confirm = Some(id);
}

/// Dismiss the delete confirmation without deleting.
pub(crate) fn cancel_delete_theme(s: &mut State) {
    s.theme_delete_confirm = None;
}

/// Delete a custom theme: remove its file and its entry, and if it was active,
/// fall back to following the system theme.
pub(crate) fn delete_custom_theme(s: &mut State, id: &str) {
    config::delete_custom_theme(id);
    s.custom_themes.retain(|t| t.id != id);
    s.theme_delete_confirm = None;
    if s.active_theme == id {
        set_active_theme(s, "system".to_string());
    }
}

/// The in-progress theme the editor modal is building.
pub(crate) struct ThemeEditState {
    pub draft: theme::ThemeSpec,
    /// `Some(old_id)` when editing an existing custom theme (its id is kept).
    pub editing_existing: Option<String>,
}

/// Open the editor on a new theme, seeded from the current theme's colours.
pub(crate) fn open_theme_editor_new(s: &mut State, system_dark: bool) {
    let mut draft = theme::resolve_spec(&s.active_theme, &s.custom_themes, system_dark);
    draft.author = None;
    draft.id = String::new(); // assigned (slugified) on save
    draft.name = t!("settings.themeNewName").to_string();
    s.theme_name_buf = rune::TextEdit::new(&draft.name);
    s.theme_editor = Some(ThemeEditState {
        draft,
        editing_existing: None,
    });
    s.theme_edit_token = None;
    s.theme_feedback = None;
}

/// Fork a theme (built-in or custom) into a new, editable custom theme seeded
/// from its colours. This is how a built-in is "edited": you cannot change the
/// built-in itself, so Edit on it opens a copy.
pub(crate) fn open_theme_editor_fork(s: &mut State, source_id: &str, system_dark: bool) {
    s.theme_delete_confirm = None;
    let mut draft = theme::resolve_spec(source_id, &s.custom_themes, system_dark);
    let base = draft.name.clone();
    draft.author = None;
    draft.id = String::new();
    draft.name = t!("settings.themeCopyName", name => base).to_string();
    s.theme_name_buf = rune::TextEdit::new(&draft.name);
    s.theme_editor = Some(ThemeEditState {
        draft,
        editing_existing: None,
    });
    s.theme_edit_token = None;
    s.theme_feedback = None;
}

/// Open the editor on an existing custom theme.
pub(crate) fn open_theme_editor_edit(s: &mut State, id: &str) {
    s.theme_delete_confirm = None;
    let Some(spec) = s.custom_themes.iter().find(|t| t.id == id).cloned() else {
        return;
    };
    s.theme_name_buf = rune::TextEdit::new(&spec.name);
    s.theme_editor = Some(ThemeEditState {
        draft: spec,
        editing_existing: Some(id.to_string()),
    });
    s.theme_edit_token = None;
    s.theme_feedback = None;
}

/// Open the colour picker on token `i`: seed the hex buffer and the working HSV
/// from its current value. Commits (and closes) any token already open first, so
/// clicking a second swatch moves the picker there.
pub(crate) fn theme_edit_token_start(s: &mut State, i: usize) {
    commit_theme_token(s);
    let Some(ed) = s.theme_editor.as_ref() else {
        return;
    };
    let hex = ed.draft.colors.get(i).to_string();
    s.theme_edit_buf = rune::TextEdit::new(&hex);
    s.theme_edit_buf.anchor = 0; // select-all so typing replaces
    s.theme_edit_hsv = Some(theme::hex_to_hsv(&hex).unwrap_or([0.0, 0.0, 0.0]));
    s.theme_edit_token = Some(i);
}

/// Normalize the hex buffer (prepend a missing `#`) and write it into the open
/// token, without closing the picker. The raw text is kept even if it is not
/// valid hex, so the editor can still flag it.
fn write_open_token_hex(s: &mut State) {
    let Some(i) = s.theme_edit_token else {
        return;
    };
    let mut v = s.theme_edit_buf.text.trim().to_string();
    if !v.is_empty() && !v.starts_with('#') {
        v = format!("#{v}");
    }
    if let Some(ed) = s.theme_editor.as_mut() {
        ed.draft.colors.set(i, v);
    }
}

/// Commit the hex the user typed and re-seed the working HSV from it, so the
/// saturation/value field and hue bar follow a pasted or typed colour. Keeps the
/// picker open (unlike [`commit_theme_token`]).
pub(crate) fn theme_commit_hex(s: &mut State) {
    write_open_token_hex(s);
    if let Some(i) = s.theme_edit_token
        && let Some(ed) = s.theme_editor.as_ref()
        && let Some(hsv) = theme::hex_to_hsv(ed.draft.colors.get(i))
    {
        s.theme_edit_hsv = Some(hsv);
    }
}

/// Write `hsv` to the open token: store it as the working HSV, derive the hex,
/// set it on the draft, and mirror it into the hex buffer so the field updates
/// as the sliders move.
fn apply_picker_hsv(s: &mut State, hsv: [f32; 3]) {
    let Some(i) = s.theme_edit_token else {
        return;
    };
    s.theme_edit_hsv = Some(hsv);
    let hex = theme::hsv_to_hex(hsv);
    if let Some(ed) = s.theme_editor.as_mut() {
        ed.draft.colors.set(i, hex.clone());
    }
    s.theme_edit_buf = rune::TextEdit::new(&hex);
}

/// The picker's current working HSV (live value, else derived from the open
/// token's hex, else black).
fn picker_hsv(s: &State) -> [f32; 3] {
    s.theme_edit_hsv
        .or_else(|| {
            let i = s.theme_edit_token?;
            let ed = s.theme_editor.as_ref()?;
            theme::hex_to_hsv(ed.draft.colors.get(i))
        })
        .unwrap_or([0.0, 0.0, 0.0])
}

/// Picker: set the saturation + value (the 2D field) while keeping the hue.
pub(crate) fn theme_picker_set_sv(s: &mut State, sat: f32, val: f32) {
    let [h, _, _] = picker_hsv(s);
    apply_picker_hsv(s, [h, sat.clamp(0.0, 1.0), val.clamp(0.0, 1.0)]);
}

/// Picker: set the hue (the rainbow bar) while keeping saturation + value.
pub(crate) fn theme_picker_set_hue(s: &mut State, hue: f32) {
    let [_, sat, val] = picker_hsv(s);
    apply_picker_hsv(s, [hue.rem_euclid(360.0), sat, val]);
}

/// Close the colour picker, committing the open token's value.
pub(crate) fn close_theme_picker(s: &mut State) {
    commit_theme_token(s);
}

/// Commit the open token edit into the draft and close the picker (normalizing a
/// missing `#`). Keeps the raw text even if it is not valid hex, so the editor
/// can flag it.
pub(crate) fn commit_theme_token(s: &mut State) {
    if s.theme_edit_token.is_none() {
        return;
    }
    write_open_token_hex(s);
    s.theme_edit_token = None;
    s.theme_edit_hsv = None;
}

/// Toggle the draft's dark flag (affects the preview background and grouping).
pub(crate) fn theme_editor_toggle_dark(s: &mut State) {
    if let Some(ed) = s.theme_editor.as_mut() {
        ed.draft.dark = !ed.draft.dark;
    }
}

/// The draft as it currently stands (name from the live buffer, id resolved),
/// for validation and the live preview. Does not mutate state.
pub(crate) fn theme_editor_draft(s: &State) -> Option<theme::ThemeSpec> {
    let ed = s.theme_editor.as_ref()?;
    let mut draft = ed.draft.clone();
    let name = s.theme_name_buf.text.trim();
    if !name.is_empty() {
        draft.name = name.to_string();
    }
    draft.id = match &ed.editing_existing {
        Some(old) => old.clone(),
        None => theme::slug(&draft.name),
    };
    Some(draft)
}

/// True when a NEW theme's name would clash with an existing custom theme (its
/// slugged id is already taken). Editing keeps its own id, so it never clashes.
/// Built-in-name clashes are reported separately by `validate_spec` (reserved id).
pub(crate) fn theme_name_collides(s: &State, draft: &theme::ThemeSpec) -> bool {
    let Some(ed) = s.theme_editor.as_ref() else {
        return false;
    };
    ed.editing_existing.is_none() && s.custom_themes.iter().any(|t| t.id == draft.id)
}

/// Save the editor's draft. On a duplicate name or a validation error (bad hex or
/// a failing critical contrast pair) the editor stays open and the problem shows;
/// otherwise the theme is written, added/updated, selected, and the editor closes.
pub(crate) fn save_theme_editor(s: &mut State) {
    commit_theme_token(s);
    let Some(draft) = theme_editor_draft(s) else {
        return;
    };
    // A duplicate name is reported by the editor's own live check (localized);
    // refuse the save so the button can't bypass it.
    if theme_name_collides(s, &draft) {
        return;
    }
    let result = theme::validate_spec(&draft);
    if !result.errors.is_empty() {
        s.theme_feedback = Some(result);
        return;
    }
    let _ = config::save_custom_theme(&draft);
    s.custom_themes.retain(|t| t.id != draft.id);
    s.custom_themes.push(draft.clone());
    s.custom_themes.sort_by_key(|t| t.name.to_lowercase());
    s.theme_editor = None;
    s.theme_edit_token = None;
    s.theme_edit_hsv = None;
    s.theme_feedback = None;
    set_active_theme(s, draft.id);
}

/// Close the editor without saving.
pub(crate) fn close_theme_editor(s: &mut State) {
    s.theme_editor = None;
    s.theme_edit_token = None;
    s.theme_edit_hsv = None;
}

/// Set + persist the album-year source (used by the Appearance settings buttons).
pub(crate) fn set_album_year(s: &mut State, src: config::AlbumYearSource) {
    s.album_year = src;
    config::save_album_year(src);
}

/// Set + persist whether the library shows the per-track loudness columns (DR + LUFS),
/// used by the Appearance settings toggle. Hiding them also clears an active loudness
/// sort and reverts to the baked axis order: the DR/Loudness pills vanish with the
/// columns, so the list must not keep sorting by now-hidden data.
pub(crate) fn set_show_loudness_columns(s: &mut State, show: bool) {
    s.show_loudness_columns = show;
    config::save_show_loudness_columns(show);
    if !show && s.loudness_sort.is_some() {
        s.loudness_sort = None;
        s.library = s.host.views_by(s.sort_axis);
    }
}

/// Set + persist whether closing the window keeps Soul Player running in the tray,
/// used by the Behavior settings toggle.
pub(crate) fn set_minimize_to_tray(s: &mut State, on: bool) {
    s.minimize_to_tray = on;
    config::save_minimize_to_tray(on);
}

/// What a window-close should do: either hide the window (keep running in the tray) or
/// quit the process. The decision is a pure function of the preference and whether this
/// close is part of a genuine app-quit, so it is unit-testable without a real window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CloseAction {
    /// Keep the app, its state, and playback alive; the window hides to the tray.
    Hide,
    /// Flush and quit the process.
    Quit,
}

/// Decide what the window's close button does. With `App::keep_running()` set, a close
/// hides the window UNLESS `on_close` quits, so this gates that: hide only when the
/// minimize-to-tray preference is on, this is an ordinary window close, AND there is a
/// restore affordance (`tray_present`) so the app is never stranded hidden with no way
/// back. A genuine app-quit (tray "Quit", Cmd+Q, OS shutdown; `rune::quitting()`) always
/// quits, and with the preference off a close quits exactly as before the feature.
pub(crate) fn close_action(
    minimize_to_tray: bool,
    quitting: bool,
    tray_present: bool,
) -> CloseAction {
    if minimize_to_tray && !quitting && tray_present {
        CloseAction::Hide
    } else {
        CloseAction::Quit
    }
}

/// Whether a hidden window has a visible way back: the system tray on Windows/Linux (only
/// once it was actually created; creation can fail, e.g. no StatusNotifier host), or the
/// Dock on macOS (always present, and it reopens a `keep_running`-hidden window). Gates
/// hide-to-tray so a close never leaves the app running invisibly with no restore path.
fn tray_present() -> bool {
    #[cfg(not(target_os = "macos"))]
    {
        TRAY.lock().is_ok_and(|g| g.is_some())
    }
    #[cfg(target_os = "macos")]
    {
        true
    }
}

/// Arm the one-time "still running in the tray" hint so it renders on the next restore,
/// unless it has already been shown (`tray_hint_seen`, persisted). Deliberately does NOT
/// persist `seen` here: a user who hides, never reopens, then quits from the tray would
/// otherwise burn the hint without ever seeing it. `seen` is persisted in
/// [`dismiss_tray_hint`], once the banner has actually been shown and acknowledged.
fn note_first_hide_to_tray(s: &mut State) {
    if !s.tray_hint_seen {
        s.tray_hint_pending = true;
    }
}

/// Dismiss the one-time tray hint and record, persistently, that it has now been shown, so
/// it never appears again. Called from the toast's ✕ / "Turn off" (see `views::toast`).
pub(crate) fn dismiss_tray_hint(s: &mut State) {
    s.tray_hint_pending = false;
    if !s.tray_hint_seen {
        s.tray_hint_seen = true;
        config::save_tray_hint_seen(true);
    }
}

/// Set + persist the library indexing-speed mode and apply it to the host (takes
/// effect on the next scan). Used by the Sources settings control.
pub(crate) fn set_indexing_mode(s: &mut State, mode: IndexingMode) {
    s.indexing_mode = mode;
    s.host.set_indexing_mode(mode);
    config::save_indexing_mode(mode.as_config());
}

/// Set + persist the background loudness-analysis mode and apply it to the host (Off stops
/// the sweep; Throttled yields to playback; Full runs flat-out). Used by the Settings control.
pub(crate) fn set_loudness_analysis_mode(s: &mut State, mode: LoudnessAnalysisMode) {
    s.loudness_mode = mode;
    s.host.set_loudness_analysis_mode(mode);
    config::save_loudness_analysis(mode.as_config());
}

/// Switch the active Settings category (ephemeral, not persisted). Used by the
/// settings page's category rail. Switching TO Music Data (where the Sources
/// card, and its remote health/telemetry, lives) also kicks an on-demand
/// [`refresh_remote_health`], so health isn't stale the first time this
/// session's Sources panel is seen; the periodic poller alone could be up to
/// its whole interval late.
pub(crate) fn set_settings_tab(s: &mut State, tab: SettingsTab) {
    s.settings_tab = tab;
    if tab == SettingsTab::MusicData {
        refresh_remote_health(s);
    }
}

/// How often the periodic poller (spawned in `main`) re-probes every remote
/// source's health. A tradeoff between freshness and not hammering a remote
/// with pings, the program spec calls for "~30 s".
const REMOTE_HEALTH_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// How often the device-refresh loop (spawned in `main`) re-enumerates the output devices so
/// the picker reflects a plugged/unplugged device. Gentle enough not to hammer the audio stack,
/// frequent enough that an unplug updates the list within a few seconds. Self-paced (the loop
/// sleeps this long AFTER each enumeration), so a slow cpal enumeration can never overlap itself,
/// and the gap keeps the background enumeration from contending with a live device-open (cpal's
/// WASAPI enumeration can be multi-second on a Bluetooth-heavy system).
const OUTPUT_DEVICE_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Refresh every remote source's health off the UI thread. Mirrors
/// [`scan_in_background`]'s shape (and the `connect_remote_source` thread): the
/// network probe, [`PlayerHandle::refresh_remote_health`], one blocking `GET
/// /v0/ping` per remote, runs on a spawned background thread; its fresh
/// [`PlayerHandle::sources`] folds back onto `State::sources` via
/// `AppHandle::update`. Guarded by `remote_health_refreshing` so the periodic
/// poller (spawned in `main`) and an on-demand refresh (opening Settings →
/// Music Data, see [`set_settings_tab`]) can never have two probes in flight
/// at once, racing which result lands last. A no-op while one is already
/// running. Falls back to an inline call with no `app_handle` (headless tests).
pub(crate) fn refresh_remote_health(s: &mut State) {
    if s.remote_health_refreshing {
        return;
    }
    s.remote_health_refreshing = true;
    match s.app_handle.clone() {
        Some(handle) => {
            let host = s.host.clone();
            std::thread::spawn(move || {
                let sources = host.refresh_remote_health();
                handle.update(move |s: &mut State, _tx: &mut Tx| {
                    seed_synced_baseline(s, &sources);
                    s.sources = sources;
                    s.remote_health_refreshing = false;
                    // This probe may have seen a remote's catalog advance past
                    // our last sync, auto-pull those so the track list stays
                    // current without the user pressing Sync-now (the periodic
                    // "rescan the server" behaviour).
                    for url in remotes_needing_sync(s) {
                        reconnect_remote_now(s, url);
                    }
                });
            });
        }
        None => {
            let sources = s.host.refresh_remote_health();
            seed_synced_baseline(s, &sources);
            s.sources = sources;
            s.remote_health_refreshing = false;
            for url in remotes_needing_sync(s) {
                reconnect_remote_now(s, url);
            }
        }
    }
}

/// Seed `State::remote_synced_index` for any remote whose health has never
/// been read before (the Inc 6 "update available" cue's baseline): the
/// first time a remote's `index_version` is seen, it's recorded as
/// "synced" so the cue only fires on a REAL change afterward. Never
/// overwrites an existing entry, only an explicit sync
/// ([`record_synced_index`], after a connect/reconnect) does that; a bare
/// health probe (this function's only caller, [`refresh_remote_health`])
/// must never reset, let alone hide, a real pending update.
fn seed_synced_baseline(s: &mut State, sources: &[SourceStatus]) {
    for st in sources {
        if let SourceKind::Remote { url } = &st.kind
            && let Some(v) = st.remote.as_ref().and_then(|h| h.index_version)
        {
            s.remote_synced_index.entry(url.clone()).or_insert(v);
        }
    }
}

/// Record that remote `url` was just synced at its freshest known index
/// version, read from `sources` (the just-refreshed snapshot the caller's
/// sync produced), the Inc 6 "update available" cue's baseline. A no-op if
/// `url` isn't in `sources` (it didn't come back online) or its health
/// hasn't reported a version yet. Unlike [`seed_synced_baseline`]'s
/// `or_insert`, this OVERWRITES any previous entry unconditionally: a sync
/// action, unlike a bare health probe, really did just catch this remote up.
fn record_synced_index(s: &mut State, url: &str, sources: &[SourceStatus]) {
    let version = sources.iter().find_map(|st| match &st.kind {
        SourceKind::Remote { url: u } if u == url => {
            st.remote.as_ref().and_then(|h| h.index_version)
        }
        _ => None,
    });
    if let Some(v) = version {
        s.remote_synced_index.insert(url.to_string(), v);
    }
}

/// Select the connected remotes whose server-side catalog has advanced past
/// what we last synced, the SAME predicate the "update available" cue uses
/// (`views::settings::remote_update_available`): a live `index_version`
/// strictly greater than the recorded `remote_synced_index` baseline. These
/// are the remotes the periodic poller auto-pulls (via [`reconnect_remote_now`])
/// so a connected source's track list stays current without the user pressing
/// Sync-now. A disabled remote is skipped (its tracks are intentionally out of
/// the aggregate); so is one with no baseline yet ([`seed_synced_baseline`]
/// seeds it on first sight, so a brand-new remote never counts as "advanced"
/// until a REAL change afterward) or no live reading (offline, reconnecting
/// that is the offline row's job, not the version-advanced auto-sync's).
pub(crate) fn remotes_needing_sync(s: &State) -> Vec<String> {
    s.sources
        .iter()
        .filter(|st| st.enabled)
        .filter_map(|st| {
            let SourceKind::Remote { url } = &st.kind else {
                return None;
            };
            let live = st.remote.as_ref()?.index_version?;
            let synced = s.remote_synced_index.get(url).copied()?;
            (live > synced).then(|| url.clone())
        })
        .collect()
}

/// Every ENABLED remote source's url, in `sources` order, the set the Rescan
/// action force-resyncs (pull fresh from each server), independent of whether
/// a version change has been detected yet: a plain local-root reconcile
/// rebuilds remote tracks from already-fetched blobs and would miss
/// server-side additions, so Rescan re-fetches each remote's index too.
/// Reuses the same enabled-Remote filter as [`remotes_needing_sync`] without
/// that one's version gate; local roots and disabled remotes are excluded.
pub(crate) fn enabled_remote_urls(s: &State) -> Vec<String> {
    s.sources
        .iter()
        .filter(|st| st.enabled)
        .filter_map(|st| match &st.kind {
            SourceKind::Remote { url } => Some(url.clone()),
            SourceKind::Local { .. } => None,
        })
        .collect()
}

/// Reconnect every persisted remote source at launch (Inc 5): off the UI
/// thread, for each url `config::load_remotes()` returns, silently
/// re-authenticate with the OS-keychain-stored refresh token and re-sync its
/// catalog via [`PlayerHandle::reconnect_remote_source`], then fold the
/// refreshed library + source list back onto the UI thread, mirroring
/// re-authenticate with the OS-keychain-stored refresh token and re-sync its
/// catalog via [`PlayerHandle::reconnect_remote_source`], then fold the
/// refreshed library + source list back onto the UI thread, mirroring
/// [`scan_in_background`]'s / [`refresh_remote_health`]'s shape (a spawned
/// thread, `AppHandle::update` back). Never blocks app launch on the network:
/// this is called once the window is already up, exactly where the local
/// startup scan is kicked off.
///
/// A remote that fails to reconnect (offline, expired/revoked token, server
/// down) is simply skipped, never surfaced as an error, and never dropped
/// from the persisted config or the keychain, so it keeps retrying on the
/// next launch, and the Inc 2 health poller picks it back up once it
/// actually returns. A failed reconnect must NOT crash startup.
///
/// Also seeds `State::remote_urls` from the same `config::load_remotes()`
/// call (Inc 6), so `views::settings::merged_source_rows` can render an
/// offline row, with a Reconnect action, for a persisted remote that just
/// failed above, instead of it silently vanishing from the Sources list.
/// This is the ONLY place `State::remote_urls` is seeded from disk,
/// `State::new()` itself never touches `config::load_remotes()`, so an
/// ordinary unit test that builds a `State` directly is never affected by
/// another test's leftover persisted remote.
pub(crate) fn reconnect_remotes_on_startup(s: &mut State) {
    let urls = config::load_remotes();
    s.remote_urls = urls.clone();
    if urls.is_empty() {
        return;
    }
    // A fresh `PlayerHandle` starts every remote enabled until told
    // otherwise, so a remote the user had disabled before the last quit must
    // have that flag re-applied once it reconnects, otherwise its tracks
    // would silently come back on every restart.
    let disabled = config::load_remotes_disabled();
    match s.app_handle.clone() {
        Some(handle) => {
            let host = s.host.clone();
            std::thread::spawn(move || {
                for url in &urls {
                    if let Err(err) = host.reconnect_remote_source(url, &KeyringStore) {
                        tracing::warn!(url = %url, error = %err, "remote source reconnect failed");
                    } else if disabled.iter().any(|u| u == url) {
                        let _ = host.set_remote_enabled(url, false);
                    }
                }
                let sources = host.refresh_remote_health();
                let library = host.views();
                handle.update(move |s: &mut State, _tx: &mut Tx| {
                    seed_synced_baseline(s, &sources);
                    s.library = library;
                    s.sources = sources;
                    reapply_sort(s);
                    adopt_legacy_album_covers(s);
                });
            });
        }
        None => {
            for url in &urls {
                if let Err(err) = s.host.reconnect_remote_source(url, &KeyringStore) {
                    tracing::warn!(url, error = %err, "remote source reconnect failed");
                } else if disabled.iter().any(|u| u == url) {
                    let _ = s.host.set_remote_enabled(url, false);
                }
            }
            let sources = s.host.refresh_remote_health();
            seed_synced_baseline(s, &sources);
            s.sources = sources;
            s.library = s.host.views();
            reapply_sort(s);
            adopt_legacy_album_covers(s);
        }
    }
}

/// Open the dropdown with this key, or close it if it is already open (clicking
/// the trigger again). Only one dropdown is open at a time.
pub(crate) fn toggle_dropdown(s: &mut State, key: &str) {
    s.open_dropdown = if s.open_dropdown.as_deref() == Some(key) {
        None
    } else {
        Some(key.to_string())
    };
}

/// Close any open dropdown (an outside click, or after a choice is made).
pub(crate) fn close_dropdown(s: &mut State) {
    s.open_dropdown = None;
}

// ---- Remote source connect form (Settings → Add Source → Remote server) ----

/// Open the Remote server connect form: close the add-source menu first (so
/// it isn't left open behind the form), then reset the URL buffer to empty,
/// focus it, and clear any stale error/connecting state. Mirrors
/// `start_dsp_rename`'s "always start from a clean buffer" shape.
pub(crate) fn open_remote_form(s: &mut State) {
    close_dropdown(s);
    s.remote_url_buf = rune::TextEdit::new("");
    s.remote_url_buf.focused = true;
    s.remote_error = None;
    s.remote_connecting = false;
    s.remote_form_open = true;
}

/// Close the connect form (Cancel, Escape, an outside press, or a successful
/// connect) and clear its buffer + error so the next open starts fresh. A
/// connect thread already spawned by `connect_remote_source` keeps running,
/// there is no cancelling the browser round-trip, its result still lands via
/// `apply_remote_connect` once it finishes, just onto a form that (if
/// reopened) has moved on.
pub(crate) fn close_remote_form(s: &mut State) {
    s.remote_form_open = false;
    s.remote_url_buf = rune::TextEdit::new("");
    s.remote_error = None;
}

/// Read the connect form's URL and start a login against it **off the UI
/// thread**: `add_remote_source` opens the system browser and blocks on the
/// OAuth round-trip (the user signing in there, then the redirect back), so
/// running it inline would freeze the window for as long as that takes. This
/// spawns a background thread and folds the result back onto the UI thread
/// via `AppHandle::update`, the same shape `scan_in_background` uses for the
/// Sources scans, falling back to an inline call when there's no
/// `app_handle` (headless tests), so behaviour there is unchanged.
///
/// While the thread is in flight, `remote_connecting` is `true`: the form
/// disables the Connect button and shows a "waiting for your browser" status
/// line instead. A press while already connecting is a no-op, so double
/// presses (or a stray Enter in the URL field) can't start a second attempt.
pub(crate) fn connect_remote_source(s: &mut State) {
    if s.remote_connecting {
        return;
    }
    let url = s.remote_url_buf.text.trim().to_string();
    s.remote_connecting = true;
    s.remote_error = None;
    match s.app_handle.clone() {
        Some(handle) => {
            let host = s.host.clone();
            let url_for_result = url.clone();
            std::thread::spawn(move || {
                let result = host.add_remote_source(&url);
                handle.update(move |s: &mut State, _tx: &mut Tx| {
                    apply_remote_connect(s, &url_for_result, result);
                });
            });
        }
        None => {
            let result = s.host.add_remote_source(&url);
            apply_remote_connect(s, &url, result);
        }
    }
}

/// Fold a finished connect attempt's result back onto the UI thread (see
/// `connect_remote_source`). On success, the library AND the Sources list are
/// refreshed from the host (the remote-aware aggregate is already swapped
/// in, refreshing `sources` too, not just `library`, means the new remote's
/// row shows up immediately instead of waiting for the next health-poller
/// tick or a Settings tab switch), the url is persisted (`config::save_remote`,
/// mirrored into `State::remote_urls`) so it reconnects on the next launch,
/// the OAuth refresh token itself is already durable, written to the OS
/// keychain by `PlayerHandle::add_remote_source`, and the form closes. On
/// failure, the message is kept in `remote_error` and the form (if still
/// open) stays open with its field intact so the user can fix a typo and
/// retry; nothing is persisted for a failed attempt.
fn apply_remote_connect(s: &mut State, url: &str, result: anyhow::Result<()>) {
    s.remote_connecting = false;
    match result {
        Ok(()) => {
            s.library = s.host.views();
            s.sources = s.host.sources();
            reapply_sort(s);
            adopt_legacy_album_covers(s);
            if !s.remote_urls.iter().any(|u| u == url) {
                s.remote_urls.push(url.to_string());
            }
            config::save_remote(url);
            close_remote_form(s);
            // A fresh connect leaves the new remote's health UNPROBED (adding a
            // source doesn't ping it), so `sources()` above reports it offline
            // until the next 30s poll, flashing the title-bar indicator red for
            // a remote that just connected fine. Kick an immediate health probe
            // so it reads online within a round-trip instead. Guarded + off the
            // UI thread (see `refresh_remote_health`); a no-op if one's running.
            refresh_remote_health(s);
        }
        Err(err) => {
            s.remote_error = Some(err.to_string());
        }
    }
}

/// Disconnect a remote source, the Disconnect control on a Sources row,
/// connected or offline (Inc 6): drops it from the host's aggregate
/// ([`PlayerHandle::remove_remote_source`]), the persisted config
/// (`config::remove_remote`), and the OS keychain's stored refresh token
/// ([`TokenStore::delete_refresh`]), the remote counterpart of a local
/// row's ✕ ([`PlayerHandle::remove_folder`]), just spread across the three
/// places a remote's state lives instead of one `set_folders` call. Also
/// drops `url` from the in-memory `remote_urls`/`remote_reconnecting`/
/// `remote_synced_index` bookkeeping so a removed remote doesn't linger as
/// a phantom offline row or a stale update-available cue.
///
/// Off the UI thread, like every other remote op: none of the three calls
/// is scan-sized, but the keychain hit still touches the OS. Falls back to
/// an inline call with no `app_handle` (headless tests).
pub(crate) fn disconnect_remote_source(s: &mut State, url: String) {
    s.remote_urls.retain(|u| u != &url);
    s.remote_reconnecting.retain(|u| u != &url);
    s.remote_synced_index.remove(&url);
    match s.app_handle.clone() {
        Some(handle) => {
            let host = s.host.clone();
            std::thread::spawn(move || {
                host.remove_remote_source(&url);
                config::remove_remote(&url);
                if let Err(err) = KeyringStore.delete_refresh(&url) {
                    tracing::warn!(url = %url, error = %err, "failed to delete keychain entry for a disconnected remote");
                }
                let sources = host.sources();
                let library = host.views();
                handle.update(move |s: &mut State, _tx: &mut Tx| {
                    s.sources = sources;
                    s.library = library;
                    reapply_sort(s);
                    adopt_legacy_album_covers(s);
                });
            });
        }
        None => {
            s.host.remove_remote_source(&url);
            config::remove_remote(&url);
            if let Err(err) = KeyringStore.delete_refresh(&url) {
                tracing::warn!(url = %url, error = %err, "failed to delete keychain entry for a disconnected remote");
            }
            s.sources = s.host.sources();
            s.library = s.host.views();
            reapply_sort(s);
            adopt_legacy_album_covers(s);
        }
    }
}

/// Toggle a remote source's enabled flag, the Sources row counterpart of a
/// local folder's enable/disable checkbox ([`PlayerHandle::set_folder_enabled`]
/// via `scan_in_background`/`apply_and_save`): flips
/// [`PlayerHandle::set_remote_enabled`] (the remote stays retained, but its
/// tracks drop out of the aggregate while disabled) and persists the flag
/// (`config::set_remote_enabled`), then refreshes `sources`/`library` so the
/// row's checkbox and the track list reflect it immediately.
///
/// Unlike every other remote op ([`disconnect_remote_source`],
/// [`reconnect_remote_now`], [`reconnect_remotes_on_startup`]), this runs
/// INLINE rather than on a background thread: `set_remote_enabled` touches
/// neither the network nor the OS keychain, only an in-memory flag plus a
/// rebuild from blobs already fetched, the same "local rebuild, no I/O"
/// case `set_folder_enabled` itself is, just without that one's rescan.
pub(crate) fn toggle_remote_enabled(s: &mut State, url: String, enabled: bool) {
    let _ = s.host.set_remote_enabled(&url, enabled);
    config::set_remote_enabled(&url, enabled);
    s.sources = s.host.sources();
    s.library = s.host.views();
    reapply_sort(s);
    adopt_legacy_album_covers(s);
}

/// Manually reconnect (or re-sync) one remote source, an offline row's
/// Reconnect action, and a connected row's "update available" Sync-now
/// action (Inc 6; both drive the exact same path: silently re-authenticate
/// with the stored refresh token and re-fetch the catalog index via
/// [`PlayerHandle::reconnect_remote_source`], which for an already-online
/// remote is exactly a resync). Off the UI thread, mirroring
/// [`reconnect_remotes_on_startup`]'s shape for one url on demand. Guarded
/// by `remote_reconnecting` so a double press (or the periodic poller
/// probing mid-attempt) can't race two reconnects for the same url; the row
/// shows a transient "reconnecting…" state meanwhile, cleared whichever way
/// the attempt ends.
///
/// On success the row flips online, `library`/`sources` refresh, and
/// [`record_synced_index`] updates the "last synced" index version so the
/// update-available cue clears. On failure, offline, expired/revoked
/// token, server down, it's logged and the row silently stays
/// offline/stale, mirroring the startup reconnect's "never surfaced as an
/// error" policy; the next press or the periodic poller can retry.
pub(crate) fn reconnect_remote_now(s: &mut State, url: String) {
    if s.remote_reconnecting.iter().any(|u| u == &url) {
        return;
    }
    s.remote_reconnecting.push(url.clone());
    match s.app_handle.clone() {
        Some(handle) => {
            let host = s.host.clone();
            std::thread::spawn(move || {
                let result = host.reconnect_remote_source(&url, &KeyringStore);
                if let Err(err) = &result {
                    tracing::warn!(url = %url, error = %err, "manual remote reconnect failed");
                }
                let ok = result.is_ok();
                let sources = host.sources();
                let library = host.views();
                handle.update(move |s: &mut State, _tx: &mut Tx| {
                    s.remote_reconnecting.retain(|u| u != &url);
                    if ok {
                        record_synced_index(s, &url, &sources);
                    }
                    s.sources = sources;
                    s.library = library;
                    reapply_sort(s);
                    adopt_legacy_album_covers(s);
                });
            });
        }
        None => {
            let result = s.host.reconnect_remote_source(&url, &KeyringStore);
            if let Err(err) = &result {
                tracing::warn!(url = %url, error = %err, "manual remote reconnect failed");
            }
            let ok = result.is_ok();
            let sources = s.host.sources();
            s.library = s.host.views();
            reapply_sort(s);
            adopt_legacy_album_covers(s);
            s.remote_reconnecting.retain(|u| u != &url);
            if ok {
                record_synced_index(s, &url, &sources);
            }
            s.sources = sources;
        }
    }
}

/// Re-run the interactive browser login for an ALREADY-configured remote `url`,
/// the escape hatch for when a silent [`reconnect_remote_now`] can't recover
/// it because the stored refresh token is dead (revoked, or orphaned by an
/// unclean exit mid-rotation): no amount of silent retrying will work, so the
/// only fix is a fresh sign-in. Unlike Reconnect, this opens the system browser
/// via [`PlayerHandle::add_remote_source`], which mints and persists a BRAND-NEW
/// refresh token (replacing the dead one) and re-fetches the catalog, turning
/// the old "remove the source, then add it again" dance into one click that
/// keeps the row, its position, and its enabled flag. Off the UI thread (the
/// browser round-trip blocks), guarded by `remote_reconnecting`, shared with
/// [`reconnect_remote_now`], so it can't race a silent reconnect or a double
/// press. Reuses [`apply_remote_connect`]'s success tail (refresh
/// library/sources, persist the url, mirror into `remote_urls`); on failure the
/// row simply stays offline, same as a failed reconnect.
pub(crate) fn relogin_remote(s: &mut State, url: String) {
    if s.remote_reconnecting.iter().any(|u| u == &url) {
        return;
    }
    s.remote_reconnecting.push(url.clone());
    match s.app_handle.clone() {
        Some(handle) => {
            let host = s.host.clone();
            std::thread::spawn(move || {
                let result = host.add_remote_source(&url);
                handle.update(move |s: &mut State, _tx: &mut Tx| {
                    s.remote_reconnecting.retain(|u| u != &url);
                    apply_remote_connect(s, &url, result);
                });
            });
        }
        None => {
            let result = s.host.add_remote_source(&url);
            s.remote_reconnecting.retain(|u| u != &url);
            apply_remote_connect(s, &url, result);
        }
    }
}

/// Open/close the expanded signal-path panel (pressing the now-playing chain line).
pub(crate) fn toggle_signal_path(s: &mut State) {
    s.signal_path_open = !s.signal_path_open;
}

/// Close the signal-path panel (an outside press / Escape via `El::modal`).
pub(crate) fn close_signal_path(s: &mut State) {
    s.signal_path_open = false;
}

/// Open/close the title-bar remote-health popover (pressing the indicator).
pub(crate) fn toggle_remote_health_popover(s: &mut State) {
    s.remote_health_open = !s.remote_health_open;
}

/// Close the remote-health popover (an outside press / Escape via `El::modal`,
/// or its own "Open sources settings" action).
pub(crate) fn close_remote_health_popover(s: &mut State) {
    s.remote_health_open = false;
}

// ---- Add-to-playlist overlay (a track row's context menu) ----

/// Open the "Add to playlist" overlay for `track_id`: reset the inline
/// New-playlist buffer to empty (so a stale typed name never resurfaces),
/// then mark `track_id` as pending, which is what tells
/// `views::add_to_playlist::overlay` to render.
pub(crate) fn open_add_to_playlist(s: &mut State, track_id: u32) {
    open_add_to_playlist_many(s, vec![track_id]);
}

/// Open the "Add to playlist" overlay for a whole SET of tracks (an album or an
/// artist card's menu). A membership toggle then adds every one of `ids` that's
/// missing from the picked playlist (or removes them all when every one is
/// already present). A no-op on an empty set, which would open an empty overlay.
pub(crate) fn open_add_to_playlist_many(s: &mut State, ids: Vec<u32>) {
    if ids.is_empty() {
        return;
    }
    s.add_to_playlist_buf = rune::TextEdit::new("");
    s.add_to_playlist_search = rune::TextEdit::new("");
    s.add_to_playlist_for = ids;
}

/// Close the overlay (a pick, a successful New-playlist create, Escape via
/// `El::modal`, or an outside press) and reset its buffer + pending track so
/// the next open always starts clean.
pub(crate) fn close_add_to_playlist(s: &mut State) {
    s.add_to_playlist_for = Vec::new();
    s.add_to_playlist_buf = rune::TextEdit::new("");
    s.add_to_playlist_search = rune::TextEdit::new("");
}

/// Close the "Edit Artwork" crop dialogue (Cancel, Escape / outside press via
/// `El::modal`, or after a confirmed crop), discarding the in-progress pan/zoom.
/// Mirrors [`close_add_to_playlist`].
pub(crate) fn close_artwork_crop(s: &mut State) {
    s.artwork_crop = None;
}

/// Close the "Edit Artwork" MANAGE dialogue (Cancel, Escape / outside press, or
/// after Change hands off to the crop step / Delete finishes).
pub(crate) fn close_artwork_edit(s: &mut State) {
    s.artwork_edit = None;
}

/// Choose + persist the output device (used by the Output settings buttons).
/// `None` means the system default. Updates the UI selection, writes the config,
/// and tells the host, which applies it to the NEXT playback session (a live
/// device switch mid-playback is a follow-up).
pub(crate) fn set_output_device(s: &mut State, name: Option<String>) {
    tracing::info!(
        device = name.as_deref().unwrap_or("system default"),
        "output device selected"
    );
    s.output_device = name.clone();
    config::save_output_device(s.output_device.as_deref());
    s.host.set_output_device(name);
}

/// Toggle + persist exclusive (bit-perfect) output (used by the Output settings
/// toggle). Updates the UI, writes the config, and tells the host, which applies
/// it to the NEXT playback session (the current stream keeps its mode until then).
/// If the device can't open exclusive, that session falls back to shared, shown
/// live in the signal path's Exclusive stage.
pub(crate) fn set_exclusive(s: &mut State, on: bool) {
    tracing::info!(exclusive = on, "exclusive output toggled");
    s.exclusive = on;
    config::save_output_exclusive(on);
    s.host.set_exclusive(on);
}

/// Toggle + persist **strict** exclusive (exclusive-or-stop). Like
/// [`set_exclusive`], it applies on the next playback session: with exclusive on and
/// strict on, that session won't downgrade to shared if exclusive can't open, it
/// stops instead (shown in the Exclusive card).
pub(crate) fn set_exclusive_strict(s: &mut State, on: bool) {
    tracing::info!(strict = on, "strict exclusive toggled");
    s.exclusive_strict = on;
    config::save_output_exclusive_strict(on);
    s.host.set_exclusive_strict(on);
}

/// Choose + persist the ReplayGain mode (used by the ReplayGain settings buttons).
/// Updates the UI selection, writes the config, and tells the host, which applies
/// it to the live actor immediately (and remembers it for the next session).
pub(crate) fn set_replaygain_mode(s: &mut State, mode: ReplayGainMode) {
    s.replaygain_mode = mode;
    config::save_replaygain(mode, s.replaygain_preamp);
    s.host.set_replay_gain(mode, s.replaygain_preamp);
}

/// Set + persist the ReplayGain preamp in dB (used by the preamp slider). Same
/// store-persist-tell-host path as [`set_replaygain_mode`].
pub(crate) fn set_replaygain_preamp(s: &mut State, preamp_db: f32) {
    s.replaygain_preamp = preamp_db;
    config::save_replaygain(s.replaygain_mode, preamp_db);
    s.host.set_replay_gain(s.replaygain_mode, preamp_db);
}

/// Persist the DSP chain and push the whole chain to the live stream (the device
/// sink reads it each block and bumps its own `generation`). Shared by every EQ
/// edit, the mutators write `dsp_units` directly, so this writes the live chain
/// back into the active profile (auto-save), then saves + pushes.
fn apply_dsp(s: &mut State) {
    // Write the live chain back into the active profile (auto-save), then persist + push.
    s.profile_set
        .set_active_chain(soul_player_host::DspChain::new(s.dsp_units.clone()));
    config::save_profiles(&s.profile_set);
    s.host.set_dsp_chain(s.dsp_units.clone());
}

/// The bands of the EQ unit at `unit` (empty if the index is out of range or the
/// unit isn't an EQ), the graph/editor read through this.
pub(crate) fn unit_bands(s: &State, unit: usize) -> &[Band] {
    match s.dsp_units.get(unit).and_then(DspUnit::as_eq) {
        Some(eq) => &eq.bands,
        None => &[],
    }
}

/// The preamp (dB) of the EQ unit at `unit` (0 if out of range / not an EQ).
pub(crate) fn unit_preamp(s: &State, unit: usize) -> f32 {
    s.dsp_units
        .get(unit)
        .and_then(DspUnit::as_eq)
        .map_or(0.0, |eq| eq.preamp_db)
}

/// Whether the DSP unit at `unit` is enabled (false if the index is out of range).
pub(crate) fn unit_enabled(s: &State, unit: usize) -> bool {
    s.dsp_units.get(unit).is_some_and(DspUnit::enabled)
}

/// A mutable handle to band `band` of the EQ unit at `unit`, if both exist.
fn band_mut(s: &mut State, unit: usize, band: usize) -> Option<&mut Band> {
    s.dsp_units
        .get_mut(unit)
        .and_then(DspUnit::as_eq_mut)
        .and_then(|eq| eq.bands.get_mut(band))
}

/// Clear the transient editor selection + node drag, used when the chain changes
/// shape (add / remove / reorder), so no card points at a stale (unit, band). Also
/// drops any in-flight inline rename, whose unit index would otherwise dangle onto a
/// moved / removed card.
fn clear_eq_editor(s: &mut State) {
    s.eq_selected = None;
    s.eq_drag = None;
    s.dsp_rename = None;
    // Disarm the card too: unit indices shift on add/remove/reorder/profile-switch (the
    // callers of this), so a stale armed index would point at the wrong card.
    s.dsp_active = None;
}

/// Arm DSP unit `i`'s card (clicking into it), so its node / number-box wheel gestures
/// adjust values; clears any armed card first so only one is ever active.
pub(crate) fn arm_dsp_card(s: &mut State, i: usize) {
    s.dsp_active = Some(i);
}

/// Disarm whatever card is armed (clicking outside, or the pencil toggle), so wheel
/// gestures over the EQ fall through to the page scroll again.
pub(crate) fn disarm_dsp_card(s: &mut State) {
    s.dsp_active = None;
}

/// Whether unit `i`'s card is armed, so its node / number-box wheel gestures adjust
/// values instead of scrolling the page.
pub(crate) fn dsp_card_armed(s: &State, i: usize) -> bool {
    s.dsp_active == Some(i)
}

/// Toggle whether unit `i`'s card is expanded (its body shown).
pub(crate) fn toggle_dsp_expanded(s: &mut State, i: usize) {
    if let Some(open) = s.dsp_expanded.get_mut(i) {
        *open = !*open;
    }
}

/// Toggle whether unit `i`'s band table is expanded (within its open card).
pub(crate) fn toggle_eq_bands_expanded(s: &mut State, i: usize) {
    if let Some(open) = s.eq_bands_expanded.get_mut(i) {
        *open = !*open;
    }
}

/// Append a new EQ unit (enabled, default bands) and open its card.
pub(crate) fn add_dsp_unit(s: &mut State) {
    s.dsp_units.push(DspUnit::Eq(EqUnit::default()));
    s.dsp_expanded.push(true);
    s.eq_bands_expanded.push(true);
    clear_eq_editor(s);
    apply_dsp(s);
}

/// Remove EQ unit `i`, dropping its expand flags with it.
pub(crate) fn remove_dsp_unit(s: &mut State, i: usize) {
    if i >= s.dsp_units.len() {
        return;
    }
    s.dsp_units.remove(i);
    if i < s.dsp_expanded.len() {
        s.dsp_expanded.remove(i);
    }
    if i < s.eq_bands_expanded.len() {
        s.eq_bands_expanded.remove(i);
    }
    clear_eq_editor(s);
    apply_dsp(s);
}

/// Enable/disable unit `i` from its own card header (any unit, there is no master
/// toggle, each card owns its enable).
pub(crate) fn set_dsp_unit_enabled(s: &mut State, i: usize, on: bool) {
    if let Some(unit) = s.dsp_units.get_mut(i) {
        unit.set_enabled(on);
    }
    apply_dsp(s);
}

/// Open the inline rename editor for unit `unit`'s title (double-click the title):
/// commits any already-open rename first, seeds the buffer from the unit's current
/// name (empty if unnamed), focuses it, and selects all so the first keystroke
/// replaces it. Mirrors [`eq_edit_start`] for the number editor.
pub(crate) fn start_dsp_rename(s: &mut State, unit: usize) {
    commit_dsp_rename(s);
    let current = s
        .dsp_units
        .get(unit)
        .and_then(DspUnit::name)
        .unwrap_or("")
        .to_string();
    s.dsp_rename_buf = rune::TextEdit::new(current);
    s.dsp_rename_buf.focused = true;
    s.dsp_rename_buf.anchor = 0; // select-all (caret at end, anchor at start) → typing replaces
    s.dsp_rename = Some(unit);
}

/// Commit the open rename: trim the buffer and write it as the unit's name (a blank
/// buffer clears the name, so the unit reverts to showing just its type). No-op when
/// nothing is being renamed. Mirrors [`commit_eq_edit`].
pub(crate) fn commit_dsp_rename(s: &mut State) {
    let Some(unit) = s.dsp_rename.take() else {
        return;
    };
    let name = s.dsp_rename_buf.text.trim().to_string();
    set_dsp_unit_name(s, unit, (!name.is_empty()).then_some(name));
}

/// Set (or clear, with `None`) unit `unit`'s user-given name, then persist + push the
/// chain. The name lives inside `dsp_units[unit]`, so reorder/remove carry it for free.
pub(crate) fn set_dsp_unit_name(s: &mut State, unit: usize, name: Option<String>) {
    if let Some(u) = s.dsp_units.get_mut(unit) {
        u.set_name(name);
    }
    apply_dsp(s);
}

/// Move unit `from` to position `to` (the card drag-reorder), carrying its expand
/// flag along so the card stays open/closed as it moves.
pub(crate) fn reorder_dsp_units(s: &mut State, from: usize, to: usize) {
    let n = s.dsp_units.len();
    if from >= n || to >= n || from == to {
        return;
    }
    let unit = s.dsp_units.remove(from);
    s.dsp_units.insert(to, unit);
    if from < s.dsp_expanded.len() {
        let open = s.dsp_expanded.remove(from);
        s.dsp_expanded.insert(to.min(s.dsp_expanded.len()), open);
    }
    if from < s.eq_bands_expanded.len() {
        let open = s.eq_bands_expanded.remove(from);
        s.eq_bands_expanded
            .insert(to.min(s.eq_bands_expanded.len()), open);
    }
    clear_eq_editor(s);
    apply_dsp(s);
}

// ---- Audio profiles (named snapshots of the whole DSP chain) ----
//
// The set, its switching and the unique-naming live in `soul_player_host::ProfileSet`
// (the shared `soul-audio-dsp` crate, reused by the DAP). These wrappers delegate to it,
// then refresh the UI + persist + push.

/// Point the live UI at the active profile: load its chain into `dsp_units`, reset the
/// expand flags (first card open), and clear the EQ editor. Shared by every profile
/// switch / create / delete.
fn load_active_profile_into_ui(s: &mut State) {
    s.dsp_units = s
        .profile_set
        .active_chain()
        .map_or_default(|c| c.units.clone());
    s.dsp_expanded = (0..s.dsp_units.len()).map(|k| k == 0).collect();
    s.eq_bands_expanded = vec![true; s.dsp_units.len()];
    clear_eq_editor(s);
}

/// Make profile `i` active: reload the live chain from it and push. The previously
/// active profile was already auto-saved by edits, so this just swaps. No-op when `i`
/// is already active or out of range.
pub(crate) fn switch_profile(s: &mut State, i: usize) {
    commit_profile_rename(s);
    if !s.profile_set.switch(i) {
        return;
    }
    load_active_profile_into_ui(s);
    apply_dsp(s);
}

/// Append a new profile with an empty chain and a unique default name, and switch to it.
pub(crate) fn new_profile(s: &mut State) {
    commit_profile_rename(s);
    s.profile_set.add_empty("New profile");
    load_active_profile_into_ui(s);
    apply_dsp(s);
}

/// Duplicate the active profile (its chain) under `"<name> copy"` and switch to the copy.
pub(crate) fn duplicate_profile(s: &mut State) {
    commit_profile_rename(s);
    let base = match s.profile_set.active() {
        Some(p) => format!("{} copy", p.name),
        None => return,
    };
    s.profile_set.duplicate_active(&base);
    load_active_profile_into_ui(s);
    apply_dsp(s);
}

/// Delete the active profile and switch to a neighbour. No-op when only one profile
/// remains, there must always be at least one.
pub(crate) fn delete_profile(s: &mut State) {
    commit_profile_rename(s);
    if !s.profile_set.remove_active() {
        return;
    }
    load_active_profile_into_ui(s);
    apply_dsp(s);
}

/// Set profile `i`'s name, disambiguated against the others, and persist.
pub(crate) fn rename_profile(s: &mut State, i: usize, name: String) {
    if s.profile_set.rename(i, &name) {
        config::save_profiles(&s.profile_set);
    }
}

/// Open the inline rename editor over the switcher for the active profile (seed the
/// buffer from its name, focus + select-all). Mirrors [`start_dsp_rename`].
pub(crate) fn start_profile_rename(s: &mut State) {
    commit_profile_rename(s);
    let current = s.profile_set.active().map_or_default(|p| p.name.clone());
    s.profile_rename_buf = rune::TextEdit::new(current);
    s.profile_rename_buf.focused = true;
    s.profile_rename_buf.anchor = 0;
    s.profile_rename = Some(s.profile_set.active_index());
}

/// Commit the open profile rename: trim the buffer and apply it. A blank buffer keeps
/// the old name (a profile is never nameless). No-op when nothing is being renamed.
pub(crate) fn commit_profile_rename(s: &mut State) {
    let Some(i) = s.profile_rename.take() else {
        return;
    };
    let name = s.profile_rename_buf.text.trim().to_string();
    if !name.is_empty() {
        rename_profile(s, i, name);
    }
}

/// Which numeric column of a band the table's Ableton-style number boxes target.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NumField {
    Freq,
    Gain,
    Q,
}

/// Drag sensitivity: a 0.1 dB gain step per vertical point dragged.
const GAIN_DRAG_DB_PER_PX: f32 = 0.1;
/// Drag sensitivity: dragging 48 points shifts the frequency one octave.
const FREQ_DRAG_PX_PER_OCTAVE: f32 = 48.0;
/// Drag sensitivity: dragging 90 points doubles (or halves) Q.
const Q_DRAG_PX_PER_DOUBLE: f32 = 90.0;
/// Wheel step: one notch nudges gain 0.5 dB.
const GAIN_SCROLL_DB: f32 = 0.5;
/// Wheel step: one notch shifts the frequency a sixth of an octave (~12%, ≈2^(1/6)).
const FREQ_SCROLL_STEP: f32 = 1.1225;
/// Fine wheel step (Shift held): a 24th of an octave (~3%, ≈2^(1/24)).
const FREQ_SCROLL_STEP_FINE: f32 = 1.0293;

/// Read a band's `field` value (frequency Hz, gain dB, or Q).
fn band_field(b: &Band, field: NumField) -> f32 {
    match field {
        NumField::Freq => b.freq,
        NumField::Gain => b.gain_db,
        NumField::Q => b.q,
    }
}

/// Apply a value to unit `unit`'s band `band` `field` through the right clamped setter.
fn set_eq_band_field(s: &mut State, unit: usize, band: usize, field: NumField, value: f32) {
    match field {
        NumField::Freq => set_eq_band_freq(s, unit, band, value),
        NumField::Gain => set_eq_band_gain(s, unit, band, value),
        NumField::Q => set_eq_band_q(s, unit, band, value),
    }
}

/// The raw text shown when a number opens for editing (no unit suffix): frequency
/// as whole Hz, gain to 0.1 dB, Q to 0.01.
fn edit_text_for(b: &Band, field: NumField) -> String {
    match field {
        NumField::Freq => format!("{:.0}", b.freq),
        NumField::Gain => format!("{:.1}", b.gain_db),
        NumField::Q => format!("{:.2}", b.q),
    }
}

/// Set unit `unit`'s band `band` frequency in Hz (clamped), applying live.
pub(crate) fn set_eq_band_freq(s: &mut State, unit: usize, band: usize, hz: f32) {
    // Defense in depth: `clamp` does not stop a NaN, which would poison the biquad.
    if !hz.is_finite() {
        return;
    }
    if let Some(slot) = band_mut(s, unit, band) {
        slot.freq = hz.clamp(FREQ_MIN, FREQ_MAX);
    }
    apply_dsp(s);
}

/// Set unit `unit`'s band `band` gain in dB (clamped + rounded to 0.1), applying live.
pub(crate) fn set_eq_band_gain(s: &mut State, unit: usize, band: usize, db: f32) {
    // Defense in depth: `clamp` does not stop a NaN, which would poison the biquad.
    if !db.is_finite() {
        return;
    }
    if let Some(slot) = band_mut(s, unit, band) {
        slot.gain_db = (db.clamp(-GAIN_LIMIT_DB, GAIN_LIMIT_DB) * 10.0).round() / 10.0;
    }
    apply_dsp(s);
}

/// Begin an Ableton-style vertical drag on band `i`'s `field`: caches the value at
/// the press so the drag applies absolutely, selects the band, and closes any open
/// inline edit.
pub(crate) fn eq_num_drag_start(s: &mut State, unit: usize, band: usize, field: NumField) {
    commit_eq_edit(s);
    if let Some(b) = unit_bands(s, unit).get(band).copied() {
        s.eq_selected = Some((unit, band));
        s.eq_num_drag = Some((unit, band, field, band_field(&b, field)));
    }
}

/// How much finer a Shift-held number drag is than a plain one (a quarter the
/// travel per point).
const DRAG_FINE_FACTOR: f32 = 0.25;

/// Continue a number drag: `dy` is the pointer's vertical travel since the press
/// (down is positive). Up raises the value; gain is linear, frequency and Q are
/// geometric (constant octaves / doublings per point). Holding Shift fine-tunes by
/// scaling the travel down.
pub(crate) fn eq_num_drag_move(s: &mut State, dy: f32) {
    let Some((unit, band, field, start)) = s.eq_num_drag else {
        return;
    };
    let dy = if s.shift_held {
        dy * DRAG_FINE_FACTOR
    } else {
        dy
    };
    let value = match field {
        NumField::Gain => start - dy * GAIN_DRAG_DB_PER_PX,
        NumField::Freq => start * 2.0f32.powf(-dy / FREQ_DRAG_PX_PER_OCTAVE),
        NumField::Q => start * 2.0f32.powf(-dy / Q_DRAG_PX_PER_DOUBLE),
    };
    set_eq_band_field(s, unit, band, field, value);
}

/// End a number drag.
pub(crate) fn eq_num_drag_end(s: &mut State) {
    s.eq_num_drag = None;
}

/// Nudge band `i`'s `field` one wheel notch (`up` = scroll up = increase), closing
/// any open inline edit. `fine` (Shift held) takes a smaller step for precise tuning.
/// Gain steps linearly; frequency and Q step geometrically.
pub(crate) fn eq_num_scroll(
    s: &mut State,
    unit: usize,
    band: usize,
    field: NumField,
    up: bool,
    fine: bool,
) {
    commit_eq_edit(s);
    let Some(b) = unit_bands(s, unit).get(band).copied() else {
        return;
    };
    s.eq_selected = Some((unit, band));
    let cur = band_field(&b, field);
    let value = match field {
        NumField::Gain => {
            let step = if fine { 0.1 } else { GAIN_SCROLL_DB };
            cur + if up { step } else { -step }
        }
        NumField::Freq => {
            let factor = if fine {
                FREQ_SCROLL_STEP_FINE
            } else {
                FREQ_SCROLL_STEP
            };
            cur * if up { factor } else { 1.0 / factor }
        }
        NumField::Q => {
            let factor = if fine { 1.03 } else { 1.15 };
            cur * if up { factor } else { 1.0 / factor }
        }
    };
    set_eq_band_field(s, unit, band, field, value);
}

/// Open the inline editor for band `i`'s `field` (double-click a value): seeds the
/// buffer with the current value, focuses it, and selects all so the first keystroke
/// replaces it. Commits any already-open edit first.
pub(crate) fn eq_edit_start(s: &mut State, unit: usize, band: usize, field: NumField) {
    commit_eq_edit(s);
    let Some(b) = unit_bands(s, unit).get(band).copied() else {
        return;
    };
    s.eq_selected = Some((unit, band));
    s.eq_edit_buf = rune::TextEdit::new(edit_text_for(&b, field));
    s.eq_edit_buf.focused = true;
    s.eq_edit_buf.anchor = 0; // select-all (caret at end, anchor at start) → typing replaces
    s.eq_edit = Some((unit, band, field));
}

/// Commit the open inline edit: parse the buffer and, if it is a number, apply it to
/// the band's field. A blank or unparseable buffer just closes the editor unchanged.
/// No-op when nothing is being edited.
pub(crate) fn commit_eq_edit(s: &mut State) {
    let Some((unit, band, field)) = s.eq_edit.take() else {
        return;
    };
    if let Ok(value) = s.eq_edit_buf.text.trim().parse::<f32>() {
        // "nan"/"inf" parse Ok as a non-finite f32, and `f32::clamp` passes NaN
        // straight through, so an unchecked value here would reach the real-time
        // biquad and make it output NaN forever (the filter's feedback state never
        // recovers) and persist to the saved profile. Reject it: leave the band at
        // its prior value instead of snapping it anywhere.
        if value.is_finite() {
            set_eq_band_field(s, unit, band, field, value);
        }
    }
}

/// Clamp a band's parameters into the UI's legal ranges (freq/gain/Q), rounding
/// gain to 0.1 dB so the readout and the drag agree.
fn clamp_band(mut b: Band) -> Band {
    b.freq = b.freq.clamp(FREQ_MIN, FREQ_MAX);
    b.gain_db = (b.gain_db.clamp(-GAIN_LIMIT_DB, GAIN_LIMIT_DB) * 10.0).round() / 10.0;
    b.q = b.q.clamp(Q_MIN, Q_MAX);
    b
}

/// Replace unit `unit`'s band `band` wholesale (the graph drag computes frequency +
/// gain together), clamped to the legal ranges.
pub(crate) fn set_eq_band(s: &mut State, unit: usize, band: usize, value: Band) {
    if let Some(slot) = band_mut(s, unit, band) {
        *slot = clamp_band(value);
    }
    apply_dsp(s);
}

/// Set unit `unit`'s band `band` Q (the scroll-wheel / curvature gesture).
pub(crate) fn set_eq_band_q(s: &mut State, unit: usize, band: usize, q: f32) {
    // Defense in depth: `clamp` does not stop a NaN, which would poison the biquad.
    if !q.is_finite() {
        return;
    }
    if let Some(slot) = band_mut(s, unit, band) {
        slot.q = q.clamp(Q_MIN, Q_MAX);
    }
    apply_dsp(s);
}

/// Cycle unit `unit`'s band `band` to the next filter shape (click the handle's type chip).
pub(crate) fn cycle_eq_band_kind(s: &mut State, unit: usize, band: usize) {
    if let Some(slot) = band_mut(s, unit, band) {
        slot.kind = match slot.kind {
            BandKind::LowShelf => BandKind::Peaking,
            BandKind::Peaking => BandKind::HighShelf,
            BandKind::HighShelf => BandKind::LowCut,
            BandKind::LowCut => BandKind::HighCut,
            BandKind::HighCut => BandKind::Notch,
            BandKind::Notch => BandKind::LowShelf,
        };
    }
    apply_dsp(s);
}

/// Enable/disable a single band of unit `unit` (its handle's bypass toggle).
pub(crate) fn set_eq_band_enabled(s: &mut State, unit: usize, band: usize, on: bool) {
    if let Some(slot) = band_mut(s, unit, band) {
        slot.enabled = on;
    }
    apply_dsp(s);
}

/// Add a new bell band at `freq` Hz / `gain_db` dB to unit `unit` (from a
/// double-click on the graph, or the editor's Add button). Returns the new band's
/// index, or `None` if the cap is reached (or `unit` isn't an EQ). Selects the new band.
pub(crate) fn add_eq_band(s: &mut State, unit: usize, freq: f32, gain_db: f32) -> Option<usize> {
    let bands = &mut s
        .dsp_units
        .get_mut(unit)
        .and_then(DspUnit::as_eq_mut)?
        .bands;
    if bands.len() >= MAX_BANDS {
        return None;
    }
    let new = clamp_band(Band {
        kind: BandKind::Peaking,
        freq,
        gain_db,
        q: 1.0,
        enabled: true,
    });
    let i = bands.len();
    bands.push(new);
    s.eq_selected = Some((unit, i));
    apply_dsp(s);
    Some(i)
}

/// Remove unit `unit`'s band `band` (a double-click on its handle, or the editor's
/// remove button).
pub(crate) fn remove_eq_band(s: &mut State, unit: usize, band: usize) {
    let bands = match s.dsp_units.get_mut(unit).and_then(DspUnit::as_eq_mut) {
        Some(eq) => &mut eq.bands,
        None => return,
    };
    if band >= bands.len() {
        return;
    }
    bands.remove(band);
    // Keep the selection/drag valid after the shift.
    s.eq_selected = None;
    s.eq_drag = None;
    apply_dsp(s);
}

/// Import an AutoEQ / Equalizer-APO ParametricEQ profile from `path` into unit
/// `unit`, replacing its bands + preamp and enabling it. No-op if the file is
/// unreadable, has no usable filters, or `unit` isn't an EQ.
pub(crate) fn import_eq(s: &mut State, unit: usize, path: &std::path::Path) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let (preamp, bands) = soul_player_host::parse_autoeq(&text);
    if bands.is_empty() {
        return;
    }
    // Import replaces this unit's bands + preamp and enables it.
    if let Some(eq) = s.dsp_units.get_mut(unit).and_then(DspUnit::as_eq_mut) {
        eq.bands = bands.into_iter().take(MAX_BANDS).map(clamp_band).collect();
        eq.preamp_db = ((preamp.clamp(-GAIN_LIMIT_DB, GAIN_LIMIT_DB)) * 10.0).round() / 10.0;
        eq.enabled = true;
    }
    s.eq_selected = None;
    apply_dsp(s);
}

/// Export EQ unit `unit` to `path` as an AutoEQ / Equalizer-APO ParametricEQ
/// profile (shareable, re-importable here and in Equalizer APO / Peace).
pub(crate) fn export_eq(s: &State, unit: usize, path: &std::path::Path) {
    let Some(eq) = s.dsp_units.get(unit).and_then(DspUnit::as_eq) else {
        return;
    };
    let text = soul_player_host::format_autoeq(eq.preamp_db, &eq.bands);
    let _ = std::fs::write(path, text);
}

/// Export the active audio profile (its name + whole DSP chain) to `path` as the
/// portable JSON the future DAP reads. No-op if serialization or the write fails.
pub(crate) fn export_profile(s: &State, path: &std::path::Path) {
    let Some(profile) = s.profile_set.active() else {
        return;
    };
    if let Ok(json) = config::profile_to_json(profile) {
        let _ = std::fs::write(path, json);
    }
}

/// Import an audio profile from `path` (the portable JSON), appending it as a new
/// profile (its name disambiguated against the others) and switching to it. No-op if
/// the file is unreadable or not a valid profile.
pub(crate) fn import_profile(s: &mut State, path: &std::path::Path) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(profile) = config::profile_from_json(&text) else {
        return;
    };
    // Append under a disambiguated name and switch to it (ProfileSet unique-ifies).
    s.profile_set.add_and_select(&profile.name, profile.chain);
    load_active_profile_into_ui(s);
    apply_dsp(s);
}

/// Set unit `unit`'s preamp in dB.
pub(crate) fn set_eq_preamp(s: &mut State, unit: usize, preamp_db: f32) {
    // Defense in depth, matching the band setters: a non-finite preamp would poison
    // the chain's gain. Its only caller today is the bounded slider, so this just
    // keeps the invariant if a text field is ever wired to it.
    if !preamp_db.is_finite() {
        return;
    }
    if let Some(eq) = s.dsp_units.get_mut(unit).and_then(DspUnit::as_eq_mut) {
        eq.preamp_db = preamp_db;
    }
    apply_dsp(s);
}

/// Per-frame poll (wired as `AppSpec::poll`). Drives the title-bar scan-activity
/// pulse (while a scan runs, or a Sources row is showing its "Connecting…"/
/// "Syncing…" loading state) *and* the live EQ spectrum analyzer. Returns
/// whether the view must re-render.
fn spectrum_poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    // `now` is Rune's ABSOLUTE frame clock (seconds since launch), not a per-frame
    // delta, see `AppSpec::poll`. Recover the real time this frame covered for the
    // manual, time-based animations (clamped so an idle gap can't teleport them).
    let frame_dt = views::reveal::frame_delta(now, &mut s.reveal_clock);
    // Keep the title bar's maximize/restore glyph honest. Piggybacks on frames
    // that were going to happen anyway and never ASKS for one: maximizing,
    // restoring or going full screen always resizes the window, which draws a
    // frame, which runs this, so the glyph updates without an idle app ticking
    // the CPU just to watch a window flag.
    sync_window_maximized(s);
    // Title-bar activity: while a library scan is in flight, OR a Sources row
    // is showing its own "Connecting…"/"Syncing…" loading state (a remote
    // with no health probe yet, or a reconnect/resync in flight), keep the
    // frame clock ticking and breathe the shared activity icon's pulse
    // (`remote_loading_line` reads the same `scan_anim`), independent of the
    // spectrum, so the pill animates even when nothing is playing. The phase
    // rides the absolute clock directly (a constant real-time rate), bounded
    // modulo to stay finite and f32-precise over a long scan.
    let scanning = s.scan_progress.is_some() || views::settings::any_remote_row_is_loading(s);
    if scanning {
        s.scan_anim = (now as f32) % 1000.0;
        tx.wake_after(std::time::Duration::from_millis(16));
    }
    // Advance the sidebar nav fade+collapse reveal toward each item's visibility,
    // so a Settings toggle glides (fade, then collapse) instead of snapping.
    let mut nav_animating = false;
    for def in views::sidebar::NAV_DEFS {
        let shown = s.nav_visible(def.id);
        let progress = s
            .nav_reveal
            .entry(def.id)
            .or_insert(if shown { 1.0 } else { 0.0 });
        if views::reveal::tick(progress, shown, frame_dt) {
            nav_animating = true;
        }
    }
    if nav_animating {
        tx.wake_after(std::time::Duration::from_millis(16));
    }
    // The Albums genre-filter chips fade+collapse the SAME way (reuse `reveal`), so
    // toggling Filters off fades the chips out at full height first, then collapses
    // the space, instead of the row vanishing instantly. Its own f32 (resting at 0 =
    // closed), NOT a `nav_reveal` entry whose default would be 1 (shown).
    let chips_animating = views::reveal::tick(
        &mut s.albums_filters_reveal,
        s.albums_filters_open,
        frame_dt,
    );
    if chips_animating {
        tx.wake_after(std::time::Duration::from_millis(16));
    }
    spectrum_poll_inner(s, now, tx) || scanning || nav_animating || chips_animating
}

/// The EQ spectrum half of [`spectrum_poll`] (kept separate so the scan-activity
/// pulse composes cleanly with its several early returns).
fn spectrum_poll_inner(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    // An open inline number editor: once it loses focus (click elsewhere, or Escape),
    // commit what was typed and close it. Keep a slow tick alive while it is focused so
    // that blur is noticed even when nothing is playing.
    if s.eq_edit.is_some() {
        if s.eq_edit_buf.focused {
            tx.wake_after(std::time::Duration::from_millis(50));
        } else {
            commit_eq_edit(s);
            return true;
        }
    }
    // Same blur-commit for the inline unit-rename editor: once its buffer loses focus
    // (click elsewhere, or Escape), commit the typed name and close it.
    if s.dsp_rename.is_some() {
        if s.dsp_rename_buf.focused {
            tx.wake_after(std::time::Duration::from_millis(50));
        } else {
            commit_dsp_rename(s);
            return true;
        }
    }
    // Same blur-commit for the inline PROFILE-rename editor: once its buffer loses
    // focus (click elsewhere, or Escape) commit the typed name and close it, so a
    // rename started then clicked away from doesn't strand the field open (which also
    // left the profile switcher inaccessible and the typed name neither saved nor
    // discarded). Mirrors `eq_edit` / `dsp_rename` above.
    if s.profile_rename.is_some() {
        if s.profile_rename_buf.focused {
            tx.wake_after(std::time::Duration::from_millis(50));
        } else {
            commit_profile_rename(s);
            return true;
        }
    }
    let visible = matches!(s.route, Route::Settings) && s.settings_tab == SettingsTab::Audio;
    if !(visible && s.playing) {
        if s.spectrum.is_empty() {
            return false;
        }
        s.spectrum.clear();
        s.spectrum_seq = 0;
        return true;
    }
    // Keep the frame clock ticking while the analyzer is on screen.
    tx.wake_after(std::time::Duration::from_millis(16));
    let (seq, cols) = s.host.spectrum();
    if seq == s.spectrum_seq {
        return false; // no new FFT since last frame, nothing to redraw
    }
    s.spectrum_seq = seq;
    s.spectrum = cols.to_vec();
    true
}

/// The on-disk token for a managed-library strategy (inverse of the `"move"`
/// mapping in [`State::new`]).
fn strategy_as_config(strategy: Strategy) -> &'static str {
    match strategy {
        Strategy::Copy => "copy",
        Strategy::Move => "move",
    }
}

/// Set + persist the managed-library destination folder (Settings → Music Data).
/// `None` clears it (unset). Save-only: the actual copy/move "Add music…" flow is
/// separate, so this never touches the host.
pub(crate) fn set_managed_dest(s: &mut State, dest: Option<PathBuf>) {
    s.managed_dest = dest;
    config::save_managed_library(
        s.managed_dest.as_deref(),
        &s.managed_template,
        strategy_as_config(s.managed_strategy),
    );
}

/// Set + persist the managed-library template preset (by id).
pub(crate) fn set_managed_template(s: &mut State, template_id: &str) {
    s.managed_template = template_id.to_string();
    config::save_managed_library(
        s.managed_dest.as_deref(),
        &s.managed_template,
        strategy_as_config(s.managed_strategy),
    );
}

/// Settings → Layout: keep the current multi-disc choice, swap the layout.
pub(crate) fn set_managed_layout(s: &mut State, layout: &str) {
    let (_, disc_folders) = organize_job::split_template_id(&s.managed_template);
    set_managed_template(s, &organize_job::compose_template_id(layout, disc_folders));
}

/// Settings → Multi-disc albums: keep the current layout, set the disc layout.
pub(crate) fn set_managed_disc_folders(s: &mut State, disc_folders: bool) {
    let layout = organize_job::split_template_id(&s.managed_template)
        .0
        .to_string();
    set_managed_template(s, &organize_job::compose_template_id(&layout, disc_folders));
}

/// Set + persist the managed-library file strategy (Copy / Move).
pub(crate) fn set_managed_strategy(s: &mut State, strategy: Strategy) {
    s.managed_strategy = strategy;
    config::save_managed_library(
        s.managed_dest.as_deref(),
        &s.managed_template,
        strategy_as_config(s.managed_strategy),
    );
}

// ── Organize flow transitions ────────────────────────────────────────────────
//
// Pure phase transitions for the "Add music → organize" modal, each setting
// `State::organize`. They carry no IO: the "Add music…" worker posts
// `organize_ready` with its `organize_job::plan_import` result, the apply worker
// (spawned by `organize_confirm`) posts `organize_progress` / `organize_finish`
// from `organize_job::run_apply`, and the modal buttons drive `organize_begin` /
// `organize_confirm` / `organize_dismiss`. Driving these directly is the whole
// headless-testable surface.

/// Open the modal in its scanning/planning phase (the "Add music…" menu entry).
pub(crate) fn organize_begin(s: &mut State) {
    s.organize = Some(OrganizePhase::Planning);
}

/// Planning → Confirm: a computed plan (made with the stored `template_id`) is
/// ready for the user to review.
// Posted from the `organize_job::plan_import` worker (the "Add music…" menu handler).
pub(crate) fn organize_ready(s: &mut State, plan: organize::OrganizePlan, template_id: &str) {
    s.organize = Some(OrganizePhase::confirm(plan, template_id));
}

/// Enter the Applying phase at 0 / `total` (progress ticks in via
/// [`organize_progress`]).
pub(crate) fn organize_apply_begin(s: &mut State, total: usize) {
    s.organize = Some(OrganizePhase::Applying {
        done: 0,
        total,
        current: String::new(),
    });
}

/// Update the Applying phase with the latest per-entry progress.
// Posted from the `organize_job::run_apply` progress callback (see `organize_confirm`).
pub(crate) fn organize_progress(s: &mut State, done: usize, total: usize, current: String) {
    s.organize = Some(OrganizePhase::Applying {
        done,
        total,
        current,
    });
}

/// Applying → Done: the run finished with this outcome tally.
// Posted when the `organize_job::run_apply` worker completes (see `organize_confirm`).
pub(crate) fn organize_finish(s: &mut State, summary: organize::Summary) {
    s.organize = Some(OrganizePhase::done(summary));
}

/// Close the modal (Cancel / Close, an outside press, or Escape), the flow is
/// idle again.
pub(crate) fn organize_dismiss(s: &mut State) {
    s.organize = None;
}

/// Confirm → Applying, the Confirm button's action: take the reviewed plan out of
/// the modal state, enter the `Applying { 0, total, "" }` phase, then, when an
/// `app_handle` is present (a real run), spawn a worker that applies the plan,
/// streaming progress back per entry and finishing with the summary. The worker
/// [holds the watcher's rescans](soul_player_host::PlayerHandle::hold_rescans) so
/// no scan sees a half-applied move, [records the move journal](record_move_journals)
/// for in-root moves so the next scan keeps each track's uid, registers the
/// destination as a watched source, then (post-rescan) re-keys user data for
/// cross-root moves ([`organize_cross_root_rekey`]) and carries the albums' custom
/// covers to their new identities ([`carry_album_covers`]). With no handle (headless
/// tests) it stays the pure Confirm → Applying transition, writing nothing to disk.
pub(crate) fn organize_confirm(s: &mut State) {
    // Only act from Confirm; take the plan so the worker owns it. Anything else is
    // restored untouched.
    let plan = match s.organize.take() {
        Some(OrganizePhase::Confirm { plan, .. }) => plan,
        other => {
            s.organize = other;
            return;
        }
    };
    organize_apply_begin(s, plan.entries.len());
    let Some(handle) = s.app_handle.clone() else {
        // No handle (tests): the modal is in Applying; do not touch the filesystem.
        return;
    };
    let host = s.host.clone();
    let dest = plan.dest_root.clone();
    // Snapshots taken while the source files are still in the library (they move
    // next): the albums with custom covers, and each moved track's stable source
    // identity (so a cross-root move can re-point playlists/covers at where it
    // landed). The configured roots are captured for the move journal.
    let cover_carry = organize_cover_carry(s, &plan);
    let move_refs = organize_move_refs(s, &plan);
    let roots = s.host.watched_folders();
    std::thread::spawn(move || {
        // No background rescan may observe the move half-done (a file gone from its
        // old path, not yet at the new one), which would churn uids into ghosts.
        let hold = host.hold_rescans(&roots);
        // The progress callback clones the handle per entry and posts an update,
        // that stream drives the Applying modal's `done / total` + current line.
        let summary = organize_job::run_apply(&plan, |pr| {
            let h = handle.clone();
            h.update(move |s: &mut State, _tx: &mut Tx| {
                organize_progress(s, pr.done, pr.total, pr.current.display().to_string());
            });
        });
        // Record the in-root moves in the journal BEFORE the reconciling rescan, so
        // the next scan keeps each moved track's uid instead of ghosting it (only the
        // files that actually moved, per `summary.moved_files`).
        record_move_journals(&roots, &summary);
        // Watch the destination so the just-moved files show up in the library; a
        // direct rescan, so the hold does not suppress it and it clears the hold's
        // dirty set (making the drop a no-op rather than a redundant second scan).
        let watch = host.add_folder(&dest).ok();
        drop(hold);
        handle.update(move |s: &mut State, _tx: &mut Tx| {
            if let Some(up) = watch {
                apply_and_save(s, up);
            }
            // Post-rescan, against the live library: a cross-root move re-points
            // playlists at where it landed and auto-purges the source ghost it left;
            // every move/copy carries its album's custom cover to its new identity.
            organize_cross_root_rekey(s, &move_refs, &summary);
            carry_album_covers(s, &cover_carry, &plan);
            organize_finish(s, summary);
        });
    });
}

/// One custom album cover an organize run carries to the album's new identity.
/// Snapshotted before the plan runs (while the album is still in the library);
/// its destination identity is resolved AFTER the rescan from where its
/// representative track landed (an in-root move keeps the album uid, so the carry
/// is a no-op; a cross-root move or a copy makes a new album uid to carry onto).
pub(crate) struct CoverCarry {
    /// The album's identity before the move (it has a custom cover).
    old: covers::AlbumIdentity,
    /// The source path of the album's representative track, used after the rescan
    /// to find the album's new identity at the destination.
    rep_src: PathBuf,
    /// Move re-keys the cover; Copy copies it (the source album stays).
    moved: bool,
}

/// The library track locator of local file `path` (as the host builds it).
fn local_locator(path: &std::path::Path) -> soul_player_host::TrackLocator {
    soul_player_host::TrackLocator::Local {
        path: path.to_string_lossy().replace('\\', "/"),
    }
}

/// A move-pair key for matching `summary.moved_files` entries against the plan
/// snapshot: the path separator-normalized, as [`local_locator`] builds it.
fn move_key(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// `p` relative to `root` (only when `p` is strictly under `root`), `/`-separated
/// and in the on-disk case, the form the move journal records. `None` when `p` is
/// not under `root` (so a cross-root pair is never journaled). Matches components
/// case-insensitively on Windows, like the host's `same_root`, so a configured
/// root whose stored case differs from the on-disk case still strips.
fn rel_under(root: &std::path::Path, p: &std::path::Path) -> Option<String> {
    let mut rc = root.components();
    let mut pc = p.components();
    loop {
        match rc.next() {
            // `root` fully matched: the remaining `p` components are the relative
            // path (kept in `p`'s on-disk case, which the journal records).
            None => {
                let parts: Vec<String> = pc
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                return (!parts.is_empty()).then(|| parts.join("/"));
            }
            Some(r) => {
                let pcomp = pc.next()?; // `p` shorter than `root` -> not under it
                if !components_match(pcomp.as_os_str(), r.as_os_str()) {
                    return None;
                }
            }
        }
    }
}

/// Whether two path components are the same, case-insensitively on Windows (the
/// case-insensitive filesystem), case-sensitively elsewhere. Mirrors the host's
/// `same_root` / `path_under` so the app attributes paths to roots the same way
/// the watcher and scanner do.
fn components_match(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Whether `p` is within `root` (equal to, or under, it), matched component-wise
/// and case-insensitively on Windows. `None`-free sibling of [`rel_under`] for a
/// pure containment test.
fn path_within(p: &std::path::Path, root: &std::path::Path) -> bool {
    let mut rc = root.components();
    let mut pc = p.components();
    loop {
        match rc.next() {
            None => return true, // every `root` component matched
            Some(r) => match pc.next() {
                None => return false, // `p` shorter than `root`
                Some(x) if components_match(x.as_os_str(), r.as_os_str()) => {}
                Some(_) => return false,
            },
        }
    }
}

/// The configured root that contains `p` (the longest matching one, so a nested
/// root wins), or `None` if `p` is under none. Case-insensitive on Windows.
fn containing_root<'a>(roots: &'a [PathBuf], p: &std::path::Path) -> Option<&'a PathBuf> {
    roots
        .iter()
        .filter(|r| path_within(p, r))
        .max_by_key(|r| r.components().count())
}

/// Whether a move from `src` to `dst` stays within a single configured root, i.e.
/// SOME configured root contains BOTH ends. Such a move kept its uid via the move
/// journal, so it is never cross-root re-keyed. Framed as "a common containing
/// root exists" (not "the most-specific root of each end is equal") so a
/// destination nested inside a source root, e.g. a managed-library folder picked
/// inside an already-configured source, is correctly treated as in-root rather
/// than misclassified as cross-root by the more-specific nested root.
fn move_is_in_root(roots: &[PathBuf], src: &std::path::Path, dst: &std::path::Path) -> bool {
    roots
        .iter()
        .any(|r| path_within(src, r) && path_within(dst, r))
}

/// Each moved audio track's stable source `TrackRef`, keyed by its source path,
/// captured while the source files are still in the library. Only MOVE entries
/// that resolve to a live library track (i.e. under a configured local root) are
/// captured; a fresh import from an unconfigured folder has no prior identity to
/// carry, so it is simply absent.
fn organize_move_refs(
    s: &State,
    plan: &organize::OrganizePlan,
) -> std::collections::HashMap<String, soul_player_host::TrackRef> {
    let moving: Vec<&organize::PlanEntry> = plan
        .entries
        .iter()
        .filter(|e| e.kind == organize::EntryKind::Audio && e.action == organize::Action::Move)
        .collect();
    if moving.is_empty() {
        return std::collections::HashMap::new();
    }
    let locs: Vec<soul_player_host::TrackLocator> =
        moving.iter().map(|e| local_locator(&e.src)).collect();
    let ids = s.host.resolve_locators(&locs);
    moving
        .iter()
        .zip(ids)
        .filter_map(|(e, id)| {
            let tref = s.host.persistent_ref(id?)?;
            Some((move_key(&e.src), tref))
        })
        .collect()
}

/// Record the organizer's in-root moves in each configured root's move journal,
/// BEFORE the reconciling rescan consumes it, so the next scan keeps each moved
/// track's uid exactly instead of ghosting the old path and minting a new uid.
/// Only pairs with BOTH ends under the same root `R` are recorded for `R` (a
/// cross-root move is reconciled by re-key instead), and only files that ACTUALLY
/// moved (`summary.moved_files`) are recorded, never one a failed/partial apply
/// left in place. A record failure is logged; the scan then falls back to its
/// audio-key matching.
fn record_move_journals(roots: &[PathBuf], summary: &organize::Summary) {
    for root in roots {
        let pairs: Vec<(String, String)> = summary
            .moved_files
            .iter()
            .filter_map(|(src, dst)| Some((rel_under(root, src)?, rel_under(root, dst)?)))
            .collect();
        if pairs.is_empty() {
            continue;
        }
        let refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(o, n)| (o.as_str(), n.as_str()))
            .collect();
        if let Err(e) = soul_player_host::journal::record(root, &refs) {
            tracing::warn!(
                ?root,
                error = %e,
                "could not record organizer moves in the journal; the rescan falls back to audio-key matching"
            );
        }
    }
}

/// Re-key user data for every CROSS-ROOT move after the rescan (D4): a file that
/// left source `A` for destination `B` gained a fresh identity under `B`, so
/// re-point its playlist entries at the new `TrackRef` ([`PlaylistStore::rekey`])
/// and AUTO-PURGE exactly the ghost it left in `A` (and no other ghost). An
/// in-root move (both ends under one root) kept its uid via the journal, so it is
/// skipped; loudness needs nothing (audio key); covers are carried by
/// [`carry_album_covers`]. Runs against the live post-rescan library.
fn organize_cross_root_rekey(
    s: &mut State,
    move_refs: &std::collections::HashMap<String, soul_player_host::TrackRef>,
    summary: &organize::Summary,
) {
    if move_refs.is_empty() {
        return;
    }
    // The configured set now includes the destination root (add_folder ran).
    let roots = s.host.watched_folders();
    // Collect the actions first (immutable host borrows), then apply them (mutable
    // playlist + cover-store borrows), so the two never overlap.
    let mut rekeys: Vec<(
        soul_player_host::TrackRef,
        soul_player_host::TrackRef,
        PathBuf,
    )> = Vec::new();
    for (src, dst) in &summary.moved_files {
        let Some(&from) = move_refs.get(&move_key(src)) else {
            continue; // not a tracked library move (a fresh import)
        };
        // In-root (some configured root contains BOTH ends): the journal preserved
        // the uid, nothing to re-key or purge. Robust to a destination nested in a
        // source root (that source root is the common one).
        if move_is_in_root(&roots, src, dst) {
            continue;
        }
        // The source must be a configured root for its ghost to live there.
        let Some(src_root) = containing_root(&roots, src).cloned() else {
            continue;
        };
        let Some(to) = s.host.persistent_ref_of_path(dst) else {
            continue; // the move did not land (failed/partial): leave the ref as-is
        };
        rekeys.push((from, to, src_root));
    }
    for (from, to, src_root) in rekeys {
        s.playlists.rekey(from, to);
        // Auto-purge EXACTLY the ghost this move left in A (its uid now lives under
        // B). Nothing else in A is ever auto-purged. Best-effort: a failed persist
        // just re-applies the purge on the next scan (the move's own rescan already
        // ran), so log and carry on rather than surface it to the user.
        let purged = s
            .host
            .purge_ghosts(&src_root, &[from.uid])
            .unwrap_or_else(|e| {
                tracing::warn!(
                    ?src_root,
                    ghost_uid = from.uid,
                    error = ?e,
                    "cross-root auto-purge could not persist; it re-applies next scan"
                );
                0
            });
        tracing::info!(
            ?src_root,
            ghost_uid = from.uid,
            purged,
            "cross-root organize move: re-keyed playlists and auto-purged the source ghost"
        );
    }
}

/// The custom album covers `plan` must carry: for each library album with a cover
/// whose representative track ([`identity_rep`]) the plan copies or moves, its
/// current identity and the source path of that track (to find where it lands).
/// Computed before the plan runs, while the source files are still in the library;
/// the destination identity is resolved after the rescan by [`carry_album_covers`].
pub(crate) fn organize_cover_carry(s: &State, plan: &organize::OrganizePlan) -> Vec<CoverCarry> {
    let placing: Vec<&organize::PlanEntry> = plan
        .entries
        .iter()
        .filter(|e| {
            e.kind == organize::EntryKind::Audio
                && matches!(e.action, organize::Action::Copy | organize::Action::Move)
        })
        .collect();
    if placing.is_empty() {
        return Vec::new();
    }
    let locs: Vec<soul_player_host::TrackLocator> =
        placing.iter().map(|e| local_locator(&e.src)).collect();
    let by_id: std::collections::HashMap<u32, &organize::PlanEntry> = s
        .host
        .resolve_locators(&locs)
        .into_iter()
        .zip(&placing)
        .filter_map(|(id, e)| Some((id?, *e)))
        .collect();
    let albums = s.grouped_albums();
    albums
        .iter()
        .filter(|a| s.covers.album_cover_path(&a.identity).is_some())
        .filter_map(|a| {
            let rep = identity_rep(a);
            let entry = by_id.get(&rep)?;
            Some(CoverCarry {
                old: a.identity.clone(),
                rep_src: entry.src.clone(),
                moved: entry.action == organize::Action::Move,
            })
        })
        .collect()
}

/// Carry each snapshotted custom album cover to the album's identity AFTER the
/// rescan: resolve where its representative track landed to the album's new
/// identity in the live library, then a Move re-keys the cover
/// ([`CoverStore::rekey_album_cover`], a no-op when an in-root move kept the same
/// uid), a Copy copies it, and neither ever overwrites a cover the new identity
/// already has. A move that did not land (failed/partial) resolves to nothing and
/// is skipped.
pub(crate) fn carry_album_covers(
    s: &mut State,
    carry: &[CoverCarry],
    plan: &organize::OrganizePlan,
) {
    if carry.is_empty() {
        return;
    }
    // Resolve each carry's destination identity first (immutable host + grouping
    // borrows), then mutate the cover store, so the two borrows never overlap.
    let resolved: Vec<(covers::AlbumIdentity, covers::AlbumIdentity, bool)> = {
        let albums = s.grouped_albums();
        carry
            .iter()
            .filter_map(|c| {
                let dst = plan
                    .entries
                    .iter()
                    .find(|e| e.src == c.rep_src)
                    .map(|e| e.dst.clone())?;
                let new_id = s
                    .host
                    .resolve_locators(&[local_locator(&dst)])
                    .into_iter()
                    .next()
                    .flatten()?;
                let new = albums
                    .iter()
                    .find(|a| a.ids.contains(&new_id))
                    .map(|a| a.identity.clone())?;
                Some((c.old.clone(), new, c.moved))
            })
            .collect()
    };
    for (old, new, moved) in resolved {
        let carried = if moved {
            s.covers.rekey_album_cover(&old, &new)
        } else {
            s.covers.copy_album_cover(&old, &new)
        };
        tracing::debug!(
            carried,
            moved,
            "carried a custom album cover after organizing"
        );
    }
}

/// Switch the library's sort order, re-fetches the current library's views in
/// the chosen baked axis. Track ids are stable across axes (only the display +
/// play-context order changes), so playback is undisturbed.
pub(crate) fn set_sort(s: &mut State, axis: BrowseAxis) {
    s.sort_axis = axis;
    s.loudness_sort = None;
    s.library = s.host.views_by(axis);
}

/// Which loudness metric the client-side library sort keys on. Unlike the baked
/// `BrowseAxis` sorts, loudness is joined from the live cache (not a baked axis), so
/// these re-order the current `Vec<TrackView>` in memory over the active base axis.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LoudnessKey {
    /// Dynamic-range indicator (crest factor), highest (most dynamic) first.
    Dr,
    /// Integrated loudness (LUFS), highest (loudest) first.
    Loudness,
}

/// Stable in-place sort of `library` by a loudness metric, descending (highest value
/// first). Un-analyzed tracks (no loudness, or a non-finite reading) keep their relative
/// order and sort last, so the list stays stable while the background sweep fills values
/// in.
pub(crate) fn sort_by_loudness(library: &mut [TrackView], key: LoudnessKey) {
    use std::cmp::Ordering;
    // `sort_by` is stable, so the (None, None) == Equal arm leaves un-analyzed tracks in
    // their original order at the tail, and analyzed ties keep the base axis order.
    library.sort_by(|a, b| {
        match (loudness_metric(a, key), loudness_metric(b, key)) {
            (Some(x), Some(y)) => y.partial_cmp(&x).unwrap_or(Ordering::Equal), // descending
            (Some(_), None) => Ordering::Less, // analyzed before un-analyzed
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    });
}

/// The sortable loudness value for a track, or `None` when the track is un-analyzed or the
/// reading is non-finite (both sort last).
fn loudness_metric(t: &TrackView, key: LoudnessKey) -> Option<f32> {
    let l = t.loudness.as_ref()?;
    let v = match key {
        LoudnessKey::Dr => l.dr,
        LoudnessKey::Loudness => l.integrated_lufs,
    };
    v.is_finite().then_some(v)
}

/// Pick the library's loudness sort: re-fetch the current base axis, then stable-sort it
/// by `key` (un-analyzed last). Re-applied on each refresh (see the `loudness_dirty` tick)
/// so values slot into place as analysis lands.
pub(crate) fn set_loudness_sort(s: &mut State, key: LoudnessKey) {
    s.loudness_sort = Some(key);
    s.library = s.host.views_by(s.sort_axis);
    sort_by_loudness(&mut s.library, key);
}

/// Re-apply the user's active sort (`sort_axis` + any `loudness_sort`) over a
/// just-refreshed `s.library`, which arrives in the default baked (Artist-Album-Track)
/// order. Keeps the Tracks order matching the highlighted sort pill after a refresh
/// that did NOT come through [`set_sort`] / [`set_loudness_sort`]: the filesystem
/// watcher and Sources edits (via [`apply_watch`]) and the remote connect / disconnect
/// / reconnect / enable paths, which all re-fetch the host's default-order views. A
/// no-op (no host round-trip) in the default-axis, no-loudness-sort case, the common
/// one, so an ordinary rescan stays cheap. Precondition: `s.library` is in default
/// order on entry (as every one of those refreshes leaves it).
pub(crate) fn reapply_sort(s: &mut State) {
    if s.sort_axis != BrowseAxis::ArtistAlbumTrack {
        s.library = s.host.views_by(s.sort_axis);
    }
    if let Some(key) = s.loudness_sort {
        sort_by_loudness(&mut s.library, key);
    }
}

/// Set the output volume (0..1): clamp, update `State::volume` optimistically so
/// the UI (slider + %) tracks immediately, and tell the host. Optimistic because
/// scroll/keyboard nudges are incremental, the next one must read this new value,
/// not wait for the host's echo. Shared by the volume slider, the Up/Down keys,
/// and the scroll-over-volume gesture.
pub(crate) fn set_volume(s: &mut State, v: f32) {
    let v = v.clamp(0.0, 1.0);
    s.volume = v;
    // Raising the volume unmutes (the backend's `VolumeState` clears mute on a
    // positive level); reflect that optimistically so the speaker icon flips
    // without waiting for the next `Tick`.
    if v > 0.0 {
        s.muted = false;
    }
    s.host.send(Command::SetVolume(v));
}

/// Toggle mute (the volume icon). The backend owns the mute state and the
/// pre-mute level (`VolumeState`, #105), so this just dispatches `ToggleMute`
/// and the UI reflects `Tick.muted`.
pub(crate) fn toggle_mute(s: &mut State) {
    s.host.send(Command::ToggleMute);
}

/// How close playback must get to a committed seek target (seconds) before the
/// seek bar stops previewing it and follows real playback again.
const SEEK_SETTLE_SECS: f64 = 0.5;

/// The scrub preview to keep for the next frame, given the committed target
/// (`scrub`), whether the seek bar is still being dragged, and the latest
/// playback `position`. While dragging, the preview is the live drag position and
/// is always kept. Once the user lets go, the target is held until playback lands
/// within [`SEEK_SETTLE_SECS`] of it, so the knob doesn't flick to the stale
/// position and back while the seek is in flight. Pure, so it's unit-tested
/// without a backend.
fn settle_scrub(scrub: Option<f64>, still_dragging: bool, position: f64) -> Option<f64> {
    match scrub {
        Some(target) if !still_dragging && (position - target).abs() < SEEK_SETTLE_SECS => None,
        other => other,
    }
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    // Drain the media cache's completion mailbox every frame: a decode finishes on the
    // priority pool, lands its texture + ThumbHash sidecar in the mailbox, and is uploaded
    // into the cache HERE on the UI thread. A worker also pokes `pump` via `AppHandle::update`
    // when it finishes, but pumping each frame guarantees a decoded cover appears even for a
    // request issued before the app handle was wired (`pump` is interior-mutable, so `&State`
    // suffices and there is no per-frame tag read or disk I/O when the mailbox is empty).
    s.media.pump();
    // Drain the warm builder's mailbox too (F-P1): a landed album/artist grouping,
    // playlist resolution, or scan model lands in its memo cache here on the UI thread,
    // so the next view read is a cache hit. Cheap (one mutex peek) when nothing landed.
    s.pump_warm();
    let p = current_palette(s, cx.system_dark());
    let scale = cx.env().scale;
    // Keyboard focus ring in the theme's own colour (the old app's
    // `focus-visible:ring-1 ring-ring`, where `ring` == `primary`), in place of
    // Rune's default OS-accent ring.
    cx.focus_ring(2.0, 2.0, p.primary);

    // The root's committed width this frame (= the window width). The first
    // frame has no prior layout to read, so it falls back to a desktop width,
    // a one-frame settle, invisible in the running app.
    let window_w = cx
        .layout_size("app-root")
        .map(|size| size[0])
        .filter(|w| *w > 0.0)
        .unwrap_or(1100.0);
    // The app-wide responsive handle for this frame, derived once from the
    // committed root width. Consumers read `vp.is_mobile()` instead of comparing
    // against a breakpoint literal (enforced by the arch test). `mobile` stays a
    // local alias because several sites below (the shell branch, the title bar)
    // already read a bool.
    let vp = ui::Viewport::from_width(window_w);
    let mobile = vp.is_mobile();

    // The window shell. `app-root` keeps the key `window_w`/mobile detection
    // measure (a row or col reports its laid-out width identically).
    let shell = if mobile {
        // Mobile single-pane (the old app's `isMobile`): the title-bar band spans
        // the top, the mobile layout (menu home, or content with a back bar) below.
        let body = if s.mobile_show_content {
            // The back arrow + page title now live IN the title-bar band (see
            // `titlebar::bar`), so the content pane fills the body directly, no
            // separate top bar.
            col()
                .key("shell")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .fill(p.bg)
                .child(content_pane(s, &p, cx, scale, vp))
        } else {
            col()
                .key("shell")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .fill(p.bg)
                .child(views::sidebar::sidebar(
                    s,
                    &p,
                    cx,
                    scale,
                    views::sidebar::SidebarMode::Menu,
                    0.0,
                ))
        };
        col()
            .key("app-root")
            .w_full()
            .h_full()
            .fill(p.bg)
            .child(views::titlebar::bar(s, &p, cx, mobile))
            .child(body)
    } else {
        // Desktop: the left sidebar's fill runs to the very top, but its content is
        // inset by the band height so it lines up with the content pane below the
        // band, one clean title strip across the whole window. On macOS that same
        // inset is where the traffic lights sit (top-left, over the sidebar).
        let sidebar_top = views::titlebar::HEIGHT;
        row()
            .key("app-root")
            .w_full()
            .h_full()
            .fill(p.bg)
            .child(if s.sidebar_collapsed {
                // Collapsed: a 0-width placeholder keeps the resize handle at a
                // stable sibling slot, so one drag survives the collapse→expand
                // swap. The handle itself renders the visible rail.
                col().key("sidebar-slot").w(0.0).h_full()
            } else {
                views::sidebar::sidebar(
                    s,
                    &p,
                    cx,
                    scale,
                    views::sidebar::SidebarMode::Rail,
                    sidebar_top,
                )
            })
            .child(views::sidebar::resize_handle(s.sidebar_collapsed, &p))
            .child(
                col()
                    .key("shell")
                    .grow(1.0)
                    .min_h(0.0)
                    // Let the shell shrink below its content's min-content width. Without
                    // this a wide browse grid's min-content latches the shell (and so the
                    // whole app) wider than the window on resize-DOWN, the content, and
                    // the title band with it, overflow past the right edge and shove the
                    // `_ [] X` controls off-screen. Pairs with `min_w(0)` on `content` and
                    // each browse page so the grid reflows instead of overflowing.
                    .min_w(0.0)
                    .child(views::titlebar::bar(s, &p, cx, mobile))
                    .child(content_pane(s, &p, cx, scale, vp)),
            )
    };

    // Overlay layer: the shell, plus any open dropdown's panel (Settings →
    // Language) and the expanded signal-path panel, mounted on top so they draw
    // over everything and escape the content scroll viewport's clip (see
    // `views::dropdown`).
    //
    // ALWAYS wrap the shell in this keyed root, even with no overlays. A conditional
    // wrap (`shell` alone when empty, wrapped when not) moved the shell one level
    // deeper the instant a dropdown opened, which rune read as a brand-new
    // `settings-scroll` and reset its scroll to the top (the "opening a dropdown jumps
    // the page to the top" bug). A constant structure keeps every scroll viewport's
    // identity, and thus its offset, stable whether or not an overlay is open.
    let mut overlays = views::settings::settings_overlays(s, &p, cx);
    overlays.extend(views::signal_path::overlay(s, &p));
    overlays.extend(views::titlebar::overlay(s, &p));
    overlays.extend(views::add_to_playlist::overlay(s, &p));
    overlays.extend(views::scans::overlay(s, &p, scale));
    overlays.extend(views::track_menu::overlay(s, &p));
    overlays.extend(views::artwork_crop::overlay(s, &p, cx));
    overlays.extend(views::playlists::new_playlist_overlay(s, &p));
    // The bottom-right notification stack (minimized-to-tray, update available, ...). Pinned
    // to the corner and sized to its content, so it never blocks the UI; added before the
    // modals so a modal dialog still draws above it.
    overlays.extend(views::toast::overlay(s, &p, vp));
    // The crash-report modal draws over everything, on any route, last, so it
    // stacks above any panel still mounted beneath it.
    if let Some(dialog) = crash_overlay(s, &p) {
        overlays.push(dialog);
    } else if let Some(dialog) = move_overlay(s, &p) {
        // One modal at a time: after a crash, that report comes first.
        overlays.push(dialog);
    } else if let Some(dialog) = rosetta_overlay(s, &p) {
        overlays.push(dialog);
    }
    if let Some(dialog) = uninstall_overlay(s, &p) {
        overlays.push(dialog);
    }
    let root = el().key("overlay-root").w_full().h_full();
    root.child(shell).children(overlays)
}

/// The routed main content area, keyed `"content"`. On desktop it fills the
/// space beside the sidebar; on mobile it is the whole window.
/// Why the "couldn't play that track" banner is showing (see [`State::playback_notice`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PlaybackNotice {
    /// The track's format can't be decoded in this build (e.g. AAC, gated off behind a
    /// patent): the file is fine, but THIS build won't play it.
    Unsupported,
    /// The track failed to start for another reason (unreadable / corrupt file).
    Failed,
}

/// The dismissable "couldn't play that track" banner, or `None` when the last track-start
/// succeeded. Rendered at the top of the content pane (always visible, unlike a per-page
/// notice) so a track that silently refuses to play, a gated-off AAC file, say, tells the
/// user WHY instead of being an unexplained no-op. The ✕ dismisses it; it also clears itself
/// when a track actually plays (see the `Tick` handler).
fn playback_notice_banner(s: &State, p: &theme::Palette) -> Option<El> {
    use crate::ui::{radius, space};
    let msg = match s.playback_notice? {
        PlaybackNotice::Unsupported => t!("playback.cantPlayUnsupported"),
        PlaybackNotice::Failed => t!("playback.cantPlay"),
    };
    let dismiss = el()
        .key("playback-notice-dismiss")
        .role("button")
        .label(t!("playback.dismiss").to_string())
        .focusable(true)
        .padding(space::XS)
        .radius(radius::SM)
        .cursor(rune::Cursor::Pointer)
        .on_press(|st: &mut State| st.playback_notice = None)
        .child(rune::text("\u{2715}".to_string()).color(p.text_secondary));
    Some(
        row()
            .key("playback-notice")
            .w_full()
            .gap(space::SM)
            .padding(space::MD)
            .fill(p.card)
            .border(1.0, p.border)
            .child(
                rune::text(msg.to_string())
                    .key("playback-notice-text")
                    .color(p.warning)
                    .wrap()
                    .grow(1.0),
            )
            .child(dismiss),
    )
}

fn content_pane(
    s: &State,
    p: &theme::Palette,
    cx: &mut Cx<State>,
    scale: f32,
    vp: ui::Viewport,
) -> El {
    // `vp` is the WINDOW viewport (derived in `view`): mobile means the shell is
    // single-pane. Settings keys its rail-vs-tab-strip switch on it so a desktop
    // window keeps the rail even when its content pane is moderately narrow. Detail
    // pages fold on their own pane width (`detail_row_width`), like the Tracks list.
    //
    // Cache the content pane's laid-out width so a render-only section off the `cx`
    // path (the album Scans grid, via `State::content_pane_w`) can size its responsive
    // flow. Read before building the page so the album detail sees this frame's value;
    // the measurement is previous-frame layout (like the zoom wrapper below), so the
    // very first frame keeps the stored default.
    if let Some([w, _]) = cx.layout_size("content") {
        s.content_pane_w_px.set(w);
    }
    let page = match s.route {
        Route::Home => views::home::home_page(s, p, cx, scale).grow(1.0),
        Route::Library => views::library::track_list(s, p, cx, scale).grow(1.0),
        Route::Albums => views::albums::albums_page(s, p, cx, scale).grow(1.0),
        Route::Album => views::albums::album_detail(s, p, cx, scale).grow(1.0),
        Route::Artists => views::artists::artists_page(s, p, cx, scale).grow(1.0),
        Route::Artist => views::artists::artist_detail(s, p, cx, scale).grow(1.0),
        Route::Genres => views::genres::genres_page(s, p, cx).grow(1.0),
        Route::Genre => views::genres::genre_detail(s, p, cx, scale).grow(1.0),
        Route::Playlists => views::playlists::page(s, p, cx, scale).grow(1.0),
        Route::Playlist => views::playlist_detail::page(s, p, scale, vp).grow(1.0),
        Route::Settings => views::settings::settings_page(s, p, cx, vp).grow(1.0),
    };
    // Content zoom (Ctrl +/-/0): lay the page out in a `pane / zoom` logical box and
    // scale it back up to fill the pane. Because the page, and its responsive grid,
    // lays out in that smaller logical width, the grid re-columns: a true reflow zoom,
    // not a paint-only magnify. At 100 % we skip the wrapper so the common path's
    // layout is untouched. `content`'s own size is parent-driven (grow), so reading it
    // back here is stable (no feedback with the wrapper we size from it).
    let inner = if (s.ui_zoom - 1.0).abs() < 0.001 {
        page
    } else {
        let [pane_w, pane_h] = cx.layout_size("content").unwrap_or([900.0, 700.0]);
        col()
            .key("content-zoom")
            .w(pane_w / s.ui_zoom)
            .h(pane_h / s.ui_zoom)
            // Hold the zoom frame to its measured width; a browse grid's min-content must
            // not expand it past the pane (see `shell`'s note), or the page overflows.
            .min_w(0.0)
            .scale(s.ui_zoom)
            .origin(0.0, 0.0)
            .child(page)
    };
    // `min_w(0)`: the content column tracks the shell's width, so a wide browse grid's
    // min-content can't hold it open when the window shrinks (reflow, don't overflow).
    let mut content = col().key("content").grow(1.0).min_h(0.0).min_w(0.0);
    // A standing "couldn't play that track" banner sits above whatever page is showing, so the
    // reason a play attempt produced silence is visible everywhere, not buried in one page.
    if let Some(banner) = playback_notice_banner(s, p) {
        content = content.child(banner);
    }
    content.child(inner)
}

/// The "Move to Applications" prompt's state (see `app_location`).
#[derive(Clone, Debug)]
pub(crate) struct MoveOffer {
    bundle: PathBuf,
    place: app_location::Place,
    /// Why the last attempt failed, shown in the dialog.
    error: Option<String>,
}

/// "Keep Here": close the prompt, and for a folder the user picked (not a disk
/// image or a translocated copy, which can't be kept) don't ask again.
fn keep_here(s: &mut State) {
    if let Some(o) = s.move_offer.take()
        && o.place == app_location::Place::Elsewhere
    {
        config::save_move_prompt_kept(&o.bundle.to_string_lossy());
    }
}

/// "Move to Applications": copy the bundle there and quit; the quit hook starts
/// the moved copy and ejects the disk image.
fn move_to_applications(s: &mut State, tx: &mut Tx) {
    let Some(o) = s.move_offer.as_mut() else {
        return;
    };
    match app_location::move_to_applications(&o.bundle, &o.place) {
        Ok(_) => {
            s.move_offer = None;
            tx.quit();
        }
        Err(e) => {
            tracing::error!("moving to Applications failed: {e}");
            o.error = Some(e);
        }
    }
}

/// The "Move to Applications" modal: what's wrong with where the app runs, and
/// the two choices. Escape / an outside press is "Keep Here" for this session
/// only, so a dismissal never silences the prompt for good.
fn move_overlay(s: &State, p: &theme::Palette) -> Option<El> {
    let o = s.move_offer.as_ref()?;
    let (body_key, body) = match o.place {
        app_location::Place::DiskImage { .. } => ("move-body-dmg", t!("move.bodyDiskImage")),
        _ => ("move-body", t!("move.body")),
    };
    let mut panel = views::dialog::card("move-dialog", views::dialog::W_MD, p)
        .child(views::dialog::heading(
            t!("move.title").to_string(),
            None,
            p,
        ))
        .child(
            rune::text(body.to_string())
                .key(body_key)
                .color(p.text_secondary)
                .wrap(),
        );
    if let Some(e) = &o.error {
        panel = panel.child(
            rune::text(t!("move.failed", error => e).to_string())
                .key("move-error")
                .color(p.danger)
                .wrap(),
        );
    }
    panel = panel.child(views::dialog::footer(vec![
        views::dialog::button(
            "move-keep",
            t!("move.keep").to_string(),
            false,
            true,
            p,
            keep_here,
        ),
        views::dialog::button_tx(
            "move-accept",
            t!("move.accept").to_string(),
            true,
            p,
            move_to_applications,
        ),
    ]));
    Some(views::dialog::scrim("move", panel, |s: &mut State| {
        s.move_offer = None;
    }))
}

/// The "Switch to the Apple silicon version?" modal for an Intel build running
/// under Rosetta. "Not Now" (or Escape) asks again next launch; the Updates
/// page keeps offering the switch meanwhile.
fn rosetta_overlay(s: &State, p: &theme::Palette) -> Option<El> {
    if !s.rosetta_offer {
        return None;
    }
    let panel = views::dialog::card("rosetta-dialog", views::dialog::W_MD, p)
        .child(views::dialog::heading(
            t!("rosetta.title").to_string(),
            None,
            p,
        ))
        .child(
            rune::text(t!("rosetta.body").to_string())
                .color(p.text_secondary)
                .wrap(),
        )
        .child(views::dialog::footer(vec![
            views::dialog::button(
                "rosetta-later",
                t!("rosetta.later").to_string(),
                false,
                true,
                p,
                |s: &mut State| s.rosetta_offer = false,
            ),
            views::dialog::button(
                "rosetta-switch",
                t!("rosetta.switch").to_string(),
                true,
                true,
                p,
                updater::switch_to_native,
            ),
        ]));
    Some(views::dialog::scrim("rosetta", panel, |s: &mut State| {
        s.rosetta_offer = false;
    }))
}

/// The uninstall confirmation: exactly what goes (and that music stays), the
/// package-manager command where the package isn't ours to remove, then Cancel
/// or a red Uninstall that quits the app and removes everything as it closes.
fn uninstall_overlay(s: &State, p: &theme::Palette) -> Option<El> {
    use crate::ui::space;
    if !s.uninstall_confirm {
        return None;
    }
    let plan_app = uninstall::app_removal();
    let mut items = vec![
        t!("uninstall.itemSettings").to_string(),
        t!("uninstall.itemCaches").to_string(),
        t!("uninstall.itemSignIns").to_string(),
    ];
    match &plan_app {
        uninstall::AppRemoval::Trash(_) => items.push(t!("uninstall.itemAppTrash").to_string()),
        uninstall::AppRemoval::Uninstaller(_) | uninstall::AppRemoval::AppImage(_) => {
            items.push(t!("uninstall.itemApp").to_string());
        }
        _ => {}
    }
    let mut panel = views::dialog::card("uninstall-dialog", views::dialog::W_MD, p)
        .child(views::dialog::heading(
            t!("uninstall.confirmTitle").to_string(),
            None,
            p,
        ))
        .child(
            col().gap(space::XS).children(
                items
                    .into_iter()
                    .map(|i| rune::text(format!("• {i}")).color(p.fg).wrap()),
            ),
        )
        .child(
            rune::text(t!("uninstall.keepsMusic").to_string())
                .color(p.text_secondary)
                .wrap(),
        );
    if let uninstall::AppRemoval::PackageManager(cmd) = &plan_app {
        panel = panel.child(
            rune::text(t!("uninstall.packageManager", command => cmd).to_string())
                .key("uninstall-package-hint")
                .color(p.text_secondary)
                .wrap(),
        );
    }
    panel = panel.child(views::dialog::footer(vec![
        views::dialog::button(
            "uninstall-cancel",
            t!("uninstall.cancel").to_string(),
            false,
            true,
            p,
            |s: &mut State| s.uninstall_confirm = false,
        ),
        views::dialog::button_danger_tx(
            "uninstall-confirm",
            t!("uninstall.confirm").to_string(),
            p,
            confirm_uninstall,
        ),
    ]));
    Some(views::dialog::scrim("uninstall", panel, |s: &mut State| {
        s.uninstall_confirm = false;
    }))
}

/// Confirmed: stage the uninstall and quit; the quit hook removes everything.
fn confirm_uninstall(s: &mut State, tx: &mut Tx) {
    s.uninstall_confirm = false;
    tracing::info!("uninstalling: removing Soul Player and its data on quit");
    uninstall::stage(uninstall::plan());
    tx.quit();
}

/// Hide the crash prompt for this session, also the modal's Escape / outside-press
/// dismiss handler.
fn dismiss_crash(s: &mut State) {
    s.crashed_last_session = false;
}

/// The crash-report **modal**, mounted on the overlay layer (over any route) when
/// the previous session ended abnormally (`logging::begin_session`): a centered
/// card over a dim scrim. Dismisses on Escape or an outside press (`El::modal`),
/// the same as its Dismiss button.
fn crash_overlay(s: &State, p: &theme::Palette) -> Option<El> {
    if !s.crashed_last_session {
        return None;
    }
    Some(views::dialog::scrim(
        "crash",
        crash_dialog(p),
        dismiss_crash,
    ))
}

/// The centered crash-report dialog card: a short message and Dismiss / Report
/// actions. Report opens the same pre-filled GitHub issue as Settings → About and
/// closes the dialog.
fn crash_dialog(p: &theme::Palette) -> El {
    use crate::ui::{fx, radius, space, type_};
    // Report carries a GitHub glyph, so it is built here rather than via the plain
    // `dialog::button`; it keeps the shared button's inset, radius, and feedback.
    let report = el()
        .key("crash-report")
        .role("button")
        .label(t!("crash.report").to_string())
        .focusable(true)
        .px(space::LG)
        .py(space::SM)
        .radius(radius::SM)
        .fill(p.primary)
        .cursor(rune::Cursor::Pointer)
        .hover(p.bg.alpha(fx::HOVER_FILL))
        .press(p.bg.alpha(fx::PRESS_FILL))
        .child(
            row()
                .gap(space::SM)
                .center_y()
                .child(rune::icon(&views::icons::GITHUB, 16.0).color(p.bg))
                .child(
                    rune::text(t!("crash.report").to_string())
                        .font(type_::LABEL)
                        .color(p.bg),
                ),
        )
        .on_press(|s: &mut State| {
            let device = s.output_device.clone();
            dismiss_crash(s);
            std::thread::spawn(move || crate::report::open_issue(device));
        });
    views::dialog::card("crash-dialog", views::dialog::W_SM, p)
        .child(rune::text(t!("crash.body").to_string()).color(p.fg).wrap())
        .child(views::dialog::footer(vec![
            views::dialog::button(
                "crash-dismiss",
                t!("crash.dismiss").to_string(),
                false,
                true,
                p,
                dismiss_crash,
            ),
            report,
        ]))
}

/// Show or hide a primary nav item (Settings → Navigation), persisting the
/// change. Hiding only removes the sidebar entry; the Settings gear is always
/// reachable, so the nav can never strand the user.
pub(crate) fn set_nav_visible(s: &mut State, id: &str, visible: bool) {
    let was = s.nav_visible(id);
    if visible == was {
        return;
    }
    if visible {
        s.nav_hidden.retain(|h| h != id);
    } else {
        s.nav_hidden.push(id.to_string());
    }
    config::save_nav_hidden(&s.nav_hidden);
}

/// The window handle, captured in `on_ready`, so `flush_on_exit` can read the
/// final geometry (`placement()`). A static because the exit hooks receive only
/// `&mut State`, and set synchronously there (a queued `ah.update` may not run
/// before exit). `None` in headless tests.
static WINDOW: std::sync::Mutex<Option<rune::WindowHandle>> = std::sync::Mutex::new(None);

/// The system tray, kept (not leaked) so the theme watcher can recreate it in the
/// other colour variant when the OS taskbar flips light/dark (Rune has no live
/// tray-icon update). `None` on macOS / where the tray couldn't start.
#[cfg(any(not(target_os = "macos"), test))]
static TRAY: std::sync::Mutex<Option<rune::Tray>> = std::sync::Mutex::new(None);

/// Whether this process is running inside a Flatpak sandbox.
///
/// `FLATPAK_ID` is set by the Flatpak runtime for every app it starts, and is
/// the documented way to detect it from inside.
pub(crate) fn in_flatpak() -> bool {
    std::env::var_os("FLATPAK_ID").is_some()
}

/// How this app identifies itself to the desktop: the Wayland `app_id` / X11
/// `WM_CLASS`, and the MPRIS bus-name suffix. Those two and the installed
/// `.desktop` file's basename must all be the SAME string, that equality is
/// the only thing letting a compositor resolve a window, or a media applet
/// resolve a player, to this app's icon.
///
/// Normally the binary name, which is what cargo-packager names the entry
/// after (`{main_binary_name}.desktop`) for the .deb and the AppImage.
///
/// Inside a **Flatpak** it must instead be `$FLATPAK_ID`, and not merely as a
/// convention: Flatpak installs the entry as `$FLATPAK_ID.desktop`, and its
/// D-Bus policy auto-grants exactly one MPRIS name,
/// `org.mpris.MediaPlayer2.$FLATPAK_ID`. Keeping the binary name there would
/// mean the sandbox silently refuses the bus name the app asks for, so media
/// keys and the desktop's media controls would not see the player at all,
/// while everything else kept working. The alternative, asking for a broader
/// `--own-name` in the manifest, is both unnecessary and something Flathub
/// review pushes back on.
pub(crate) fn desktop_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| resolve_desktop_id(std::env::var("FLATPAK_ID").ok().as_deref()))
        .as_str()
}

/// The pure half of [`desktop_id`], split out so the fallback is testable
/// without mutating the process environment (which is racy across threads, and
/// `unsafe` as of the 2024 edition).
fn resolve_desktop_id(flatpak_id: Option<&str>) -> String {
    match flatpak_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => id.to_string(),
        None => env!("CARGO_BIN_NAME").to_string(),
    }
}

/// Refresh [`State::maximized`] from the live window, so the title bar's
/// maximize button can show the restore glyph while maximized.
///
/// `placement()` is the only thing Rune exposes that carries `is_maximized`,
/// and it returns `None` **on Wayland**, it also reads the window position,
/// which Wayland deliberately hides from clients. There, the flag keeps
/// whatever [`toggle_maximized_from_titlebar`] last set, which is correct for
/// the app's own button and wrong only if the compositor maximizes the window
/// some other way (a keybind, a titlebar double-click). That is the best
/// available answer until Rune exposes `is_maximized` on its own; it is not a
/// reason to leave the glyph permanently stuck on every platform.
///
/// Full screen counts as maximized here: either way the useful action is
/// "put it back", which is what the restore glyph says.
fn sync_window_maximized(s: &mut State) {
    if let Some(p) = WINDOW
        .lock()
        .ok()
        .and_then(|w| w.as_ref().and_then(|w| w.placement()))
    {
        s.maximized = p.maximized || p.full_screen;
    }
}

/// Toggle the window between maximized and restored from the app's own caption
/// button, flipping [`State::maximized`] optimistically.
///
/// The optimistic flip is what makes the glyph swap on Wayland, where
/// [`sync_window_maximized`] can't read the real state back. Everywhere else
/// the next frame's sync overwrites it with the truth, so a compositor that
/// refused the request self-corrects rather than leaving the glyph lying.
fn toggle_maximized_from_titlebar(s: &mut State, tx: &mut Tx) {
    s.maximized = !s.maximized;
    tx.toggle_maximized();
}

/// Start playing the loaded library on launch when `SOUL_PLAYER_AUTOPLAY` is
/// set, the hook the Linux session E2E test uses to get a track playing.
///
/// Why a hook rather than driving the UI: the end-to-end test asserts what the
/// OS media session publishes (MPRIS metadata, artwork, transport), and that
/// needs a track LOADED. Clicking a row to get there would mean injecting
/// synthetic pointer events into a compositor, a far more fragile dependency
/// than one env var, and it would test the click path rather than the thing
/// under test.
///
/// Joins the existing `SOUL_PLAYER_*` dev/e2e family (`SOUL_PLAYER_FOLDER`,
/// `SOUL_PLAYER_NO_UPDATE`); unset in any normal run, so a user never trips it.
/// Issues the same `PlayContext` the "Play All" pill does, so the test exercises
/// the real play path.
fn autoplay_from_env(s: &mut State) {
    if std::env::var_os("SOUL_PLAYER_AUTOPLAY").is_none() {
        return;
    }
    let ids: Vec<u32> = s.library.iter().map(|t| t.id).collect();
    if ids.is_empty() {
        tracing::warn!("SOUL_PLAYER_AUTOPLAY set but the library is empty");
        return;
    }
    tracing::info!(tracks = ids.len(), "autoplay: starting the loaded library");
    s.host.send(Command::PlayContext { ids, start: 0 });
}

/// Final best-effort flush on app exit, window close, Quit, or OS logout, run
/// once even if both `on_close` and `on_quit` fire. Config is already persisted on
/// change and each root's identity is durable (written before every publish); this
/// forces a final flush of the warm-startup metadata half and marks a clean exit
/// (so the next launch doesn't show the crash prompt).
fn flush_on_exit(s: &mut State) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    // Force a final flush of each warm root's disposable metadata half (the identity
    // half is already durable, written before every publish), so the next launch is
    // warm with no re-read. The coalesce window is bypassed on exit.
    s.host.flush_scan_state();
    // Persist the window geometry so the next launch reopens where we left off.
    // `placement()` reads the live window, so it must happen before teardown.
    if let Some(p) = WINDOW
        .lock()
        .ok()
        .and_then(|w| w.as_ref().and_then(|w| w.placement()))
    {
        config::save_window_geometry(p.position, p.content_size, p.maximized, p.minimized);
    }
    logging::end_session();
    tracing::info!("Soul Player exiting");
}

/// Dispatch an OS media-control event (routed from the media-session thread onto
/// the main thread), resolving relative seeks against the live playback position.
pub(crate) fn apply_media_event(s: &mut State, tx: &mut Tx, event: souvlaki::MediaControlEvent) {
    use media_session::SessionAction;
    match media_session::map_event(event, s.position_secs, s.duration_secs) {
        Some(SessionAction::Command(cmd)) => s.host.send(cmd),
        Some(SessionAction::Quit) => tx.quit(),
        Some(SessionAction::Raise) => raise_window(),
        None => {}
    }
}

/// Bring the window to the user: MPRIS `Raise`, sent when someone clicks the
/// player's name in a media applet (GNOME's media controls, KDE's, waybar …).
///
/// Worth implementing rather than ignoring because souvlaki advertises
/// `CanRaise = true` unconditionally, the desktop is *told* the player can be
/// raised, so dropping the event makes a control that looks live do nothing.
///
/// `show()` before `focus()`: the window may be hidden to the tray, in which
/// case focusing something invisible achieves nothing.
///
/// **This cannot raise the window on Wayland**, and that is a protocol rule
/// rather than something to fix here. Wayland prevents focus stealing: a client
/// is activated only by presenting an `xdg_activation_v1` token minted by
/// whoever asked for it, and an MPRIS `Raise` carries no token, the interface
/// has no field for one. winit's `focus_window()` is documented as a no-op
/// there, and measured as one: driving `Raise` against a real headless sway
/// session with a second window holding focus moved nothing, and set no urgency
/// hint either. Rune's own activation path (`platform/activation.rs`) needs the
/// same token, and its `reopen::front` is macOS-only.
///
/// It is still worth doing rather than dropping the event. On X11,
/// including an Xwayland session, `focus_window()` works and the window comes
/// forward; and `show()` un-hides a window that was put away to the tray on
/// every backend. The alternative is a control the desktop is *told* is live
/// (souvlaki hardcodes `CanRaise = true`) that provably does nothing at all.
fn raise_window() {
    let Ok(guard) = WINDOW.lock() else {
        return;
    };
    if let Some(w) = guard.as_ref() {
        w.show();
        w.focus();
    }
}

/// Rebuild the live system-tray menu (its now-playing header + Play/Pause label) from the
/// current state, and record the (id, playing) baseline the change-gate compares against.
/// Unconditional: callers either gate on a change (the per-tick feed) or need a forced
/// resync (after the tray is recreated on a taskbar-theme flip, whose fresh menu is idle).
/// A no-op where there is no tray (creation failed); not compiled on macOS (no tray).
#[cfg(not(target_os = "macos"))]
fn refresh_tray_menu(s: &mut State) {
    s.tray_last_id = s.now_playing_id;
    s.tray_last_playing = s.playing;
    let title = s
        .now_playing_id
        .and_then(|id| s.track(id))
        .and_then(|t| t.title.clone());
    if let Ok(guard) = TRAY.lock()
        && let Some(tray) = guard.as_ref()
    {
        systray::refresh(tray, title.as_deref(), s.playing);
    }
}

/// Push now-playing changes to the OS media session after each event is folded
/// into `State`. No-op until the session is up (`media_tx`).
fn feed_media_session(s: &mut State) {
    // Now-playing toast on a genuine track change, gated to backgrounded-only.
    // Done before the media-session gate below so it fires regardless of whether
    // the OS session (`media_tx`) is up, and tracked by its own `notify_last_id`.
    if s.now_playing_id != s.notify_last_id {
        s.notify_last_id = s.now_playing_id;
        if let Some(track) = s.now_playing_id.and_then(|id| s.track(id)) {
            let title = track.title.clone().unwrap_or_default();
            let artist = track.artist.clone().unwrap_or_default();
            notify::now_playing(s.focused, &title, &artist);
        }
    }

    // Keep the tray menu's now-playing header + Play/Pause label current, gated on an actual
    // (track, playing) change so the native menu is not rebuilt every tick. Done before the
    // media-session gate below so it tracks playback even if the OS session never came up.
    #[cfg(not(target_os = "macos"))]
    if s.now_playing_id != s.tray_last_id || s.playing != s.tray_last_playing {
        refresh_tray_menu(s);
    }

    let Some(tx) = s.media_tx.clone() else {
        return;
    };
    // A track that is loaded but stopped (MPRIS `Stop`, or a deck that ended)
    // is NOT the same as paused: the OS transport has a distinct Stopped
    // status. `now_playing_id.is_none()` alone misses it, because Stop leaves
    // the track loaded.
    let stopped_now = s.now_playing_id.is_none() || s.play_state == PlayState::Stopped;
    let prev = media_session::Snapshot {
        id: s.media_last_id,
        playing: s.media_last_playing,
        stopped: s.media_last_stopped,
    };
    let cur = media_session::Snapshot {
        id: s.now_playing_id,
        playing: s.playing,
        stopped: stopped_now,
    };
    let since = s
        .media_last_push
        .map_or(std::time::Duration::from_secs(3600), |t| t.elapsed());
    let push = media_session::decide_push(&prev, &cur, since);

    if push == media_session::Push::TrackAndPlayback
        && let Some(track) = s.now_playing_id.and_then(|id| s.track(id))
    {
        let _ = tx.send(media_session::Update::Track(media_session::TrackMeta {
            id: track.id,
            title: track.title.clone().unwrap_or_default(),
            artist: track.artist.as_deref().unwrap_or_default().to_string(),
            album: track.album.as_deref().unwrap_or_default().to_string(),
            duration_secs: track.duration_secs,
        }));
    }
    if push != media_session::Push::Nothing {
        let _ = tx.send(media_session::Update::Playback(media_session::Playback {
            playing: s.playing,
            stopped: stopped_now,
            position_secs: s.position_secs,
        }));
        s.media_last_push = Some(std::time::Instant::now());
    }
    s.media_last_id = s.now_playing_id;
    s.media_last_playing = s.playing;
    s.media_last_stopped = stopped_now;
}

/// The window's native handle as an `isize` (Windows HWND) for the media session's
/// SMTC; `None` on macOS/Linux, where souvlaki needs no handle.
#[cfg(target_os = "windows")]
fn window_hwnd(wh: &rune::WindowHandle) -> Option<isize> {
    wh.with_raw_handle(|handle| match handle.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    })
    .ok()
    .flatten()
}

#[cfg(not(target_os = "windows"))]
fn window_hwnd(_wh: &rune::WindowHandle) -> Option<isize> {
    None
}

/// Start following the OS taskbar theme with the window icon, so the no-tile mark
/// never vanishes when the user flips Windows between light and dark. The mark is a
/// filled polygon with no backing tile, so the two variants are colour-inverted
/// (white body for a dark taskbar, dark body for a light one), the same trick the
/// website favicon uses.
///
/// Call once, after the window exists. Rune only sets an icon at window creation, and
/// winit does not reliably emit a theme-change event on Windows, so `soul_window_icon`
/// runs a tiny background thread that blocks on the theme registry key and re-points
/// the window icon the instant it flips (it owns the `unsafe`, so this crate stays
/// `#![forbid(unsafe_code)]`). On each later flip it also recreates the system tray
/// in the other colour variant, since Rune can't repaint a live tray icon. No-op off
/// Windows: macOS keeps its tile (legible on either Appearance) and Linux takes its
/// icon from the `.desktop` file.
fn start_taskbar_icon_theming(
    hwnd: Option<isize>,
    tray_host: PlayerHandle,
    ah: rune::AppHandle<State>,
) {
    // macOS has no Rune tray backend (and its Dock icon is handled separately), so
    // the whole watcher-plus-tray-recreation is gated to where `systray` exists.
    #[cfg(any(not(target_os = "macos"), test))]
    {
        let Some(hwnd) = hwnd else { return };
        soul_window_icon::watch_taskbar_icon(
            hwnd,
            include_bytes!("../icons/icon.png"), // dark taskbar → white-bodied mark
            include_bytes!("../icons/icon-light.png"), // light taskbar → dark-bodied mark
            move |dark: bool| {
                // The window icon is handled inside the watcher; follow with the
                // tray. Drop the old one first (removes its icon) so there are never
                // two.
                {
                    let mut guard = TRAY.lock().unwrap_or_else(|e| e.into_inner());
                    *guard = None;
                    *guard = systray::create(tray_host.clone(), ah.clone(), dark);
                }
                // The recreated tray starts with the IDLE menu; resync it to the live
                // now-playing state on the main thread (where `State` lives), so the header
                // and Play/Pause label don't go stale after a taskbar-theme flip. Gated to
                // match `refresh_tray_menu` + the `tray_last_*` fields (absent on macOS,
                // where this watcher block still compiles for its own tests).
                #[cfg(not(target_os = "macos"))]
                ah.update(|s: &mut State, _tx: &mut Tx| refresh_tray_menu(s));
            },
        );
    }
    #[cfg(all(target_os = "macos", not(test)))]
    let _ = (hwnd, tray_host, ah);
}

/// `AppSpec::setup`: wires the app's `Waker` into the unified media cache (covers, artists,
/// custom/generated images and the album-scans gallery; cheat-sheet §5b/§6a) so a decoded cover
/// or scan wakes a redraw instead of needing a poll loop.
fn setup_art(s: &mut State, waker: Waker) {
    s.media.wire(waker);
    // Spin up the off-thread browse-model builder too (F-P1), so a cold first visit to
    // Albums / Artists / an album / a playlist paints a skeleton and streams the heavy
    // O(library) build in, instead of stalling the UI thread on it.
    s.warmer.wire();
}

/// Content-pane zoom bounds and step (Ctrl +/-/0). 1.0 = 100 %. **Zoom-IN only**:
/// the reflow lays the pane out at `size / zoom`, so below 100 % that box is
/// *larger* than the window and Rune's paint-scale (which doesn't shrink the
/// layout box) clips it. The floor is therefore 100 %; a sub-100 % "fit more"
/// zoom is a follow-up that needs logical size-scaling, not a paint transform.
const MIN_ZOOM: f32 = 1.0;
const MAX_ZOOM: f32 = 2.0;
const ZOOM_STEP: f32 = 0.1;

/// A loaded/requested zoom coerced to a sane value: non-finite → 1.0, else clamped
/// to `[MIN_ZOOM, MAX_ZOOM]`. Guards a hand-edited config and keeps `set_zoom` total.
fn sane_zoom(z: f32) -> f32 {
    if z.is_finite() {
        z.clamp(MIN_ZOOM, MAX_ZOOM)
    } else {
        1.0
    }
}

/// The zoom one step `dir` (+1 in / −1 out) from `current`, snapped to the
/// `ZOOM_STEP` grid and clamped to the legal range. Pure, so view and test agree.
pub(crate) fn stepped_zoom(current: f32, dir: i32) -> f32 {
    let steps = (current / ZOOM_STEP).round() + dir as f32;
    let next = (steps * ZOOM_STEP * 100.0).round() / 100.0;
    next.clamp(MIN_ZOOM, MAX_ZOOM)
}

/// Set the content-pane zoom and persist it (a no-op when unchanged).
pub(crate) fn set_zoom(s: &mut State, zoom: f32) {
    let zoom = sane_zoom(zoom);
    if (s.ui_zoom - zoom).abs() > f32::EPSILON {
        s.ui_zoom = zoom;
        config::save_ui_zoom(zoom);
    }
}

/// `AppSpec::on_key`: transport and volume shortcuts, so the head is
/// drivable from the keyboard alone (Space, arrows, `s`/`r`). Only
/// key-*down* events ever reach `on_key` in the first place, Rune's
/// `Runtime::key`/physical-input dispatch never forwards a release as a
/// logical `KeyEvent` (`crates/rune/src/runtime/input/keys.rs`'s
/// `queue_key`/`physical_then`: a release with no text/IME fallback is
/// handled as a `PhysicalInput` observation, not queued as a `KeyEvent`),
/// and `Tx::key_repeat()` flags the OS's auto-repeat of a held key, so a
/// held arrow doesn't re-fire every frame. Letters with no modifier arrive
/// as `Key::Text` (`Key::Command(c)` is reserved for Cmd/Ctrl chords), so
/// `s`/`r` are matched there.
fn handle_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // Track Shift (bare press/release arrives here thanks to `App::modifier_keys`;
    // other keys carry it in `mods`) so an EQ number drag can fine-tune while held.
    // The `Key::Modifier` event itself falls through to the `_` arms below.
    s.shift_held = ev.mods.shift;
    if tx.key_repeat() {
        return false;
    }
    // Rebinding: while a Settings → Keyboard row is "listening", capture the next real
    // chord as that action's new binding (Escape cancels, a taken chord is refused with a
    // note), and consume the event either way so it never also fires the old binding.
    if let Some(action) = s.kbd_capturing {
        // Only honour capture with the Keyboard pane actually open; if the user navigated
        // away with a row still armed, drop it so the next keypress isn't swallowed.
        let on_pane = s.route == Route::Settings && s.settings_tab == SettingsTab::Keyboard;
        if !on_pane {
            s.kbd_capturing = None;
        } else {
            if matches!(ev.key, Key::Escape) {
                s.kbd_capturing = None;
            } else if let Some(chord) = shortcuts::event_to_chord(ev) {
                match s
                    .shortcuts
                    .conflict(&chord, action, rune::KeyPlatform::current())
                {
                    Some(other) => {
                        // Keep the old binding; tell the pane which action owns the key.
                        s.kbd_conflict = Some((action, other));
                        s.kbd_capturing = None;
                    }
                    None => {
                        s.shortcuts.set(action, chord);
                        s.kbd_capturing = None;
                        s.kbd_conflict = None;
                        config::save_keybinds(&s.shortcuts.overrides());
                    }
                }
            }
            // A bare modifier (not yet a full chord) keeps listening; all consumed.
            return true;
        }
    }
    // An open dropdown is light-dismiss (no modal): Escape closes it. Its backdrop
    // handles the outside-press + scroll dismissals.
    if s.open_dropdown.is_some() && matches!(ev.key, Key::Escape) {
        close_dropdown(s);
        return true;
    }
    // The fullscreen scans viewer owns the arrows, Home/End and Escape WHILE IT IS OPEN, ahead
    // of the transport Left/Right (seek) arms below, so Previous/Next page the gallery and Esc
    // closes it; closed, `viewer_key` is a no-op and those keys reach the transport as usual.
    // The overlay carries the SAME `viewer_key` on its own `El::on_key`, which wins over the
    // modal's focus traversal when one of its controls holds focus; this app-level arm covers
    // the case where nothing inside the viewer is focused. Ctrl-chorded Left/Right stay the
    // transport's (prev/next track), so `viewer_key` leaves them to fall through. Held-key
    // auto-repeat already returned above, so a held arrow never races the pages ahead.
    if viewer_key(s, &ev.key, ev.mods.ctrl) {
        return true;
    }
    // The track context menu is light-dismiss too: Escape closes it (its backdrop handles
    // the outside-press + scroll dismissals).
    if s.track_menu.is_some() && matches!(ev.key, Key::Escape) {
        views::track_menu::close_track_menu(s);
        return true;
    }
    // Focus the Tracks filter with "/" (a focused field then consumes keys itself); not a
    // rebindable transport action, and route-specific, so it stays a dedicated branch.
    if let Key::Text(t) = &ev.key
        && t == "/"
        && matches!(s.route, Route::Library)
    {
        s.library_search.focused = true;
        return true;
    }
    // The rebindable transport shortcuts, dispatched through the live keybinding table so
    // what the Settings → Keyboard pane shows is exactly what fires (see `crate::shortcuts`).
    if let Some(action) = s.shortcuts.action_for(ev) {
        dispatch_shortcut(s, action);
        return true;
    }
    // Content zoom (Ctrl +/-/0, ⌘ on macOS): "=" / "+" zoom in, "-" / "_" out, "0" resets to
    // 100 %. Ctrl/⌘ chords arrive as `Key::Command(char)`. Not rebindable.
    match &ev.key {
        Key::Command('=') | Key::Command('+') => set_zoom(s, stepped_zoom(s.ui_zoom, 1)),
        Key::Command('-') | Key::Command('_') => set_zoom(s, stepped_zoom(s.ui_zoom, -1)),
        Key::Command('0') => set_zoom(s, 1.0),
        _ => return false,
    }
    true
}

/// Run the effect of a rebindable [`shortcuts::ShortcutAction`].
fn dispatch_shortcut(s: &mut State, action: shortcuts::ShortcutAction) {
    use shortcuts::ShortcutAction as A;
    match action {
        A::PlayPause => s.host.send(Command::TogglePlay),
        A::Next => s.host.send(Command::Next),
        A::Prev => s.host.send(Command::Prev),
        A::VolumeUp => set_volume(s, s.volume + 0.05),
        A::VolumeDown => set_volume(s, s.volume - 0.05),
        A::Mute => s.host.send(Command::ToggleMute),
        A::Shuffle => s.host.send(Command::SetShuffle(!s.shuffle)),
        A::RepeatCycle => {
            let next = match s.repeat {
                RepeatMode::Off => RepeatMode::All,
                RepeatMode::All => RepeatMode::One,
                RepeatMode::One => RepeatMode::Off,
            };
            s.host.send(Command::SetRepeat(next));
        }
    }
}

/// Settings → Keyboard: start "listening" for `action`'s new chord (the next key press is
/// captured by `handle_key`). Toggles off if the same row is already listening.
pub(crate) fn start_kbd_capture(s: &mut State, action: shortcuts::ShortcutAction) {
    s.kbd_conflict = None;
    s.kbd_capturing = if s.kbd_capturing == Some(action) {
        None
    } else {
        Some(action)
    };
}

/// Restore one action to its default binding and persist.
pub(crate) fn reset_keybind(s: &mut State, action: shortcuts::ShortcutAction) {
    s.shortcuts.reset(action);
    s.kbd_capturing = None;
    s.kbd_conflict = None;
    config::save_keybinds(&s.shortcuts.overrides());
}

/// Restore every shortcut to its default binding and persist.
pub(crate) fn reset_all_keybinds(s: &mut State) {
    s.shortcuts.reset_all();
    s.kbd_capturing = None;
    s.kbd_conflict = None;
    config::save_keybinds(&s.shortcuts.overrides());
}

/// Snapshot scenes for headless e2e rendering (`--scene NAME`): each is a named
/// tweak to the initial state so `--snap` can capture a specific view. Inert in
/// normal use, only Rune's tooling `--scene` flag ever runs them.
fn scene_settings(s: &mut State) {
    s.route = Route::Settings;
}
/// Home with the window reported as maximized, so `--snap` can show the
/// title bar's RESTORE glyph (the state a screenshot otherwise can't reach:
/// headless runs have no window to maximize).
fn scene_maximized(s: &mut State) {
    s.maximized = true;
}
fn scene_home(s: &mut State) {
    s.route = Route::Home;
}
fn scene_settings_music(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
}
fn scene_settings_keyboard(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Keyboard;
}
fn scene_settings_audio(s: &mut State) {
    // Populate a live chain so the Signal-path card reads out (not "nothing playing").
    scene_signal_path(s);
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
}
/// Settings → Audio with the EQ enabled and a shaped curve, so `--snap` shows the
/// response-curve graph with its bands moved (not a flat line).
fn scene_settings_audio_eq(s: &mut State) {
    scene_settings_audio(s);
    // A gentle smiley: lift the lows (shelf) and highs (shelf), dip the mids.
    let mut bands = default_bands().to_vec();
    let gains = [6.0, 3.0, -2.0, -3.5, -2.5, 1.5, 4.0, 5.0];
    for (band, g) in bands.iter_mut().zip(gains) {
        band.gain_db = g;
    }
    // A 3-unit DSP chain so `--snap` shows the reorderable unit list; unit 0 (the
    // smile) is active.
    s.dsp_units = vec![
        DspUnit::Eq(EqUnit {
            bands,
            preamp_db: -2.0,
            enabled: true,
            name: None,
        }),
        // A named unit so `--snap` shows the "<name> (EQ)" rename in a header.
        DspUnit::Eq(EqUnit {
            name: Some("Vocal clarity".into()),
            ..EqUnit::default()
        }),
        DspUnit::Eq(EqUnit {
            enabled: false,
            ..EqUnit::default()
        }),
    ];
    // Open unit 0's card (the smile) so `--snap` shows its response graph; the
    // other two stay collapsed to their header rows.
    s.dsp_expanded = vec![true, false, false];
    // Select a mid band (unit 0, band 4) so its per-band curve shows.
    s.eq_selected = Some((0, 4));
    // Arm unit 0's card (as clicking into it would), so `--snap` shows the armed state:
    // the accent outline + the lit pencil that mark a card whose nodes/values take the
    // wheel.
    s.dsp_active = Some(0);
    // A synthetic spectrum (pink-ish decline + a few bumps) so `--snap` shows the
    // analyzer behind the curve, there is no live audio in a headless snapshot.
    s.spectrum = (0..SPECTRUM_COLS)
        .map(|i| {
            let t = i as f32 / (SPECTRUM_COLS - 1) as f32;
            let tilt = -24.0 - 30.0 * t;
            let bump = |c: f32, w: f32, g: f32| g * (-(((t - c) / w).powi(2))).exp();
            // A deterministic jitter so the snapshot looks like a real (jagged)
            // analyzer rather than a smooth synthetic curve.
            let n = i as f32;
            let jitter = 3.0 * (n * 2.3).sin() + 2.0 * (n * 0.9 + 1.0).cos();
            tilt + bump(0.12, 0.05, 15.0) + bump(0.55, 0.09, 11.0) + bump(0.82, 0.04, 8.0) + jitter
        })
        .collect();
}
/// Like [`scene_settings_audio_eq`] but with the master enable OFF, so `--snap`
/// shows the dimmed-when-off card (only the On/Off toggle stays lit).
fn scene_settings_audio_eq_off(s: &mut State) {
    scene_settings_audio_eq(s);
    // Unit 0 (the open card) disabled, so its body dims under the lit header toggle.
    s.dsp_units[0].set_enabled(false);
    s.eq_selected = None;
    s.dsp_active = None; // an off card isn't armed for editing
}
fn scene_settings_about(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::About;
}
/// Settings → Updates in each state the page can show.
fn scene_settings_updates(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Updates;
    s.update.supported = true;
    s.update.status = updater::UpdateStatus::UpToDate;
    s.update.last_checked =
        std::time::Instant::now().checked_sub(std::time::Duration::from_secs(5 * 60));
}
fn scene_update_found() -> update::Found {
    update::Found {
        version: "0.4.2".into(),
        notes: Some(
            "New\n• Settings → Updates: check on a schedule, install on quit\nFixed\n• A crash when a cover file was unreadable\nFaster\n• Library scans".into(),
        ),
        switch_to_native: false,
    }
}
fn scene_settings_updates_available(s: &mut State) {
    scene_settings_updates(s);
    s.update.status = updater::UpdateStatus::Available(scene_update_found());
}
/// A download in flight: 18.4 of 43.2 MB at 2.6 MB/s.
fn scene_settings_updates_downloading(s: &mut State) {
    scene_settings_updates(s);
    s.update.status = updater::UpdateStatus::Downloading(scene_update_found());
    s.update.progress = Some(scene_download_progress(Some(43_200_000)));
}
/// A download's progress, 18.4 MB in after a steady 2.6 MB/s.
fn scene_download_progress(total: Option<u64>) -> updater::DownloadProgress {
    let t0 = std::time::Instant::now();
    let mut pr = updater::DownloadProgress::start(t0);
    for i in 1..=8_u64 {
        pr.update(
            update::Progress {
                done: 2_300_000 * i,
                total,
            },
            t0 + std::time::Duration::from_millis(885 * i),
        );
    }
    pr
}
fn scene_settings_updates_ready(s: &mut State) {
    scene_settings_updates(s);
    s.update.auto_install = true;
    s.update.status = updater::UpdateStatus::Ready(scene_update_found());
}
fn scene_settings_updates_failed(s: &mut State) {
    scene_settings_updates(s);
    s.update.status = updater::UpdateStatus::Failed(
        "Could not fetch a valid release JSON from the remote".into(),
    );
}
fn scene_settings_updates_off(s: &mut State) {
    scene_settings_updates(s);
    s.update.supported = false;
    s.update.status = updater::UpdateStatus::Idle;
    s.update.last_checked = None;
}
/// Settings → Appearance (the tab the sweep audits for theme + nav toggles).
fn scene_settings_appearance(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Appearance;
}
/// Settings → Appearance with the theme editor open on a fresh draft, for
/// snapshotting and the a11y sweep of the editor's controls.
fn scene_settings_theme_editor(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Appearance;
    open_theme_editor_new(s, true);
}
/// Settings → Music Data with the add-source menu open (its scrim makes the page
/// inert), for sweeping the modal's option buttons.
fn scene_add_source_open(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.open_dropdown = Some("add-source".to_string());
}
/// The track context menu (`views::track_menu`) open for the first library track, so the
/// a11y sweep audits its item rows (each a labelled, focusable button).
fn scene_track_menu(s: &mut State) {
    let Some(t) = s.library.first().cloned() else {
        return;
    };
    let album = t.album.as_deref().map(|n| AlbumRef {
        key: t.album_key,
        name: n.to_string(),
        album: t.album_ref,
    });
    let ids: std::rc::Rc<[u32]> = s.library.iter().map(|x| x.id).collect();
    views::track_menu::open_track_menu(
        s,
        views::track_menu::TrackMenu {
            id: t.id,
            ids,
            start: 0,
            anchor: views::track_menu::MenuAnchor::At(200.0, 200.0),
            remote: t.remote_source.is_some(),
            artist: t.artist.as_deref().map(str::to_string),
            album,
        },
    );
}
/// The "Move to Applications" prompt for an app run from its disk image.
fn scene_move_dialog(s: &mut State) {
    s.move_offer = Some(MoveOffer {
        bundle: PathBuf::from("/Volumes/Soul Player/Soul Player.app"),
        place: app_location::Place::DiskImage {
            mount: PathBuf::from("/Volumes/Soul Player"),
        },
        error: None,
    });
}
/// The Intel build under Rosetta on Apple silicon: the switch prompt.
fn scene_rosetta_dialog(s: &mut State) {
    s.rosetta_offer = true;
}
/// Settings → Updates offering the switch to the Apple silicon build.
fn scene_settings_updates_native(s: &mut State) {
    scene_settings_updates(s);
    s.update.status = updater::UpdateStatus::Available(update::Found {
        version: env!("CARGO_PKG_VERSION").into(),
        notes: None,
        switch_to_native: true,
    });
}
/// Settings → About with the uninstall confirmation open.
fn scene_uninstall_dialog(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::About;
    s.uninstall_confirm = true;
}
/// The crash-report dialog shown after a crashed session.
fn scene_crash_dialog(s: &mut State) {
    s.crashed_last_session = true;
}
/// Both notification toasts at once (minimized-to-tray + an available update), so `--snap`
/// captures the bottom-right `views::toast` stack and the a11y sweep checks its controls.
fn scene_toasts(s: &mut State) {
    s.tray_hint_pending = true;
    s.update.supported = true;
    s.update.status = updater::UpdateStatus::Available(scene_update_found());
}
/// German settings scenes: the longest-label locale we ship, for catching text
/// overflow in `--snap`. `apply_locale` (not `set_locale_pref`) so the snapshot
/// never writes the user's persisted language.
/// Music Data with a skip report: the Sources card after a scan that passed over
/// files it could not import. A dedicated scene because the notice only ever
/// exists transiently (it is cleared by the next refresh), so there is otherwise
/// no way to snapshot the wording or catch it overflowing its card.
fn scene_settings_music_skips(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.skip_notice = Some((
        PathBuf::from("/music/Bootlegs"),
        vec![
            SkippedGroup {
                extension: "aac".into(),
                reason: soul_player_host::SkipReason::DecoderDisabled,
                count: 2,
            },
            SkippedGroup {
                extension: "wma".into(),
                reason: soul_player_host::SkipReason::UnsupportedFormat,
                count: 1,
            },
        ],
    ));
}

/// A few vanished tracks across two albums, for the Missing files scenes (a scene
/// host runs no scan, so the ghosts are seeded directly).
fn scene_missing_ghosts() -> Vec<soul_player_host::GhostView> {
    use soul_player_host::{GhostReason, GhostView};
    let g = |uid: u32,
             album_uid: u32,
             artist: &str,
             album: &str,
             title: &str,
             path: &str,
             since: u32| GhostView {
        root: PathBuf::from("/music"),
        source_uid: 0x00C0_FFEE_0000_0001_u64,
        uid,
        album_uid,
        title: title.to_string(),
        artist: artist.to_string(),
        album: album.to_string(),
        last_path: PathBuf::from(path),
        missing_since_s: since,
        reason: GhostReason::Missing,
    };
    vec![
        g(
            1,
            10,
            "Miles Davis",
            "Kind of Blue",
            "So What",
            "/music/Kind of Blue/01.flac",
            1_700_000_000,
        ),
        g(
            2,
            10,
            "Miles Davis",
            "Kind of Blue",
            "Freddie Freeloader",
            "/music/Kind of Blue/02.flac",
            1_700_000_000,
        ),
        g(
            3,
            20,
            "Nina Simone",
            "Pastel Blues",
            "Sinnerman",
            "/music/Pastel Blues/05.flac",
            1_710_000_000,
        ),
    ]
}

/// The Missing files review sub-view, listing two albums of vanished tracks with
/// their Locate / Forget controls.
fn scene_settings_missing_files(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.missing = missing::MissingFilesModel::from_ghosts(scene_missing_ghosts());
    s.settings_missing_open = true;
}

/// The Missing files sub-view with nothing missing: its empty state.
fn scene_settings_missing_files_empty(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.missing = missing::MissingFilesModel::default();
    s.settings_missing_open = true;
}

/// A playlist whose one entry points at a file no library resolves, so it renders
/// greyed as a missing entry.
fn scene_playlist_with_missing_entry(s: &mut State) {
    s.playlists = playlists::PlaylistStore::in_memory(vec![(
        "Haunted",
        vec![playlists::PlaylistEntry {
            locator: soul_player_host::TrackLocator::Local {
                path: "/music/gone/ghost.flac".to_string(),
            },
            snapshot: soul_player_host::TrackSnapshot {
                title: "Ghost Track".to_string(),
                artist: "The Departed".to_string(),
                album: "Vanished".to_string(),
                duration_secs: 212,
                track_no: None,
                disc_no: None,
            },
            mbid: None,
            track_ref: None,
            audio_key: None,
        }],
    )]);
    s.route = Route::Playlist;
    s.open_playlist = Some(s.playlists.list()[0].id);
}

fn scene_settings_music_de(s: &mut State) {
    apply_locale("de");
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
}
fn scene_settings_audio_de(s: &mut State) {
    apply_locale("de");
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
}
fn scene_settings_appearance_de(s: &mut State) {
    apply_locale("de");
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Appearance;
}
/// The theme editor in German, for checking the longer labels do not overflow.
fn scene_settings_theme_editor_de(s: &mut State) {
    apply_locale("de");
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Appearance;
    open_theme_editor_new(s, true);
}
/// The theme editor with the colour picker open on a token (foreground), so the
/// a11y sweep audits the saturation/value field, hue bar, hex entry, and the
/// live contrast rows, and `--snap` can show the picker.
fn scene_settings_theme_picker(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Appearance;
    open_theme_editor_new(s, true);
    theme_edit_token_start(s, 1); // foreground: has two critical contrast pairs
}
/// Appearance with the language dropdown open, for snapshotting the themed panel.
fn scene_settings_lang_open(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Appearance;
    s.open_dropdown = Some("lang-picker".to_string());
}
/// Same, forced to the light (Day) palette, for a theme-robustness snapshot.
fn scene_settings_lang_open_light(s: &mut State) {
    s.active_theme = "day".to_string();
    scene_settings_lang_open(s);
}
/// Same, in German: confirms the panel's localized "System" + native names.
fn scene_settings_lang_open_de(s: &mut State) {
    apply_locale("de");
    s.active_theme = "night".to_string();
    scene_settings_lang_open(s);
}
fn scene_albums(s: &mut State) {
    s.route = Route::Albums;
}
fn scene_artists(s: &mut State) {
    s.route = Route::Artists;
}
fn scene_genres(s: &mut State) {
    s.route = Route::Genres;
}
/// Seed a synthetic library for `--snap` grid/zoom validation: 20 distinct albums
/// across 8 artists and 6 genres, enough to fill and scroll the grid. Covers
/// resolve to the music-note placeholder (no real files in a headless snapshot).
fn seed_demo_library(s: &mut State) {
    const ARTISTS: &[&str] = &[
        "Aurora Fields",
        "Beacon",
        "Cobalt Trio",
        "Dust & Echo",
        "Elian Vos",
        "Fenwick",
        "Glass Harbor",
        "Halcyon",
    ];
    const GENRES: &[&str] = &[
        "Ambient",
        "Classical",
        "Electronic",
        "Folk",
        "Jazz",
        "Hip-Hop",
    ];
    const TITLES: &[&str] = &["Nightfall", "Open Skies", "Reverie", "Lantern", "Meridian"];
    let mut lib = Vec::new();
    let mut id = 1u32;
    for a in 0..20u32 {
        let artist = ARTISTS[a as usize % ARTISTS.len()];
        let genre = GENRES[a as usize % GENRES.len()];
        let album = format!("{} {:02}", TITLES[a as usize % TITLES.len()], a + 1);
        for t in 1..=4u32 {
            lib.push(soul_player_host::TrackView {
                id,
                title: Some(format!("Track {t}")),
                artist: Some(artist.into()),
                album: Some(album.as_str().into()),
                genre: Some(genre.into()),
                duration_secs: f64::from(120 + id % 180),
                remote_source: None,
                original_date: 0,
                release_date: 0,
                loudness: None,
                format: None,
                album_key: a + 1,
                ..Default::default()
            });
            id += 1;
        }
    }
    s.library = lib;
}
/// The Albums grid, seeded + at 100 % zoom (for `--snap` size/zoom validation).
fn scene_grid(s: &mut State) {
    seed_demo_library(s);
    s.route = Route::Albums;
}
/// Like [`seed_demo_library`] but with album titles of deliberately mixed length,
/// some one word, some long enough to wrap to two lines, to eyeball the grid
/// caption layout (a short title keeps its artist tucked right beneath it; long
/// titles wrap and every tile stays the same height).
fn seed_demo_library_mixed(s: &mut State) {
    const ARTISTS: &[&str] = &[
        "Aurora Fields",
        "Beacon",
        "Cobalt Trio",
        "Dust & Echo",
        "Elian Vos",
        "Fenwick",
        "Glass Harbor",
        "Halcyon",
    ];
    const ALBUMS: &[&str] = &[
        "Dusk",
        "An Evening with the Chamber Orchestra",
        "Reverie",
        "Songs for a Long and Quiet Winter",
        "Lantern",
        "Open Skies",
        "The Cartography of Forgotten Coastlines",
        "Ivy",
        "Meridian",
        "A Postcard from the Edge of the Known Map",
        "Nocturne",
        "Hymns for Early Risers and Restless Night Owls",
        "Tidewater",
        "Field Recordings from an Abandoned Greenhouse",
        "Ember",
        "Halcyon Days",
    ];
    let mut lib = Vec::new();
    let mut id = 1u32;
    for (a, album) in ALBUMS.iter().enumerate() {
        let artist = ARTISTS[a % ARTISTS.len()];
        for t in 1..=4u32 {
            lib.push(soul_player_host::TrackView {
                id,
                title: Some(format!("Track {t}")),
                artist: Some(artist.into()),
                album: Some((*album).into()),
                genre: Some("Ambient".into()),
                duration_secs: 180.0,
                album_key: (a as u32) + 1,
                ..Default::default()
            });
            id += 1;
        }
    }
    s.library = lib;
}
/// The Albums grid with mixed-length titles, for eyeballing the caption layout.
/// `--snap` only.
fn scene_albums_mixed(s: &mut State) {
    seed_demo_library_mixed(s);
    s.route = Route::Albums;
}
/// Albums with the genre Filters panel OPEN over a library spanning MANY genres, so
/// `--snap` (and `genre_filter_chips_wrap_and_stay_visible_on_desktop_and_mobile`) can
/// validate the chip row's wrap + padding + width at desktop and mobile widths.
fn scene_albums_filters(s: &mut State) {
    const MANY_GENRES: &[&str] = &[
        "Ambient",
        "Classical",
        "Electronic",
        "Folk",
        "Jazz",
        "Hip-Hop",
        "Rock",
        "Pop",
        "Metal",
        "Blues",
        "Country",
        "Reggae",
        "Soul",
        "Funk",
        "Disco",
        "Techno",
        "House",
        "Drum & Bass",
        "Experimental",
        "Post-Rock",
        "Shoegaze",
        "Synthwave",
        "Trip-Hop",
        "Downtempo",
    ];
    let mut lib = Vec::new();
    let mut id = 1u32;
    for (a, genre) in MANY_GENRES.iter().enumerate() {
        for t in 1..=2u32 {
            lib.push(soul_player_host::TrackView {
                id,
                title: Some(format!("Track {t}")),
                artist: Some(format!("Artist {:02}", a + 1).into()),
                album: Some(format!("Album {:02}", a + 1).into()),
                genre: Some((*genre).into()),
                duration_secs: 180.0,
                album_key: (a as u32) + 1,
                ..Default::default()
            });
            id += 1;
        }
    }
    s.library = lib;
    s.route = Route::Albums;
    s.albums_filters_open = true;
    s.mobile_show_content = true; // show the Albums content (not the menu) on mobile
}
/// The seeded Albums grid with playback running: a track part-way through, a
/// populated Up Next, and the transport lit. The app at rest shows an empty
/// queue and "Nothing playing", which is the one state nobody uses it in, so
/// this is what the README screenshot captures.
fn scene_grid_playing(s: &mut State) {
    scene_grid(s);
    scene_queue(s);
    // Short enough that the sidebar list ends on a whole row instead of a
    // half-cut one: a screenshot should not look like it was taken mid-scroll.
    s.context_ids.truncate(3);
    s.position_secs = 71.0;
    s.duration_secs = 214.0;
}
fn scene_grid_z150(s: &mut State) {
    scene_grid(s);
    s.ui_zoom = 1.5;
}
fn scene_grid_z200(s: &mut State) {
    scene_grid(s);
    s.ui_zoom = 2.0;
}
/// Albums at 150 %/200 % zoom over the *loaded* library (no seed): pair with
/// `SOUL_PLAYER_FOLDER=<dir>` to snapshot real covers under zoom.
fn scene_albums_z150(s: &mut State) {
    s.route = Route::Albums;
    s.ui_zoom = 1.5;
}
fn scene_albums_z200(s: &mut State) {
    s.route = Route::Albums;
    s.ui_zoom = 2.0;
}
/// Seeded Artists browse (circular cards), for `--snap` validation.
fn scene_demo_artists(s: &mut State) {
    seed_demo_library(s);
    s.route = Route::Artists;
}
/// Seeded Artist detail (circular hero + Top Songs + Discography), the first
/// seeded artist has three albums, so the Discography grid is populated.
fn scene_demo_artist(s: &mut State) {
    seed_demo_library(s);
    s.route = Route::Artist;
    s.open_artist = s
        .library
        .first()
        .and_then(|t| t.artist.as_deref().map(str::to_string));
}
/// Same, at 150 % zoom, checks the content-pane zoom on a non-grid detail page.
fn scene_demo_artist_z150(s: &mut State) {
    scene_demo_artist(s);
    s.ui_zoom = 1.5;
}
/// Seeded Genre detail (icon-tile hero + track list), for `--snap` validation.
fn scene_demo_genre(s: &mut State) {
    seed_demo_library(s);
    s.route = Route::Genre;
    s.open_genre = s
        .library
        .first()
        .and_then(|t| t.genre.as_deref().map(str::to_string));
}
/// Seeded Artist detail with the Discography in LIST mode (the row view), so
/// `--snap` can validate the grid/list toggle's compact-row layout, the lit
/// list icon and each album as a cover thumb + "{n} tracks · {duration}".
fn scene_demo_artist_list(s: &mut State) {
    scene_demo_artist(s);
    s.discography_list = true;
}
/// Seeded Genre detail with an active in-page search ("lantern" matches only the
/// "Lantern 19" album's tracks within the Ambient genre), so `--snap` can
/// validate the filter narrowing the list while the header counts stay unfiltered.
fn scene_demo_genre_search(s: &mut State) {
    scene_demo_genre(s);
    s.genre_search = rune::TextEdit::new("lantern");
}
// Mobile (narrow-window, content-pane-showing) variants of the detail pages and
// Settings, so `--snap --size 420x820` renders the responsive content pane rather
// than the menu. Pair each with a narrow `--size`.
fn scene_m_genre(s: &mut State) {
    scene_demo_genre(s);
    s.mobile_show_content = true;
}
fn scene_m_artist(s: &mut State) {
    scene_demo_artist(s);
    s.mobile_show_content = true;
}
fn scene_m_settings(s: &mut State) {
    scene_settings(s);
    s.mobile_show_content = true;
}
fn scene_m_settings_audio(s: &mut State) {
    scene_settings_audio(s);
    s.mobile_show_content = true;
}
fn scene_m_settings_data(s: &mut State) {
    scene_settings_music(s);
    s.mobile_show_content = true;
}
fn scene_m_settings_eq(s: &mut State) {
    scene_settings_audio_eq(s);
    s.mobile_show_content = true;
}
fn scene_m_playlist(s: &mut State) {
    scene_playlist_detail(s);
    s.mobile_show_content = true;
}
/// Mobile content with a scan running AND an enabled remote source, so `--snap`
/// shows the title bar carrying the back + title alongside the trailing scan and
/// cloud (remote-health) widgets at a narrow width.
fn scene_m_scan(s: &mut State) {
    scene_demo_genre(s);
    s.mobile_show_content = true;
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 1024,
        total: 1210,
    });
    s.sources.push(SourceStatus {
        path: std::path::PathBuf::from("http://cloud.test"),
        enabled: true,
        available: true,
        track_count: 7,
        kind: SourceKind::Remote {
            url: "http://cloud.test".to_string(),
        },
        remote: Some(soul_player_host::RemoteHealth {
            online: true,
            latency_ms: Some(42),
            server_version: Some("0.9.0".to_string()),
            index_version: Some(3),
            last_checked_unix: None,
        }),
        index_skew: None,
    });
}
fn scene_artist_detail(s: &mut State) {
    s.route = Route::Artist;
    s.open_artist = s
        .library
        .first()
        .and_then(|t| t.artist.as_deref().map(str::to_string));
    s.now_playing_id = s.library.first().map(|t| t.id);
    s.playing = true;
}
fn scene_album_detail(s: &mut State) {
    s.route = Route::Album;
    s.open_album = s.library.first().and_then(|t| {
        t.album.as_deref().map(|n| AlbumRef {
            key: t.album_key,
            name: n.to_string(),
            album: t.album_ref,
        })
    });
    s.now_playing_id = s.library.first().map(|t| t.id);
    s.playing = true;
}
/// Headless `--scene` helper: schedule one album scan's texture through the media cache and block
/// (pumping the decode pool via `settle`) until it lands, so `--snap` captures real pixels instead
/// of the decoding placeholder. A scene runs in `into_parts` BEFORE `runtime_for` calls
/// `setup_art`, so the cache has no `AppHandle` to pump the pool and must drive `settle` itself; a
/// later `setup_art` only swaps the `ImageCache`, and the already-decoded `Image` handles survive.
/// The cache must already be `wire`d by the caller.
fn warm_scan_for_scene(
    s: &State,
    album: AlbumUidRef,
    item: &scans::ScanItem,
    want: media::DisplaySize,
) {
    let host = s.host.clone();
    let _ = s.media.scan_image(item, album, &host, None, want);
    s.media.settle();
    if let Some(img) = s.media.scan_image(item, album, &host, None, want).full {
        let _ = img.wait(); // headless: block until decoded so --snap sees pixels
    }
}

/// The album detail page of the first loaded album that has image scans, with its
/// thumbnail grid pre-warmed so `--snap` captures real textures (not placeholders). A headless
/// scene has no `app_handle`, so the decodes run on the pool and `warm_scan_for_scene` blocks on
/// `settle` + `Image::wait` until each thumb is ready. Pair with
/// `SOUL_PLAYER_FOLDER=<an album dir with side images>`.
fn scene_album_scans(s: &mut State) {
    s.route = Route::Album;
    // The RICHEST album by scan count (the one whose side-file listing has the most image
    // scans): the fullest gallery best showcases the grid. With the demo library's single
    // scans-bearing album this is that album; against a real multi-album library it picks the
    // album with the biggest booklet (e.g. a multi-disc OST), not merely the first one found.
    let mut best: Option<(AlbumUidRef, usize)> = None;
    let mut seen = std::collections::HashSet::new();
    for a in s.library.iter().filter_map(|t| t.album_ref) {
        if !seen.insert((a.source_uid, a.album_uid)) {
            continue;
        }
        if let Some(m) = s.scan_model(&a) {
            let n = m.items.len();
            if best.is_none_or(|(_, bn)| n > bn) {
                best = Some((a, n));
            }
        }
    }
    let album = best.map(|(a, _)| a);
    if let Some(a) = album {
        let name = s
            .library
            .iter()
            .find(|t| t.album_ref == Some(a))
            .and_then(|t| t.album.clone())
            .map_or_else(|| "Album".to_string(), |n| n.to_string());
        s.open_album = Some(AlbumRef {
            key: 0,
            name,
            album: Some(a),
        });
        if let Some(model) = s.scan_model(&a) {
            // Wire the media cache BEFORE prewarming: a `--scene` runs in `into_parts` BEFORE
            // `runtime_for` calls `setup_art`, so without this the cache is unwired and `finish`
            // drops every decode, leaving the snapshot on muted placeholders. A no-op waker is
            // enough headless; the later `setup_art` re-wire only swaps the `ImageCache`, and the
            // already-decoded `Image` handles survive it.
            s.media.wire(std::sync::Arc::new(|| {}));
            // Seed the render-only grid's pane width to the snapshot `--size` (1100), so the
            // first laid-out frame already sizes the cells for the captured width; the second
            // frame's measured content width then confirms it.
            s.content_pane_w_px.set(1100.0);
            for it in &model.items {
                warm_scan_for_scene(
                    s,
                    a,
                    it,
                    media::DisplaySize {
                        px: 176.0,
                        scale: 2.0,
                    },
                );
            }
        }
    }
}
/// The album Scans gallery with the fullscreen viewer open on the first scan, its full-size
/// texture decoded headless (via `Image::wait`) so `--snap` captures the real image and not a
/// placeholder.
fn scene_album_scans_viewer(s: &mut State) {
    scene_album_scans(s); // open the album, wire the cache, warm the thumbs
    if let Some(a) = s.open_album.as_ref().and_then(|x| x.album) {
        open_scans_viewer(s, a, 0);
        if let Some(model) = s.scan_model(&a)
            && let Some(item) = model.items.first()
        {
            warm_scan_for_scene(
                s,
                a,
                item,
                media::DisplaySize {
                    px: 2048.0,
                    scale: 2.0,
                },
            );
        }
    }
}
/// The fullscreen viewer stepped one page on (the keyboard's Right / the Next button): the same
/// viewer as [`scene_album_scans_viewer`] but on the SECOND scan, its full-size texture decoded
/// headless so `--snap` shows the stepped page (caption `2 / N`, Previous now enabled).
fn scene_album_scans_viewer_next(s: &mut State) {
    scene_album_scans_viewer(s); // open the viewer on the first scan, cache wired + warmed
    if let Some(a) = s.scans_viewer.map(|v| v.album) {
        if let Some(vv) = s.scans_viewer.as_mut() {
            vv.cur = 1; // the step a Right key / Next press lands on
        }
        if let Some(model) = s.scan_model(&a)
            && let Some(item) = model.items.get(1)
        {
            warm_scan_for_scene(
                s,
                a,
                item,
                media::DisplaySize {
                    px: 2048.0,
                    scale: 2.0,
                },
            );
        }
    }
}
fn scene_search(s: &mut State) {
    s.library_search = rune::TextEdit::new("aria");
}
fn scene_no_match(s: &mut State) {
    s.library_search = rune::TextEdit::new("zzz-no-such-track");
}
fn scene_collapsed(s: &mut State) {
    s.sidebar_collapsed = true;
}
/// The mobile content view (narrow window + a nav tap taken): the track list
/// full-width under the back bar. Pair with `--size 460x720` to see it; the
/// bare narrow window (no scene) shows the mobile menu.
fn scene_mobile_content(s: &mut State) {
    s.route = Route::Library;
    s.mobile_show_content = true;
}
/// Seed a populated banded queue from the loaded library so `--snap` can capture
/// the "Up Next" sidebar (which is empty until playback otherwise).
fn scene_queue(s: &mut State) {
    let ids: Vec<u32> = s.library.iter().take(9).map(|t| t.id).collect();
    if let Some(&first) = ids.first() {
        s.now_playing_id = Some(first);
        s.playing = true;
        s.up_next = ids.iter().skip(1).take(2).copied().collect();
        s.context_ids = ids.iter().skip(3).copied().collect();
        s.context_pos = 0;
        s.context_len = s.library.len() as u32;
    }
}

/// Now-playing with a signal path (DSD64 decoded to 44.1 kHz, resampled to a
/// 48 kHz device, ReplayGain on) so `--snap` can capture the collapsed
/// signal-path line under the artist.
fn scene_signal_path(s: &mut State) {
    scene_queue(s);
    s.replaygain_mode = ReplayGainMode::Track;
    s.signal_path = Some(SignalPath {
        source: SourceFormat::Dsd { rate_hz: 2_822_400 },
        codec: SourceCodec::Dsd,
        decoded_rate: 44_100,
        decoded_bits: 24,
        channels: 2,
        replay_gain_db: 2.3,
        device_rate: 48_000,
        resampling: true,
        output_bits: 24,
        exclusive: false,
        loudness: Some(TrackLoudness {
            integrated_lufs: -14.2,
            lra: 9.5,
            true_peak_dbtp: -0.8,
            plr: 13.4,
            dr: 12.0,
        }),
    });
}

/// Same, with the expanded stage-by-stage signal-path panel open.
fn scene_signal_path_open(s: &mut State) {
    scene_signal_path(s);
    s.signal_path_open = true;
}

/// The managed-library organize modal mid-flow, on the Music Data tab, with a
/// small real `Confirm` plan so `--snap` captures the scrim + card + the
/// audio/side-file and copy/skip counts, the folder-inferred disc warning, the
/// side-files-left list and the Confirm/Cancel buttons. Pair with `--size 1100x860`.
fn scene_organize_confirm(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    let dest = PathBuf::from("/Users/you/Music/Managed");
    // `LeftInPlace` is core-constructed only, so the left list is set on the
    // summary directly.
    let mut phase = OrganizePhase::confirm(
        organize::OrganizePlan {
            dest_root: dest.clone(),
            entries: vec![
                organize::PlanEntry::new(
                    PathBuf::from("Daft Punk - One More Time.flac"),
                    dest.join("Daft Punk/Discovery/01 - One More Time.flac"),
                    organize::Action::Copy,
                    organize::EntryKind::Audio,
                ),
                organize::PlanEntry::new(
                    PathBuf::from("Daft Punk - Aerodynamic.flac"),
                    dest.join("Daft Punk/Discovery/02 - Aerodynamic.flac"),
                    organize::Action::Copy,
                    organize::EntryKind::Audio,
                ),
                organize::PlanEntry::new(
                    PathBuf::from("already-there.flac"),
                    dest.join("Daft Punk/Discovery/01 - One More Time.flac"),
                    organize::Action::SkipDuplicate,
                    organize::EntryKind::Audio,
                ),
                organize::PlanEntry::new(
                    PathBuf::from("Discovery/Discovery.log"),
                    dest.join("Daft Punk/Discovery/Discovery.log"),
                    organize::Action::Copy,
                    organize::EntryKind::SideFile,
                ),
            ],
            folder_inferred_discs: vec![PathBuf::from("Alive 2007")],
            ..Default::default()
        },
        "artist-album",
    );
    if let OrganizePhase::Confirm { summary, .. } = &mut phase {
        summary.left = vec![organize_job::LeftAlbum {
            folder: "Downloads".to_string(),
            reason: organize::SideFilesLeft::AtSourceRoot,
            files: 2,
            names: vec!["cover.jpg".to_string(), "notes.txt".to_string()],
        }];
    }
    s.organize = Some(phase);
}

/// Two user playlists (one populated, one empty) built entirely in memory, so
/// the Playlists list + detail pages and the add-to-playlist overlay render
/// their rows and controls without touching the user's on-disk store. Returns
/// the populated playlist's id. Entries use synthetic local locators (the
/// snapshot/scene host has no scanned library; rows render regardless).
fn a11y_seed_playlists(s: &mut State) -> playlists::PlaylistId {
    let entry = |title: &str, path: &str| playlists::PlaylistEntry {
        locator: soul_player_host::TrackLocator::Local {
            path: path.to_string(),
        },
        snapshot: soul_player_host::TrackSnapshot {
            title: title.to_string(),
            artist: "Test Artist".to_string(),
            album: "Test Album".to_string(),
            duration_secs: 212,
            track_no: None,
            disc_no: None,
        },
        mbid: None,
        track_ref: None,
        audio_key: None,
    };
    s.playlists = playlists::PlaylistStore::in_memory(vec![
        (
            "Evening Mix",
            vec![
                entry("Aria", "/music/aria.flac"),
                entry("Bolero", "/music/bolero.flac"),
            ],
        ),
        ("Empty Set", Vec::new()),
    ]);
    s.playlists.list()[0].id
}

/// The Playlists list page, with one populated and one empty playlist.
fn scene_playlists(s: &mut State) {
    a11y_seed_playlists(s);
    s.route = Route::Playlists;
}
/// The New-playlist dialog open over the Playlists page, for `--snap` + the a11y
/// sweep of its field and buttons.
fn scene_new_playlist(s: &mut State) {
    a11y_seed_playlists(s);
    s.route = Route::Playlists;
    s.playlists_adding = true;
}

/// A playlist's detail page: hero, track rows, reorder grips, and the
/// cover/rename/delete controls.
fn scene_playlist_detail(s: &mut State) {
    let pid = a11y_seed_playlists(s);
    s.route = Route::Playlist;
    s.open_playlist = Some(pid);
}

/// The add-to-playlist overlay (pick rows + the new-playlist field) over the
/// now-playing track.
fn scene_add_to_playlist_open(s: &mut State) {
    a11y_seed_playlists(s);
    open_add_to_playlist(s, 1);
}

/// The "Edit Artwork" CROP dialogue over an album detail page: pan/zoom a real
/// gradient image behind the fixed SQUARE frame (an album → square; an artist
/// would be a circle), so `--snap` captures the frame + image + zoom buttons +
/// footer and the a11y sweep covers its buttons. Writes a real, decodable
/// landscape PNG to a temp file (the cropper decodes + renders it; wider than
/// tall so the square frame leaves horizontal pan room).
fn scene_artwork_crop(s: &mut State) {
    use views::detail_page::{ArtworkCrop, ArtworkTarget};
    let open = s
        .library
        .iter()
        .find_map(|t| {
            t.album
                .as_deref()
                .filter(|a| !a.is_empty())
                .map(|n| AlbumRef {
                    key: t.album_key,
                    name: n.to_string(),
                    album: t.album_ref,
                })
        })
        .unwrap_or_else(|| AlbumRef {
            key: 0,
            name: "Album".to_string(),
            album: None,
        });
    let album = views::albums::resolve_album(&s.grouped_albums(), &open).map_or_else(
        || covers::AlbumIdentity::new(soul_player_host::unlocated_album_identity_key(&open.name)),
        |a| a.identity.clone(),
    );
    s.route = Route::Album;
    s.open_album = Some(open);
    let (w, h) = (480u32, 320u32);
    let mut img = image::RgbImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, 160]);
    }
    let path = std::env::temp_dir().join(format!(
        "soul_rune_scene_artwork_crop_{}.png",
        std::process::id()
    ));
    let _ = img.save(&path);
    let scale = views::artwork_crop::FRAME / (w.min(h) as f32);
    s.artwork_crop = Some(ArtworkCrop {
        target: ArtworkTarget::Album(album),
        source: path,
        src_w: w,
        src_h: h,
        scale,
        offset: (0.0, 0.0),
    });
}

/// The "Edit Artwork" MANAGE dialogue (the pencil's select step: Change/Cancel,
/// no cover set so no Delete) for the a11y sweep + snapshots.
fn scene_artwork_edit(s: &mut State) {
    use views::detail_page::ArtworkTarget;
    let open = s
        .library
        .iter()
        .find_map(|t| {
            t.album
                .as_deref()
                .filter(|a| !a.is_empty())
                .map(|n| AlbumRef {
                    key: t.album_key,
                    name: n.to_string(),
                    album: t.album_ref,
                })
        })
        .unwrap_or_else(|| AlbumRef {
            key: 0,
            name: "Album".to_string(),
            album: None,
        });
    let album = views::albums::resolve_album(&s.grouped_albums(), &open).map_or_else(
        || covers::AlbumIdentity::new(soul_player_host::unlocated_album_identity_key(&open.name)),
        |a| a.identity.clone(),
    );
    s.route = Route::Album;
    s.open_album = Some(open);
    s.artwork_edit = Some(ArtworkTarget::Album(album));
}

/// The title-bar remote-health popover, over a seeded online remote server, so
/// the indicator renders and the popover opens.
fn scene_remote_health_open(s: &mut State) {
    s.sources.push(soul_player_host::SourceStatus {
        path: PathBuf::from("http://library.test"),
        enabled: true,
        available: true,
        track_count: 128,
        kind: soul_player_host::SourceKind::Remote {
            url: "http://library.test".to_string(),
        },
        remote: Some(soul_player_host::RemoteHealth {
            online: true,
            latency_ms: Some(24),
            server_version: Some("0.3.0".to_string()),
            index_version: Some(7),
            last_checked_unix: Some(1_700_000_000),
        }),
        index_skew: None,
    });
    s.remote_health_open = true;
}

fn main() -> anyhow::Result<()> {
    // `--uninstall`: remove the app and everything it stored, then exit,
    // before logging starts, so it doesn't recreate what it removes.
    if std::env::args().skip(1).any(|a| a == "--uninstall") {
        std::process::exit(uninstall::cli());
    }
    // `--version` answers and exits before anything opens a window. It used to
    // fall through to the event loop and panic with "neither WAYLAND_DISPLAY
    // nor WAYLAND_SOCKET nor DISPLAY is set" on any headless machine, which is
    // every packaging check and every CI box: the one place a version flag is
    // actually useful.
    if std::env::args()
        .skip(1)
        .any(|a| a == "--version" || a == "-V")
    {
        println!("soul-player {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // Start file logging before anything else, so startup, every subsystem, and
    // any panic are recorded. The guard must outlive the process, binding it to
    // a named local keeps the non-blocking writer thread alive until `main` ends.
    let _log_guard = logging::init();
    let os = os_info::get();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        pid = std::process::id(),
        os = %os,
        arch = std::env::consts::ARCH,
        cpus = std::thread::available_parallelism().map_or(0, |n| n.get()),
        exe = %std::env::current_exe().map_or_default(|p| p.display().to_string()),
        rosetta = update::under_rosetta(),
        "Soul Player starting",
    );
    // Whether the previous session ended without a clean exit (and mark this one
    // running). Handed to `State` below so the UI can offer to report the crash.
    let crashed_last_session = logging::begin_session();
    if crashed_last_session {
        tracing::warn!("previous session did not exit cleanly");
    }
    // Register our AppUserModelID so Windows will render/attribute our toasts
    // (unpackaged apps need a known AUMID). No-op off Windows.
    notify::register_identity();

    // Single-instance (release builds only, dev can run several for comparison):
    // a second launch focuses the running window (and forwards its links to
    // `on_open_url`) instead of opening a duplicate that would fight over the
    // audio device. Returns false when another instance handled this launch →
    // exit without opening a window. macOS/other platforms: always true.
    if !cfg!(debug_assertions) && !rune::single_instance("co.soulaudio.soulplayer") {
        return Ok(());
    }

    // macOS: running from a disk image, Downloads or a translocated copy. Offer
    // to move into Applications (the window's first prompt), or do it right
    // away when `SOUL_PLAYER_MOVE_TO_APPLICATIONS` asks (the release e2e).
    let move_offer = app_location::current().and_then(|(bundle, place)| {
        if place != app_location::Place::Installed {
            tracing::info!(bundle = %bundle.display(), ?place, "running outside Applications");
        }
        let kept = config::load_move_prompt_kept();
        app_location::should_offer(&bundle, &place, kept.as_deref()).then_some(MoveOffer {
            bundle,
            place,
            error: None,
        })
    });
    if let Some(offer) = &move_offer
        && app_location::move_unattended()
    {
        match app_location::move_to_applications(&offer.bundle, &offer.place) {
            Ok(_) => {
                logging::end_session();
                app_location::finish_move();
                return Ok(());
            }
            Err(e) => tracing::error!("moving to Applications failed: {e}"),
        }
    }

    let host = PlayerHandle::new();
    // Inject the durable scan-state persister (v9): every rescan now writes each
    // root's identity through this seam BEFORE publishing its bake, and the app's
    // startup load / exit flush go through the same per-root `scan/` layout. Falls
    // back to the host's no-op persister if the OS config dir cannot be resolved.
    let host = match config::FileScanState::new() {
        Some(fss) => host.with_persister(std::sync::Arc::new(fss)),
        None => host,
    };
    // Restore the persisted output-device choice BEFORE any autoload/open spawns
    // the actor, so the first playback session already targets the chosen device
    // (empty / absent config = system default).
    host.set_output_device(config::load_output_device());
    // Restore the persisted exclusive-output choice the same way, so the first
    // session opens exclusive (bit-perfect) if the user asked for it, falling back
    // to shared if the device refuses, which the signal path then shows.
    host.set_exclusive(config::load_output_exclusive());
    host.set_exclusive_strict(config::load_output_exclusive_strict());
    // Restore the persisted ReplayGain choice before any spawn, so the first
    // playback session is already normalized (the host banks it and tells the
    // actor on spawn).
    let (rg_mode, rg_preamp) = config::load_replaygain();
    host.set_replay_gain(rg_mode, rg_preamp);
    // Restore the persisted DSP chain before any spawn too, so the first stream
    // opens with the user's units already applied.
    host.set_dsp_chain(config::load_dsp_chain());
    // Seed the host's live loudness map from the audio-key cache (`loudness.v2.tsv`)
    // BEFORE the startup scan, so the first bake + the library DR/LUFS column carry
    // prior-session loudness keyed by content (surviving a move/retag).
    host.seed_loudness_v2(config::load_loudness_v2());
    // Seed the backend's path-keyed hybrid-ReplayGain cache from the legacy file (stale
    // entries already dropped on load) BEFORE any spawn, so a not-yet-migrated untagged
    // track is normalized this session with no re-scan. (The legacy file is migrated into
    // the v2 cache after the first scan; see `reconcile_loudness`.)
    host.seed_loudness(config::load_loudness_cache());
    // Seed the per-root scan state (durable identity + disposable metadata) from the
    // persisted `scan/` layout BEFORE restoring the sources, so the startup scan is a
    // warm diff (only new/changed files re-read) instead of a cold full read. A
    // missing / corrupt identity is absent (that root cold-scans); a mismatched
    // metadata version loads as empty (a re-read), never taking the identity with it.
    host.seed_caches(config::load_scan_state());
    // Restore the indexing-speed choice BEFORE the startup scan so it uses the
    // user's mode (default Automatic → adapts to CPU load).
    host.set_indexing_mode(IndexingMode::from_config(&config::load_indexing_mode()));
    // Restore the background-loudness-analysis mode too, so the startup scan's Tier-2 sweep
    // honours it (Off = no sweep) from the first spawned actor.
    host.set_loudness_analysis_mode(LoudnessAnalysisMode::from_config(
        &config::load_loudness_analysis(),
    ));
    // The dev/e2e harness loads a single folder from the env; otherwise restore
    // the persisted watched-folder set so Sources survive a restart.
    //
    // `needs_startup_scan`: a restored real library is scanned OFF the main thread
    // once the window is up (see the `on_ready`/first-frame kickoff below), so a
    // cold or large library never blocks the first paint (#102). The env/e2e path
    // stays synchronous, its testdata is tiny and the harness expects it loaded.
    let mut needs_startup_scan = false;
    if std::env::var_os("SOUL_PLAYER_FOLDER").is_some() {
        host.autoload_from_env()?;
        // e2e harness only (never set in normal use): start playing the loaded folder
        // from track 0, so OS-integration tests (Now Playing, media keys) can drive a
        // real playing app without UI clicks.
        if std::env::var_os("SOUL_PLAYER_AUTOPLAY").is_some() {
            let ids: Vec<u32> = host.views().iter().map(|t| t.id).collect();
            tracing::info!(
                tracks = ids.len(),
                "SOUL_PLAYER_AUTOPLAY: playing the loaded folder"
            );
            host.send(soul_player_host::Command::PlayContext { ids, start: 0 });
        }
    } else if std::env::var_os("SOUL_PLAYER_DEMO").is_some() {
        // Dev-only visual check: skip restoring real sources (and the scan that
        // would overwrite the seeded demo library in the init hook below).
        tracing::info!("SOUL_PLAYER_DEMO: skipping source restore, using the demo library");
    } else {
        let saved = config::load_sources_with_enabled();
        if !saved.is_empty() {
            tracing::info!(
                count = saved.len(),
                "restoring saved sources (scan deferred)"
            );
            // Set the configured set now (cheap) so the window opens on the Sources
            // list immediately; the scan itself is deferred to a background worker.
            host.configure_sources(&saved);
            needs_startup_scan = true;
        }
    }

    let init_host = host.clone();
    let spec = AppSpec::<State> {
        setup: Some(setup_art),
        on_key: Some(handle_key),
        // Drives the live EQ spectrum analyzer while the Audio tab is open + playing.
        poll: Some(spectrum_poll),
        // Smallest the user can resize to. 320 is the width of the smallest mainstream
        // phone (the old iPhone SE), so the mobile single-pane layout is exercised down
        // to the narrowest target it will ship to; the height is tall enough that the
        // left sidebar always shows its nav menu, a bit of the (scrolling) queue, the
        // now-playing panel, and the WHOLE footer, rather than the default 420x400
        // clipping the lower sections.
        min_size: Some((320.0, 600.0)),
        scenes: &[
            ("settings", scene_settings),
            ("home", scene_home),
            ("maximized", scene_maximized),
            ("settings-music", scene_settings_music),
            ("settings-keyboard", scene_settings_keyboard),
            ("settings-audio", scene_settings_audio),
            ("settings-audio-eq", scene_settings_audio_eq),
            ("settings-audio-eq-off", scene_settings_audio_eq_off),
            ("settings-about", scene_settings_about),
            ("settings-updates", scene_settings_updates),
            (
                "settings-updates-available",
                scene_settings_updates_available,
            ),
            (
                "settings-updates-downloading",
                scene_settings_updates_downloading,
            ),
            ("settings-updates-ready", scene_settings_updates_ready),
            ("settings-updates-failed", scene_settings_updates_failed),
            ("settings-updates-off", scene_settings_updates_off),
            ("settings-appearance", scene_settings_appearance),
            ("settings-theme-editor", scene_settings_theme_editor),
            ("settings-theme-picker", scene_settings_theme_picker),
            ("settings-theme-editor-de", scene_settings_theme_editor_de),
            ("add-source-open", scene_add_source_open),
            ("track-menu", scene_track_menu),
            ("crash-dialog", scene_crash_dialog),
            ("toasts", scene_toasts),
            ("move-dialog", scene_move_dialog),
            ("rosetta-dialog", scene_rosetta_dialog),
            ("uninstall-dialog", scene_uninstall_dialog),
            ("settings-updates-native", scene_settings_updates_native),
            ("settings-music-skips", scene_settings_music_skips),
            ("settings-missing-files", scene_settings_missing_files),
            (
                "settings-missing-files-empty",
                scene_settings_missing_files_empty,
            ),
            (
                "playlist-with-missing-entry",
                scene_playlist_with_missing_entry,
            ),
            ("settings-music-de", scene_settings_music_de),
            ("settings-audio-de", scene_settings_audio_de),
            ("settings-appearance-de", scene_settings_appearance_de),
            ("settings-lang-open", scene_settings_lang_open),
            ("settings-lang-open-light", scene_settings_lang_open_light),
            ("settings-lang-open-de", scene_settings_lang_open_de),
            ("albums", scene_albums),
            ("albums-mixed", scene_albums_mixed),
            ("album-detail", scene_album_detail),
            ("album-scans", scene_album_scans),
            ("album-scans-viewer", scene_album_scans_viewer),
            ("album-scans-viewer-next", scene_album_scans_viewer_next),
            ("artists", scene_artists),
            ("artist-detail", scene_artist_detail),
            ("genres", scene_genres),
            ("grid", scene_grid),
            ("albums-filters", scene_albums_filters),
            ("grid-playing", scene_grid_playing),
            ("grid-z150", scene_grid_z150),
            ("grid-z200", scene_grid_z200),
            ("albums-z150", scene_albums_z150),
            ("albums-z200", scene_albums_z200),
            ("demo-artists", scene_demo_artists),
            ("demo-artist", scene_demo_artist),
            ("demo-artist-z150", scene_demo_artist_z150),
            ("demo-artist-list", scene_demo_artist_list),
            ("demo-genre", scene_demo_genre),
            ("demo-genre-search", scene_demo_genre_search),
            ("search", scene_search),
            ("no-match", scene_no_match),
            ("collapsed", scene_collapsed),
            ("mobile-content", scene_mobile_content),
            ("m-genre", scene_m_genre),
            ("m-artist", scene_m_artist),
            ("m-settings", scene_m_settings),
            ("m-settings-audio", scene_m_settings_audio),
            ("m-settings-data", scene_m_settings_data),
            ("m-settings-eq", scene_m_settings_eq),
            ("m-playlist", scene_m_playlist),
            ("m-scan", scene_m_scan),
            ("queue", scene_queue),
            ("signal-path", scene_signal_path),
            ("signal-path-open", scene_signal_path_open),
            ("organize-confirm", scene_organize_confirm),
            ("playlists", scene_playlists),
            ("new-playlist", scene_new_playlist),
            ("playlist-detail", scene_playlist_detail),
            ("add-to-playlist-open", scene_add_to_playlist_open),
            ("artwork-crop", scene_artwork_crop),
            ("artwork-edit", scene_artwork_edit),
            ("remote-health-open", scene_remote_health_open),
        ],
        ..AppSpec::new(
            "Soul Player",
            (1100.0, 720.0),
            || unreachable!("init overridden"),
            view,
        )
    };
    // A shared cell so `on_ready` (which fires during `run`, when the window and
    // its HWND exist) can reach an `AppHandle`, which only exists after the app is
    // built. Set just below, before `run`.
    let media_ah_cell = std::sync::Arc::new(std::sync::OnceLock::<rune::AppHandle<State>>::new());
    let mut builder = App::new(spec);
    // Restore the last window geometry (outer position, content size, maximized)
    // so the app reopens where the user left it, clamped onto a currently-
    // connected display (recovering from an unplugged monitor or resolution
    // change). Absent on a fresh install → Rune's default placement.
    if let Some(g) = config::restore_window_geometry() {
        let wo = rune::WindowOptions {
            position: Some((g.x, g.y)),
            physical_size: Some((g.w, g.h)),
            ..Default::default()
        };
        builder = builder.configured_options(wo.into()).maximized(g.maximized);
    }
    // macOS: the menu bar (app menu, View, Controls, Help, plus Rune's Edit and
    // Window) and the Dock menu (#66), with Rune's own labels in the app's language.
    // Rune's native menus are macOS-only; Windows/Linux keep the tray and the
    // in-window controls. `macos_menu::sync` keeps the checkmarks current.
    #[cfg(target_os = "macos")]
    {
        // The saved language first, so the menus start out in it (`init` applies
        // it again for the UI; `sync` on the first frame relabels Rune's items).
        apply_locale(&config::load_locale());
        rune::set_labels(macos_menu::label);
        for item in macos_menu::items(macos_menu::Shown::default()) {
            builder = builder.menu_item(item);
        }
    }
    let app = builder
        // Keep the app, its state, and its event loop running when the window is closed,
        // so a close can HIDE the window (keeping the tray + playback alive) instead of
        // quitting. `on_close` decides hide-vs-quit per the minimize-to-tray preference;
        // with the preference off it quits exactly as before (see [`close_action`]).
        .keep_running()
        .titlebar(Titlebar::new(views::titlebar::HEIGHT).traffic_lights(
            views::titlebar::TRAFFIC_LIGHTS.0,
            views::titlebar::TRAFFIC_LIGHTS.1,
        ))
        // Deliver bare Shift/Ctrl/… press+release to `on_key` so the EQ number
        // drags can fine-tune while Shift is held (the `Drag` event carries no
        // modifiers). `handle_key` only acts on the modifier state, ignoring the
        // keys themselves.
        .modifier_keys()
        // System-wide transport hotkeys (fire even when the window is unfocused).
        // Dedicated hardware media keys + OS "Now Playing" controls are a separate
        // integration (souvlaki), these are user-reachable chords in the meantime.
        .global_shortcut("ctrl+alt+space", |s: &mut State, _: &mut Tx| {
            s.host.send(Command::TogglePlay);
        })
        .global_shortcut("ctrl+alt+right", |s: &mut State, _: &mut Tx| {
            s.host.send(Command::Next);
        })
        .global_shortcut("ctrl+alt+left", |s: &mut State, _: &mut Tx| {
            s.host.send(Command::Prev);
        })
        .init(move || {
            let mut s = State::new(init_host.clone());
            apply_locale(&s.locale_pref);
            s.crashed_last_session = crashed_last_session;
            s.move_offer = move_offer.clone();
            // Only where the switch can actually happen: updates on, and not
            // somewhere the move prompt has to deal with first.
            s.rosetta_offer = update::under_rosetta() && s.update.supported && move_offer.is_none();
            // Set from the start (not in the first-frame update that kicks the scan off): a
            // file that launched the app arrives during AppKit's launch, before that frame.
            s.startup_scan_pending = needs_startup_scan;
            // Dev-only visual check (`SOUL_PLAYER_DEMO=1`): seed a synthetic library with
            // mixed-length album titles so the Albums grid can be eyeballed live without a
            // real music folder. Skips the startup scan so the seed is not clobbered.
            if std::env::var_os("SOUL_PLAYER_DEMO").is_some() {
                seed_demo_library_mixed(&mut s);
                s.route = Route::Albums;
                s.startup_scan_pending = false;
            }
            s
        })
        .on_ready({
            // Start the OS media session + system tray once the window (and its
            // HWND, for Windows SMTC) exists. `on_ready` may fire more than once,
            // guard it so we don't spawn duplicates.
            let cell = media_ah_cell.clone();
            // Shared by the tray and the media session; the session thread reads
            // cover art itself (`host.art`) so that disk I/O stays off the UI thread.
            let tray_host = host.clone();
            let mut started = false;
            move |wh: &rune::WindowHandle| {
                if started {
                    return;
                }
                let Some(ah) = cell.get().cloned() else {
                    return;
                };
                started = true;
                // Keep the handle so `flush_on_exit` can read the final geometry.
                // Set it synchronously (a queued `ah.update` from `on_ready` may not
                // apply before exit), via a static since the exit hooks get only
                // `&mut State`.
                if let Ok(mut w) = WINDOW.lock() {
                    *w = Some(wh.clone());
                }
                let hwnd = window_hwnd(wh);
                if let Some(tx) = media_session::spawn(ah.clone(), tray_host.clone(), hwnd) {
                    ah.update(move |s: &mut State, _tx: &mut Tx| s.media_tx = Some(tx));
                }
                // The tray must stay alive for the app's lifetime (dropping it
                // removes the icon); it's an app-lifetime singleton, so leak it.
                // Not on macOS: Rune has no macOS tray backend (it would only log
                // "Unsupported"); the native Controls + Dock menus (`macos_menu`) carry
                // the same transport there. A menu-bar extra is on the roadmap.
                // System tray (not macOS): build it in the variant that suits the
                // current taskbar theme, kept in `TRAY` so the theme watcher can
                // recreate it in the other variant on a flip.
                #[cfg(not(target_os = "macos"))]
                {
                    let dark = soul_window_icon::taskbar_dark();
                    *TRAY.lock().unwrap_or_else(|e| e.into_inner()) =
                        systray::create(tray_host.clone(), ah.clone(), dark);
                }
                // Follow the OS taskbar theme live: swap the window icon and recreate
                // the tray when the user flips light/dark (Windows only).
                start_taskbar_icon_theming(hwnd, tray_host.clone(), ah);
            }
        })
        // On a window close, hide to the tray or quit per the minimize-to-tray
        // preference ([`close_action`]). Only the QUIT path flushes + exits; hiding keeps
        // everything alive (so `flush_on_exit`'s one-shot latch is not tripped by a hide)
        // and records the one-time tray hint. A genuine app-quit always takes the quit
        // path. With the preference off this reproduces the old "close quits" behaviour.
        .on_close(|s: &mut State, tx: &mut Tx| {
            match close_action(s.minimize_to_tray, rune::quitting(), tray_present()) {
                CloseAction::Hide => note_first_hide_to_tray(s),
                CloseAction::Quit => {
                    flush_on_exit(s);
                    // Escalate an ordinary window close (preference off) into a quit; a
                    // genuine app-quit is already quitting, so let it proceed.
                    if !rune::quitting() {
                        tx.quit();
                    }
                }
            }
        })
        .on_quit(|s: &mut State, _tx: &mut Tx| {
            flush_on_exit(s);
            // A confirmed uninstall goes once nothing will write again.
            uninstall::finish();
            // macOS Quit (⌘Q, the Dock, logout, an Apple Event) ends the process
            // from `applicationWillTerminate:` right after these hooks: `app.run()`
            // never returns, so an install-on-quit update has to go in here or it
            // never does. Elsewhere the run loop returns and the call after it does
            // the install (an update is applied once; the later call is a no-op).
            #[cfg(target_os = "macos")]
            update::apply_pending();
            // "Move to Applications": start the moved copy now that this one
            // has let go of its session (no-op without a move).
            app_location::finish_move();
        })
        // Track focus so now-playing toasts fire only while backgrounded.
        .on_focus(|s: &mut State, focused: bool, _tx: &mut Tx| s.focused = focused);
    let ah = app.handle();
    let _ = media_ah_cell.set(app.handle());
    // kill / Ctrl-C / a closed terminal quit like ⌘Q (quit hooks run, no crash report).
    #[cfg(unix)]
    {
        let qh = ah.clone();
        signal_quit::spawn(move |_| qh.quit());
    }
    // Output devices + their transports, enumerated OFF the UI thread and refreshed on a gentle
    // self-paced loop. cpal's WASAPI enumeration can block for several seconds (a Bluetooth
    // endpoint especially), so it must never sit on the init/first-paint path, that was the
    // multi-second blocked first paint. The loop then re-enumerates so plugging or unplugging a
    // device updates the picker automatically; it only posts an update when the list actually
    // changed, so it never churns the UI, and it sleeps AFTER each pass so a slow enumeration
    // can't overlap itself.
    {
        let dh = ah.clone();
        let dev_host = host.clone();
        std::thread::spawn(move || {
            type DeviceSnapshot = (
                Vec<String>,
                std::collections::HashMap<String, soul_player_host::device_transport::Transport>,
            );
            let mut last: Option<DeviceSnapshot> = None;
            loop {
                let names = dev_host.output_devices();
                let transports = soul_player_host::device_transport::query();
                let snapshot: DeviceSnapshot = (names, transports);
                if last.as_ref() != Some(&snapshot) {
                    last = Some(snapshot.clone());
                    let (names, transports) = snapshot;
                    dh.update(move |s: &mut State, _tx: &mut Tx| {
                        s.output_devices = names;
                        if !transports.is_empty() {
                            s.output_transports = transports;
                        }
                        // The first enumeration has landed, stop showing the "scanning" row.
                        s.output_devices_loading = false;
                    });
                }
                std::thread::sleep(OUTPUT_DEVICE_REFRESH_INTERVAL);
            }
        });
    }
    // Stash a self-handle in State (once, on the main thread) so the managed-library
    // organize flow can post plan/apply progress back from its worker threads. This
    // self-posting update runs on the first frame; `update` only borrows `ah`, so it
    // stays available for the subscribe below.
    {
        let h = ah.clone();
        ah.update(move |s: &mut State, _tx: &mut Tx| {
            s.app_handle = Some(h);
            // The event loop runs now: install the menus with the current language
            // and state; that also gives AppKit's app-menu items their labels.
            #[cfg(target_os = "macos")]
            macos_menu::sync(s);
            // Now that the window is up (first frame painted on the count-0 Sources
            // list + empty library), run the restored library's first scan OFF the
            // main thread. Results fold in via `apply_and_save` and the title-bar
            // activity widget animates meanwhile, no blocked first paint (#102).
            if needs_startup_scan {
                scan_in_background(
                    s,
                    |host| host.rescan_sources(),
                    apply_startup_scan,
                    startup_scan_failed,
                );
            }
            // Reconnect every persisted remote source (Inc 5), also off the main
            // thread, same "don't block the first paint" reasoning as the local
            // startup scan just above, since each reconnect does a blocking
            // refresh-token round-trip (plus a catalog re-fetch) over the network.
            // Before the remote reconnect: that path can reach the OS keychain,
            // and on a session with no Secret Service D-Bus spends up to two
            // minutes trying to ACTIVATE one. Playback has nothing to do with
            // remotes and shouldn't queue behind that.
            autoplay_from_env(s);
            reconnect_remotes_on_startup(s);
        });
    }
    // Audio files among the launch arguments (CLI, and file associations once Rune can
    // deliver Finder opens, anomalyco/rune#157). Queued after the first-frame update above,
    // so `app_handle` is set by then.
    {
        let args = open_files::from_args(std::env::args().skip(1));
        if !args.is_empty() {
            ah.update(move |s: &mut State, _tx: &mut Tx| open_files::open(s, args));
        }
    }
    // Periodic remote-health poller (Inc 2): its own dedicated sleep-loop
    // thread, never the UI thread, wakes every ~30 s and asks the UI thread
    // to refresh. It posts through the SAME guarded `refresh_remote_health`
    // the on-demand refresh (opening Settings → Music Data) uses, so the two
    // can never have overlapping probes in flight. Runs for the app's whole
    // lifetime (no retained `JoinHandle` to stop it, it simply stops mattering
    // once the process exits).
    {
        let ph = ah.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(REMOTE_HEALTH_POLL_INTERVAL);
                ph.update(|s: &mut State, _tx: &mut Tx| refresh_remote_health(s));
            }
        });
    }
    // Update checks (release builds only): at launch, then on a schedule while
    // "Check for updates automatically" is on. They only *offer* an update,
    // installing is the user's call (Settings → Updates), so a playing track is
    // never yanked away.
    updater::start(app.handle());
    host.subscribe(move |ev: Event| {
        // Persist a completed background analysis to the on-disk cache (best-effort,
        // off the UI thread) so it seeds the NEXT launch; the fold into playback is
        // the backend's, already in its in-memory cache. Keyed by the retag-stable
        // audio key (`loudness.v2.tsv`) so it survives a move/retag; a keyless track
        // (`audio_key == 0`, an ephemeral build) falls back to the path-keyed cache.
        if let Event::TrackLoudnessAnalyzed {
            path,
            loudness,
            audio_key,
        } = &ev
        {
            if *audio_key != 0 {
                config::record_loudness_v2(*audio_key, loudness);
            } else {
                config::record_loudness(path, loudness);
            }
        }
        ah.update(move |s: &mut State, tx: &mut Tx| {
            s.apply(&ev);
            feed_media_session(s); // publish now-playing changes to the OS session
            tx.instant(); // don't animate fast-moving numeric fields
        });
    });
    // Live filesystem watcher: when files change under a watched root while the app
    // is open, the host runs a debounced background rescan and hands us the refreshed
    // library/Sources via this callback, applied on the UI thread like any other
    // watch update. The host re-arms the watcher itself as sources are added/removed.
    {
        let wh = app.handle();
        host.on_watch_update(move |up: WatchUpdate| {
            wh.update(move |s: &mut State, _tx: &mut Tx| {
                apply_watch(s, up);
            });
        });
        // Live scan progress → the title-bar activity widget. The host sends `Some(p)`
        // per tick while an off-UI-thread scan runs (the watcher, a threaded add/
        // rescan) and a terminal `None` when it ends, show and hide on one ordered
        // stream, so the widget can't be left stuck. Registered before `start_watching`
        // so the first watcher-triggered rescan is already observed.
        let sph = app.handle();
        host.on_scan_progress(move |p: Option<ScanProgress>| {
            sph.update(move |s: &mut State, _tx: &mut Tx| {
                s.scan_progress = p;
            });
        });
        host.start_watching();
    }
    // The identity the window advertises to the desktop: Wayland `app_id`, X11
    // `WM_CLASS`. Without it the compositor reports an EMPTY class, and nothing
    // that identifies a window by it works, the dock and task switcher show a
    // generic icon instead of ours, and `windowrule`-style rules can't target
    // the app at all.
    //
    // The value must equal the basename of the shipped `.desktop` entry, which
    // is how a compositor resolves a window to its icon, see [`desktop_id`].
    rune::set_app_id(desktop_id());
    // Window + taskbar icon: the Soul Player logo, set at runtime (the packaged
    // installer uses the same icons via [package.metadata.packager]).
    // macOS: the tiled Dock icon (matches the bundle's .icns); elsewhere the bare mark.
    #[cfg(target_os = "macos")]
    let icon: &[u8] = include_bytes!("../icons/macos/icon-512.png");
    #[cfg(not(target_os = "macos"))]
    let icon: &[u8] = include_bytes!("../icons/icon.png");
    if let Err(e) = rune::set_app_icon(icon.to_vec()) {
        tracing::warn!("set_app_icon failed: {e}");
    }
    app.run();
    // Backstop: `flush_on_exit` (wired to on_close/on_quit) normally marks the
    // clean exit first; this covers the rare path where the run loop returns
    // without either firing. `end_session` is idempotent.
    logging::end_session();
    // "Install & Restart" quit us to get here: now that every quit hook has run,
    // put the verified update in place and start it (no-op without one).
    uninstall::finish();
    update::apply_pending();
    app_location::finish_move();
    Ok(())
}

#[cfg(test)]
mod tests;
