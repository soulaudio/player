//! Rune UI head for Soul Audio Player, the one desktop UI. Wires
//! `soul_player_host::PlayerHandle` into a Rune `App`: builds the host, autoloads
//! a library from `SOUL_AUDIO_PLAYER_FOLDER`, and folds backend `Tick`/`Queue` events
//! into `State` via `AppHandle::update`. The view is a two-region shell: a
//! fixed-width `views::sidebar` (Library/Settings nav, `views::queue`,
//! `views::player` panel) on the left, and the routed main area, the
//! `views::library` track list or `views::settings`, filling the rest.
#![forbid(unsafe_code)]
// Release builds are a Windows GUI-subsystem binary: double-clicking the exe (or
// launching it from a Start-menu / taskbar shortcut) must not flash a console window.
// Debug builds keep the default console subsystem so a dev run still prints to the
// terminal with no ceremony. A terminal invocation of the release exe still gets its
// output via `soul_window_icon::attach_parent_console()` at the top of `main`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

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

// Heap-profiler allocator, compiled in ONLY under `--features dhat-heap` (and never in a test
// build, which uses the counting probe above). It writes `dhat-heap.json` on a clean quit via
// `dhat_flush` in the `on_quit` hook; `SOUL_DHAT_SECS` auto-quits for a headless capture. Safe:
// `dhat::Alloc` is a safe type and the profiler is created/dropped through safe calls, so the
// crate stays unsafe-free. See docs/perf.md "Memory (RAM) profiling".
#[cfg(all(not(test), feature = "dhat-heap"))]
#[global_allocator]
static DHAT_ALLOC: dhat::Alloc = dhat::Alloc;

/// Holds the live heap [`dhat::Profiler`] (created at the top of `main`) so the `on_quit` hook
/// can drop it, which is what writes `dhat-heap.json`. A `Mutex<Option<_>>` because rune
/// fast-exits from inside the event loop (it never returns from `run()`), so the profiler can
/// only be flushed from a hook, not by `main` returning.
#[cfg(all(not(test), feature = "dhat-heap"))]
static DHAT_PROFILER: std::sync::Mutex<Option<dhat::Profiler>> = std::sync::Mutex::new(None);

/// Log the retained/peak heap and drop the profiler (writing `dhat-heap.json`). Idempotent: a
/// second call after the profiler is taken just logs current stats. Called from `on_quit`.
/// Write the retained/peak/total heap figures (`dhat::HeapStats`) to `dhat-stats.txt` in the
/// cwd (and stderr). Does NOT drop the profiler, so it is safe to call at any time: this is the
/// RELIABLE headless signal. A Windows GUI-subsystem binary's stderr is often not connected to
/// a redirected pipe, so the file is the channel that actually survives.
#[cfg(all(not(test), feature = "dhat-heap"))]
fn dhat_write_stats() {
    let stats = dhat::HeapStats::get();
    let line = format!(
        "[dhat] retained(curr)={:.1} MiB  peak(max)={:.1} MiB  total={:.1} MiB  curr_blocks={}\n",
        stats.curr_bytes as f64 / (1024.0 * 1024.0),
        stats.max_bytes as f64 / (1024.0 * 1024.0),
        stats.total_bytes as f64 / (1024.0 * 1024.0),
        stats.curr_blocks,
    );
    eprint!("{line}");
    let _ = std::fs::write("dhat-stats.txt", line.as_bytes());
}

/// Drop the profiler, which writes `dhat-heap.json` (the per-call-stack attribution). Call ONLY
/// at a quiescent point (the `on_quit` hook, on the main thread as the app winds down): dropping
/// it mid-run from a background thread while other threads still allocate through `dhat::Alloc`
/// deadlocks on dhat's internal state. Headless captures therefore get the NUMBERS (via
/// [`dhat_write_stats`]) but not the JSON; an interactive quit gets both.
#[cfg(all(not(test), feature = "dhat-heap"))]
fn dhat_drop_profiler() {
    let _ = DHAT_PROFILER.lock().map(|mut g| g.take());
}

use std::path::PathBuf;

use rune::{App, AppSpec, Cx, El, Key, KeyEvent, Titlebar, Tx, Waker, col, el, row};
// Linked only to union parley_engine's `complex-scripts` feature on (see
// Cargo.toml), enables CJK text segmentation. Not called directly.
use parley_engine as _;
use soul_player_host::{
    AlbumUidRef, Band, BandKind, BrowseAxis, Command, DspUnit, EqUnit, Event, FREQ_MAX, FREQ_MIN,
    GAIN_LIMIT_DB, IndexingMode, LoudnessAnalysisMode, MAX_BANDS, MetaDest, PlayState,
    PlayerHandle, Q_MAX, Q_MIN, RepeatMode, ReplayGainMode, SPECTRUM_COLS, ScanProgress,
    SignalPath, SkippedGroup, SourceCodec, SourceFormat, SourceKind, SourceStatus, TrackLoudness,
    TrackView, WatchUpdate, WriteReport, default_bands,
    organize::{self, Strategy},
    remote::{KeyringStore, TokenStore},
};

mod app_location;
#[cfg(test)]
mod arch_tests;
mod config;
mod covers;
mod hidden;
mod history;
#[cfg(test)]
mod i18n_tests;
mod logging;
mod lyrics;
mod media;
#[cfg(test)]
mod perf;
#[cfg(unix)]
mod signal_quit;
mod uninstall;
mod updater;
// Installed on macOS only; compiled everywhere, so its pure item behaviour is
// unit-tested on Linux/Windows CI too and `State` can name its types.
mod macos_menu;
mod media_session;
mod metadata_manager;
mod missing;
mod notify;
mod open_files;
mod organize_job;
mod playlists;
mod plural;
mod radio;
mod report;
mod scans;
mod scroll;
mod shortcuts;
#[cfg(test)]
mod test_fixtures;
// The tray (Rune `Tray`) has Linux/Windows backends only; macOS uses `macos_menu`.
mod devices;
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
    /// The full-page Now Playing view (large cover + the live play queue),
    /// reached by clicking the now-playing row in the player panel.
    NowPlaying,
    /// The full-page synced-lyrics view (Spotify-style), reached by the sidebar
    /// microphone. Shows the now-playing track's lyrics; `State::lyrics` holds them.
    Lyrics,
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
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScansViewer {
    pub album: AlbumUidRef,
    pub cur: usize,
    /// Whether the arrow keys wrap past the ends (D3: default `false`, so the ends clamp and
    /// Home/End are the way to jump to the first/last scan). Left reachable for a future toggle.
    pub wrap: bool,
    /// Zoom factor for the shown scan, `1.0` = fit-to-screen. Clamped to
    /// `[SCAN_ZOOM_MIN, SCAN_ZOOM_MAX]` via [`clamp_scan_zoom`]; reset to [`SCAN_ZOOM_DEFAULT`] on
    /// every open and every page change, so each scan view starts a touch under the fit.
    pub zoom: f32,
    /// Pan offset (points) of the zoomed scan from centre; only meaningful while zoomed in. Reset
    /// to `[0, 0]` alongside `zoom`.
    pub pan: [f32; 2],
}

/// The scans viewer's zoom range: `1.0` is fit-to-screen, so zooming OUT goes below `1.0` (the
/// scan shrinks smaller than the viewport) and zooming IN goes above it. `SCAN_ZOOM_STEP` is one
/// keyboard / notched-wheel step.
pub(crate) const SCAN_ZOOM_MIN: f32 = 0.25;
pub(crate) const SCAN_ZOOM_MAX: f32 = 5.0;
pub(crate) const SCAN_ZOOM_STEP: f32 = 1.25;
/// The zoom a scan OPENS and RESETS to: a touch under fit (`1.0`) so the whole scan has a small
/// breathing margin from the window edges, rather than a 100% contain fit that butts against them.
pub(crate) const SCAN_ZOOM_DEFAULT: f32 = 0.9;

/// Coerce a scan zoom factor to the legal range: non-finite becomes `1.0` (fit), everything else
/// clamps to `[SCAN_ZOOM_MIN, SCAN_ZOOM_MAX]`. Pure, so the view, the keyboard and the tests agree.
pub(crate) fn clamp_scan_zoom(z: f32) -> f32 {
    if z.is_finite() {
        z.clamp(SCAN_ZOOM_MIN, SCAN_ZOOM_MAX)
    } else {
        1.0
    }
}

/// The pan offset after a zoom that keeps the content under `anchor` fixed on screen, where
/// `anchor` is a point relative to the viewport CENTRE (in layout points). The scan is centred and
/// scaled about its middle, then shifted by `pan` in screen space, so a point sits at
/// `centre + zoom * content + pan`; holding it fixed as the zoom goes `old -> new` (ratio `r`)
/// gives `pan' = anchor * (1 - r) + r * pan`. A centre anchor (`[0, 0]`, the keyboard's) reduces to
/// the plain `pan * r`; the wheel passes the cursor so the scan zooms about the pointer. Pure, so
/// the view and the tests agree.
pub(crate) fn scan_zoom_pan(
    pan: [f32; 2],
    old_zoom: f32,
    new_zoom: f32,
    anchor: [f32; 2],
) -> [f32; 2] {
    let r = if old_zoom.is_finite() && old_zoom != 0.0 {
        new_zoom / old_zoom
    } else {
        1.0
    };
    [
        anchor[0] * (1.0 - r) + r * pan[0],
        anchor[1] * (1.0 - r) + r * pan[1],
    ]
}

/// Open the fullscreen scans viewer at page `cur` of `album`'s gallery, at the default zoom.
pub(crate) fn open_scans_viewer(s: &mut State, album: AlbumUidRef, cur: usize) {
    s.scans_viewer = Some(ScansViewer {
        album,
        cur,
        wrap: false,
        zoom: SCAN_ZOOM_DEFAULT,
        pan: [0.0, 0.0],
    });
}

/// Close the fullscreen scans viewer (back to the album page).
pub(crate) fn close_scans_viewer(s: &mut State) {
    s.scans_viewer = None;
}

/// Open the full-screen cover viewer showing `art` (a press on a real album/artist/playlist
/// cover, the pencil opens the editor instead). Ignores non-image art (generated/icon tiles,
/// e.g. the genre hero) so only actual covers go full-screen.
pub(crate) fn open_cover_viewer(s: &mut State, art: views::detail_page::HeroArt) {
    use views::detail_page::HeroArt;
    if matches!(art, HeroArt::Cover { .. } | HeroArt::Image { .. }) {
        s.cover_viewer = Some(art);
    }
}

/// Close the full-screen cover viewer.
pub(crate) fn close_cover_viewer(s: &mut State) {
    s.cover_viewer = None;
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
    let last = model.items.len().saturating_sub(1);
    for i in [v.cur.saturating_sub(1), v.cur, (v.cur + 1).min(last)] {
        if let Some(item) = model.items.get(i) {
            // Warm the wrapper's cache for the shown page and its neighbours (core's
            // `MediaStore` owns the host and wakes the view via `on_ready` when each
            // full-size decode lands), so Previous/Next land on a decoded image.
            let _ = s.media.scan_image(
                item,
                v.album,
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
                vv.zoom = SCAN_ZOOM_DEFAULT;
                vv.pan = [0.0, 0.0];
            }
            prefetch_viewer(s);
            true
        }
        Key::Right if !ctrl => {
            if let Some(vv) = s.scans_viewer.as_mut() {
                vv.cur = scans::next_index(vv.cur, len, v.wrap);
                vv.zoom = SCAN_ZOOM_DEFAULT;
                vv.pan = [0.0, 0.0];
            }
            prefetch_viewer(s);
            true
        }
        Key::Home => {
            if let Some(vv) = s.scans_viewer.as_mut() {
                vv.cur = 0;
                vv.zoom = SCAN_ZOOM_DEFAULT;
                vv.pan = [0.0, 0.0];
            }
            prefetch_viewer(s);
            true
        }
        Key::End => {
            if len > 0
                && let Some(vv) = s.scans_viewer.as_mut()
            {
                vv.cur = len - 1;
                vv.zoom = SCAN_ZOOM_DEFAULT;
                vv.pan = [0.0, 0.0];
            }
            prefetch_viewer(s);
            true
        }
        // Zoom the shown scan with bare +/=/-/0 (the viewer is a modal, so no text field competes
        // for them): `+`/`=` in, `-` out, `0` back to the open zoom. These change zoom only, not the
        // page. With no pointer involved they anchor at the viewport CENTRE (`[0, 0]`), so the scan
        // grows/shrinks about its middle rather than drifting; the wheel anchors at the cursor.
        Key::Text(t) if matches!(t.as_str(), "+" | "=") => {
            if let Some(vv) = s.scans_viewer.as_mut() {
                let old = vv.zoom;
                vv.zoom = clamp_scan_zoom(vv.zoom * SCAN_ZOOM_STEP);
                vv.pan = scan_zoom_pan(vv.pan, old, vv.zoom, [0.0, 0.0]);
            }
            true
        }
        Key::Text(t) if t == "-" => {
            if let Some(vv) = s.scans_viewer.as_mut() {
                let old = vv.zoom;
                vv.zoom = clamp_scan_zoom(vv.zoom / SCAN_ZOOM_STEP);
                vv.pan = scan_zoom_pan(vv.pan, old, vv.zoom, [0.0, 0.0]);
                if vv.zoom <= 1.0 {
                    vv.pan = [0.0, 0.0];
                }
            }
            true
        }
        Key::Text(t) if t == "0" => {
            if let Some(vv) = s.scans_viewer.as_mut() {
                vv.zoom = SCAN_ZOOM_DEFAULT;
                vv.pan = [0.0, 0.0];
            }
            true
        }
        _ => false,
    }
}

/// Upper bound on the navigation back-stack. Deep browsing (every album/artist/genre visited
/// in a session) would otherwise grow `nav_history` without bound; a user never steps back
/// through more than a handful of entries, so the oldest beyond this are dropped.
const NAV_HISTORY_CAP: usize = 64;

/// One entry in the navigation back-stack: a full location (route + which
/// album/artist/genre is open) plus the scroll offset of the list left behind, so
/// `go_back` returns to the same place AND the same scroll position.
#[derive(Clone)]
pub(crate) struct NavEntry {
    pub route: Route,
    pub open_album: Option<AlbumRef>,
    pub open_artist: Option<String>,
    pub open_genre: Option<String>,
    pub open_playlist: Option<playlists::PlaylistId>,
    /// Scroll offset of this location's list when it was left. Metadata, NOT part of
    /// location identity (see PartialEq), so re-navigating to the same place still dedups.
    pub scroll_y: f32,
}

impl PartialEq for NavEntry {
    fn eq(&self, other: &Self) -> bool {
        self.route == other.route
            && self.open_album == other.open_album
            && self.open_artist == other.open_artist
            && self.open_genre == other.open_genre
            && self.open_playlist == other.open_playlist
    }
}

/// The current location as a `NavEntry`.
fn here(s: &State) -> NavEntry {
    NavEntry {
        route: s.route,
        open_album: s.open_album.clone(),
        open_artist: s.open_artist.clone(),
        open_genre: s.open_genre.clone(),
        open_playlist: s.open_playlist,
        scroll_y: scroll::scroll_key_for(s.route)
            .and_then(scroll::offset)
            .unwrap_or(0.0),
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
        scroll_y: 0.0,
    };
    let current = here(s);
    if current != target {
        s.nav_history.push(current);
        if s.nav_history.len() > NAV_HISTORY_CAP {
            let overflow = s.nav_history.len() - NAV_HISTORY_CAP;
            s.nav_history.drain(0..overflow);
        }
    }
    s.route = route;
    // A route change unmounts the hovered cover; clear the flag (and its animation) so it never
    // auto-plays on arrival if the pointer last rested on the same cover.
    s.hovered_cover = None;
    s.media.clear_animated();
    s.open_album = open_album;
    s.open_artist = open_artist;
    s.open_genre = open_genre;
    s.open_playlist = open_playlist;
    // Forward navigation lands at the TOP of the destination, so clear its saved scroll
    // offset: a detail route (Genre/Album/Artist/Playlist) shares ONE viewport key across
    // every entity, and the offset registry only updates when you actually scroll, so a
    // page opened and then left WITHOUT scrolling would otherwise capture a stale offset
    // from the previously-viewed entity of the same route (genre B inheriting genre A's
    // depth). Back-navigation restores from the per-entry `NavEntry::scroll_y` snapshot,
    // not this registry, so it is unaffected.
    if let Some(key) = scroll::scroll_key_for(route) {
        scroll::record(key, 0.0);
    }
    // A fresh visit: the album-detail Scans gallery must re-validate its side set off the UI
    // thread (F-P1), so a side-file-only change since the last visit cannot serve stale.
    s.scan_revalidated.set(false);
    s.mobile_show_content = true;
    // Navigating (a nav click, a card open, the menu's own Go-to-artist/album) closes an
    // open track context menu so it never lingers over the new page.
    s.track_menu = None;
    s.albums_filters_open = false;
    s.tracks_sort_open = false;
    // Page-scoped ephemeral edit UI: reset rather than carried to wherever we
    // land next (including back onto the same detail page via a fresh open).
    s.playlist_new_buf = rune::TextEdit::new("");
    s.playlists_adding = false;
    s.playlist_renaming = None;
    s.playlist_rename_buf = rune::TextEdit::new("");
    s.playlist_desc_buf = rune::TextEdit::new("");
    s.playlist_delete_confirm = None;
    // The genre-detail track search is scoped to the open genre: clear it on any nav so
    // the genres-list query never crosses into it, and one genre's track filter never
    // carries to the next. The genres GRID search (`genre_search`) stays sticky.
    s.genre_detail_search = rune::TextEdit::new("");
}

/// The detail back button: pop to the previous location, or, if the stack is
/// empty, fall back to the current page's browse parent so back is never a dead
/// end.
pub(crate) fn go_back(s: &mut State) {
    s.albums_filters_open = false;
    s.tracks_sort_open = false;
    // A fresh visit: re-validate the album-detail Scans gallery's side set off-thread (F-P1).
    s.scan_revalidated.set(false);
    s.playlist_new_buf = rune::TextEdit::new("");
    s.playlists_adding = false;
    s.playlist_renaming = None;
    s.playlist_rename_buf = rune::TextEdit::new("");
    s.playlist_desc_buf = rune::TextEdit::new("");
    s.playlist_delete_confirm = None;
    // Same as `navigate_to`: the genre-detail track search never survives a navigation.
    s.genre_detail_search = rune::TextEdit::new("");
    if let Some(prev) = s.nav_history.pop() {
        let restore = scroll::scroll_key_for(prev.route).map(|k| (k, prev.scroll_y, 6u8));
        s.route = prev.route;
        s.open_album = prev.open_album;
        s.open_artist = prev.open_artist;
        s.open_genre = prev.open_genre;
        s.open_playlist = prev.open_playlist;
        s.pending_scroll_restore = restore;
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

/// A sidebar tab press: a FRESH top-level entry. Drops the browse back-stack and resets
/// every grid's search + the Albums filter so the page opens clean, mirroring the old app's
/// NavBar. Deliberately distinct from `go_back` (which restores a grid's sticky search):
/// reaching a list by its sidebar tab is a fresh start, reaching it with Back resumes where
/// you were. ALL FIVE grid searches (albums/artists/genres/tracks/playlists) are cleared
/// together, so no grid is an exception, plus the genre-detail search for good measure.
pub(crate) fn navigate_top_level(s: &mut State, route: Route) {
    s.nav_history.clear();
    s.genre_search = rune::TextEdit::new("");
    s.genre_detail_search = rune::TextEdit::new("");
    s.album_search = rune::TextEdit::new("");
    s.artist_search = rune::TextEdit::new("");
    s.library_search = rune::TextEdit::new("");
    s.playlist_search = rune::TextEdit::new("");
    s.albums_filters_open = false;
    s.album_genre_filter.clear();
    s.playlist_new_buf = rune::TextEdit::new("");
    s.route = route;
    // A route change unmounts the hovered cover; clear the flag (and its animation) so it never
    // auto-plays on arrival if the pointer last rested on the same cover.
    s.hovered_cover = None;
    s.media.clear_animated();
    s.mobile_show_content = true;
}

/// Which Settings category the content pane shows, a sub-navigation inside the
/// Settings route, mirroring the original Soul Audio Player's settings rail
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

/// The Home page's memoized pick layer (see [`State::home_picks`]): the
/// crate-digging strip's album picks, as indices into [`State::grouped_albums`],
/// computed ONCE per `(library_fingerprint, home_seed)` so a ~8Hz re-render never
/// repeats the O(albums) rediscovery sample.
pub(crate) struct HomePicks {
    /// The crate-digging band's rediscovery-biased picks (steered away from
    /// recently played albums).
    pub(crate) crate_albums: Vec<usize>,
}

#[cfg(test)]
thread_local! {
    /// Counts actual [`State::home_picks`] recomputes (cache MISSes), so a test can
    /// assert the pick layer is memoized by `(library_fingerprint, home_seed)`: a
    /// repeated read over an unchanged library/seed must not advance this. Test-only,
    /// so the shipped binary carries no counter. Mirrors `views::queue::ROW_BUILDS`.
    static HOME_PICK_BUILDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Number of [`State::home_picks`] recomputes since the last
/// [`reset_home_pick_builds`]. Test-only probe for the "memoized by
/// `(fingerprint, seed)`" assertion.
#[cfg(test)]
pub(crate) fn home_pick_builds() -> u32 {
    HOME_PICK_BUILDS.with(std::cell::Cell::get)
}

/// Reset the Home-pick recompute probe (see [`home_pick_builds`]).
#[cfg(test)]
pub(crate) fn reset_home_pick_builds() {
    HOME_PICK_BUILDS.with(|c| c.set(0));
}

/// Bump the Home-pick recompute probe from inside [`State::home_picks`]'s cache-miss arm.
#[inline]
fn note_home_pick_build() {
    #[cfg(test)]
    HOME_PICK_BUILDS.with(|c| c.set(c.get() + 1));
}

/// The Home genre-discovery section's pick (Task 2): a randomly chosen genre and up
/// to [`views::home::GENRE_DISC_MAX`] of its albums, as indices into
/// [`State::grouped_albums`]. Computed ONCE per `(library_fingerprint,
/// home_genre_seed)`, a seed distinct from [`HomePicks`]' own `home_seed` so the
/// discovery section can also rotate on its own ~3-minute timer (see the
/// `Event::Tick` arm of [`State::apply`]), not only alongside the global manual
/// refresh control (`refresh_home_all`, which bumps both seeds at once).
pub(crate) struct GenreDiscovery {
    pub(crate) genre: String,
    pub(crate) albums: Vec<usize>,
}

#[cfg(test)]
thread_local! {
    /// Counts actual [`State::home_genre_pick`] recomputes (cache MISSes), mirroring
    /// [`HOME_PICK_BUILDS`] for the genre-discovery pick layer.
    static HOME_GENRE_BUILDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Number of [`State::home_genre_pick`] recomputes since the last
/// [`reset_home_genre_builds`]. Test-only probe mirroring [`home_pick_builds`].
#[cfg(test)]
pub(crate) fn home_genre_builds() -> u32 {
    HOME_GENRE_BUILDS.with(std::cell::Cell::get)
}

/// Reset the Home-genre-pick recompute probe (see [`home_genre_builds`]).
#[cfg(test)]
pub(crate) fn reset_home_genre_builds() {
    HOME_GENRE_BUILDS.with(|c| c.set(0));
}

/// Bump the Home-genre-pick recompute probe from inside [`State::home_genre_pick`]'s
/// cache-miss arm.
#[inline]
fn note_home_genre_build() {
    #[cfg(test)]
    HOME_GENRE_BUILDS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
thread_local! {
    /// Counts actual [`State::recently_played_albums`] rebuilds (cache MISSes), so a test can
    /// assert the Home "Recently played" shelf's O(albums) by-key map is memoized by
    /// `(library_fingerprint, history length, limit)` rather than rebuilt every frame. Mirrors
    /// [`HOME_PICK_BUILDS`].
    static RECENTLY_PLAYED_BUILDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Number of [`State::recently_played_albums`] rebuilds since process start. Test-only probe
/// for the "memoized, not rebuilt every frame" assertion.
#[cfg(test)]
pub(crate) fn recently_played_build_count() -> u32 {
    RECENTLY_PLAYED_BUILDS.with(std::cell::Cell::get)
}

/// Bump the recently-played-albums rebuild probe from inside [`State::recently_played_albums`]'s
/// cache-miss arm.
#[inline]
fn note_recently_played_build() {
    #[cfg(test)]
    RECENTLY_PLAYED_BUILDS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
thread_local! {
    /// Counts actual [`State::artist_discography_classified`] rebuilds (cache MISSes), so a test
    /// can assert the artist-detail own/appears partition + release-type bucket split is memoized
    /// by `(artists_fingerprint, artist, album-year source)` rather than re-run every frame.
    /// Mirrors [`RECENTLY_PLAYED_BUILDS`].
    static ARTIST_DISCO_CLASSIFIED_BUILDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Number of [`State::artist_discography_classified`] rebuilds since process start. Test-only
/// probe for the "classified once, not re-partitioned every frame" assertion.
#[cfg(test)]
pub(crate) fn artist_discography_classified_build_count() -> u32 {
    ARTIST_DISCO_CLASSIFIED_BUILDS.with(std::cell::Cell::get)
}

/// Bump the artist-discography classification rebuild probe from inside
/// [`State::artist_discography_classified`]'s cache-miss arm.
#[inline]
fn note_artist_disco_classified_build() {
    #[cfg(test)]
    ARTIST_DISCO_CLASSIFIED_BUILDS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
thread_local! {
    /// Counts actual [`State::artist_index_by_name`] MAP rebuilds (cache MISSes), so a test can
    /// assert the artist-name index is built once per `artists_fingerprint` rather than rebuilt per
    /// lookup (the Now Playing "More from artist" strip otherwise re-scanned every artist every
    /// animated frame). Mirrors [`RECENTLY_PLAYED_BUILDS`].
    static ARTIST_NAME_INDEX_BUILDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Number of [`State::artist_index_by_name`] map rebuilds since process start. Test-only probe.
#[cfg(test)]
pub(crate) fn artist_name_index_build_count() -> u32 {
    ARTIST_NAME_INDEX_BUILDS.with(std::cell::Cell::get)
}

/// Bump the artist-name-index rebuild probe from inside [`State::artist_index_by_name`]'s
/// cache-miss arm.
#[inline]
fn note_artist_name_index_build() {
    #[cfg(test)]
    ARTIST_NAME_INDEX_BUILDS.with(|c| c.set(c.get() + 1));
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
    /// Artist name -> index into [`grouped_artists`](State::grouped_artists), memoized by
    /// `artists_fingerprint` so an exact-name lookup is O(1) instead of an O(artists) linear scan.
    /// The Now Playing "More from artist" strip resolved its artist with `.iter().find(name)` EVERY
    /// frame, and that page re-renders ~60 Hz while playing (poll-driven crossfade + playhead), so
    /// the scan ran per animated frame over every artist. Built once per library/credit-view change.
    #[allow(clippy::type_complexity)]
    artist_name_index_cache:
        std::cell::RefCell<Option<(u64, std::rc::Rc<std::collections::HashMap<String, usize>>)>>,
    /// The artist-detail page's FALLBACK resolution (see [`State::resolved_artist_fallback`]):
    /// an artist SYNTHESIZED from the library for an `open_artist` name that matches no grid
    /// group, memoized by `(artists_fingerprint, name)` so the O(library) scan runs once per
    /// navigation, not every frame. The `Option` payload caches a MISS too (an unknown name),
    /// so a stale target does not re-scan the library each frame.
    #[allow(clippy::type_complexity)]
    artist_fallback_cache:
        std::cell::RefCell<Option<(u64, String, Option<std::rc::Rc<views::artists::Artist>>)>>,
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
    /// The open Artist detail page's discography CLASSIFICATION, memoized by the same
    /// `(artists_fingerprint, artist name, album-year source)` key as [`artist_discography_cache`].
    /// The page otherwise re-ran, EVERY frame, the own/appears partition (each
    /// [`views::artists::is_album_artist_of`] allocating a `Vec<String>` of attribution names) and
    /// the release-type bucket split ([`views::artists::album_bucket`]) over the whole discography;
    /// a prolific artist / "Various Artists" (hundreds of albums) churned those allocations on
    /// every repaint. Cached as INDICES into the shared discography `Rc`, so the page reads a cheap
    /// `Rc` clone and resolves the slices with pointer pushes.
    #[allow(clippy::type_complexity)]
    artist_discography_classified_cache: std::cell::RefCell<
        Option<(
            u64,
            String,
            crate::config::AlbumYearSource,
            std::rc::Rc<views::artists::ClassifiedDiscography>,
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
    /// A single shared `Arc` snapshot of the library, serving BOTH the virtualized Tracks list
    /// (whose per-row closures index it instead of cloning every visible track per frame) AND the
    /// off-thread warm builders (`Arc` is `Send`, so one snapshot covers both; a prior design kept
    /// a separate `Rc` copy for the UI, a second full library copy at 1M-track scale). Rebuilt
    /// only when the library changes (keyed by the same fingerprint as the groupings).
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
    /// Cold-first-paint skeleton gate for the Tracks landing page (the default route). The page
    /// builds ~20 rich rows synchronously on first paint; on a cold launch or after a rescan that
    /// is a visible stall before any row appears. `tracks_warm_fp` holds the STRUCTURAL
    /// fingerprint ([`State::structural_fingerprint`], ids/album-keys/len, NOT loudness) the real
    /// rows have painted for; while it does not match, the page paints a cheap row skeleton and
    /// fills in a frame later. Keyed on the STRUCTURAL fingerprint so the ~2.5 Hz loudness/DR sweep
    /// (which only lands `loudness.dr`) never re-triggers the skeleton while the page is open, and
    /// suppressed entirely during a scan so streaming partials are never hidden.
    /// `tracks_skeleton_shown_for` records the fingerprint the skeleton last painted for, so
    /// [`State::settle_tracks_skeleton`] flips to real only once the skeleton has actually shown.
    tracks_warm_fp: std::cell::Cell<Option<u64>>,
    tracks_skeleton_shown_for: std::cell::Cell<Option<u64>>,
    /// The Home "Recently played" shelf's albums, memoized by `(library_fingerprint, history
    /// length, limit)`. The shelf otherwise rebuilt an O(albums) album->index by-key map EVERY
    /// frame Home was visible (the default landing route). Recomputed only when the library,
    /// the play history, or the requested count changes. See [`State::recently_played_albums`].
    #[allow(clippy::type_complexity)]
    recently_played_cache:
        std::cell::RefCell<Option<(u64, usize, usize, std::rc::Rc<[views::albums::Album]>)>>,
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
    /// The "needs metadata review" track count, memoized by the library fingerprint.
    /// The universal review toast is derived every frame on every route, so without
    /// this it would re-scan the WHOLE library each frame; shared by the Tracks
    /// banner, the toast, and the Settings warning so all three cost one scan per
    /// library change. The apply-generation is folded into the fingerprint, so an
    /// Apply re-counts.
    needs_review_count_cache: std::cell::RefCell<Option<(u64, usize)>>,
    /// The Metadata Manager's flattened row structure, memoized so the open modal
    /// does not re-group the whole library (an album `String` per track) every
    /// frame. Keyed by mode + library fingerprint + query + confidence filter; see
    /// [`crate::views::metadata::MetaRowsCache`].
    metadata_rows_cache: std::cell::RefCell<Option<crate::views::metadata::MetaRowsCache>>,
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
    /// Tracks the user has hidden from a specific album's tracklist (Spotify's
    /// "Hide this song"), loaded from the on-disk store at startup
    /// ([`hidden::HiddenStore::load`]). A hidden track keeps its (greyed, inert)
    /// album row but is dropped from the album's play context; it plays normally
    /// everywhere else. Each hide/show persists through the store itself.
    hidden: hidden::HiddenStore,
    /// The Metadata Manager's review-SESSION state (candidates derived from
    /// the library's path-inferred/unresolved tracks, their guesses' accepted
    /// state, the write destination), see [`metadata_manager::MetadataManager`].
    /// NOT durable (unlike `hidden`/`playlists` above): the durable truth is
    /// the host-owned metadata overlay. Default-constructed here; rebuilt on
    /// navigation into the Manager's review view (`views::metadata::page`), via
    /// the `Route::Metadata` hook in `navigate_to`/`navigate_top_level`.
    pub(crate) metadata_mgr: metadata_manager::MetadataManager,
    /// Bumped every time a metadata write is applied (overlay/embed). Mixed into
    /// [`library_fingerprint`](Self::library_fingerprint) so an Apply invalidates
    /// the memoized album/artist/track/genre groupings even when the change
    /// touches only a few tracks the fingerprint's sampling would otherwise miss.
    pub(crate) metadata_apply_gen: u64,
    /// Cancel flag for an in-flight embed Apply: the footer's Cancel button sets
    /// it, the host's `apply_metadata_edits_cancellable` checks it between files.
    /// An `Arc` so the apply worker thread shares it with the UI thread.
    pub(crate) metadata_cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Settings -> Music Data: the Metadata Manager's default write destination,
    /// seeded into `metadata_mgr.dest` once, at [`State::new`]. Persisted; changing
    /// it never touches an already-open review session's live choice (only the
    /// NEXT fresh one), so it can't yank the destination out from under an
    /// in-progress Apply.
    pub(crate) metadata_default_dest: MetaDest,
    /// Keep a `.bak` of each original file when the Metadata Manager writes to
    /// the Embed/Both destination. Persisted, default on; threaded through
    /// `apply_metadata_edits` and toggleable per-apply in the Manager footer.
    pub(crate) metadata_embed_backup: bool,
    /// Apply policy: when true, a pending edit is written only where the track's
    /// field is currently empty (a safe bulk "fill the gaps"); when false
    /// (default), an edit overrides the existing value. Session-only, toggled in
    /// the Manager footer.
    pub(crate) metadata_fill_only: bool,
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
    /// Which playlist's "Edit details" dialog (Spotify-style name, description,
    /// and cover) is open, or `None`. Its name buffer is `playlist_rename_buf`
    /// and its description buffer is `playlist_desc_buf`. Reset (not committed)
    /// on cancel and whenever `navigate_to`/`go_back` leaves the current
    /// location, so a stale buffer never resurfaces on the next visit (the same
    /// page-scoped reset `playlist_new_buf` gets).
    playlist_renaming: Option<playlists::PlaylistId>,
    /// The name buffer the "Edit details" dialog draws. Seeded from the
    /// playlist's current name when the dialog opens; ignored while
    /// `playlist_renaming` is `None`.
    playlist_rename_buf: rune::TextEdit,
    /// The description buffer the "Edit details" dialog draws. Seeded from the
    /// playlist's current description when the dialog opens; ignored while
    /// `playlist_renaming` is `None`.
    playlist_desc_buf: rune::TextEdit,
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
    /// The per-device listening-history log plus its tick-to-`PlayEvent`
    /// recorder, gated by the Settings -> Music Data "Record listening
    /// history" toggle. Loaded from `history.bin` in [`State::new`], driven by
    /// [`State::record_tick`] (hooked at the top of the `Event::Tick` arm) and
    /// best-effort finalized on app exit (`flush_on_exit`).
    history: history::HistoryStore,
    /// Settings -> Music Data -> Listening History "Clear history"
    /// destructive-action confirm step: `true` while the confirm is shown.
    /// `None`-like default is `false` (closed).
    history_clear_confirm: bool,
    /// A frame-interpolated playhead (seconds): snapped to `position_secs` on every
    /// 8 Hz `Tick`, advanced by the frame delta in between while playing. The lyrics
    /// highlight + auto-scroll read THIS (via `views::lyrics::active_line`) so a line
    /// lights on time instead of up to one tick (~125 ms) late.
    playhead_interp: f64,
    /// The single-slot lyrics cache for the now-playing track (an off-thread fetch
    /// kicked on every track change). The lyrics surfaces read it; `None`-slot means
    /// loading, absent, or nothing playing. See [`crate::lyrics::LyricsCache`].
    lyrics: crate::lyrics::LyricsCache,
    /// The lyrics auto-scroll, stepped by hand (backend ticks commit with `tx.instant()`,
    /// which snaps rune's own scroll glide, so we animate it ourselves like the Now
    /// Playing crossfade). `lyrics_scroll_y` is the current offset; the view stashes the
    /// offset that centres the active line in `lyrics_target_y` (a `Cell`, written from
    /// the pure view) and `lyrics_scroll_poll` springs the former toward it each frame.
    /// `lyrics_scroll_primed` is cleared on a track change / leaving the surface so the
    /// first frame snaps instead of gliding from a stale position.
    lyrics_scroll_y: f32,
    lyrics_target_y: std::cell::Cell<f32>,
    lyrics_scroll_primed: bool,
    /// The active lyric line the scroll poll last saw, so it re-renders the lyric list
    /// ONLY when the active line changes (for the highlight + a fresh centre target),
    /// not every frame. The scroll glide itself only repaints (cheap `scroll_to_y`), so
    /// forcing a full rebuild per frame is what made the animation stutter.
    lyrics_active: Option<usize>,
    /// Whether the lyrics auto-scroll (follow the active line). A manual wheel/scroll
    /// PAUSES it (so it stops yanking back to the active line while you read ahead);
    /// clicking a lyric line resumes it (and a track change). See `lyrics_scroll_poll`.
    lyrics_autoscroll: bool,
    /// The lyric line the pointer is currently over (tracked via each line's
    /// `on_hover_change`), so the view can brighten it by opacity. `None` when not
    /// hovering any line.
    lyrics_hovered: Option<usize>,
    /// The custom cover the pointer is currently over, so it (and only it) animates on hover.
    /// Keyed by the cover's on-disk path, unique per cover across every surface.
    hovered_cover: Option<std::path::PathBuf>,
    /// A user sync nudge (milliseconds) added to the playhead when picking the active
    /// lyric line, so a `.lrc` timed to a different master than this file can be pulled
    /// into alignment live (`+` leads / earlier, `-` lags / later, `0` resets, on the
    /// lyrics page). Positive = lyrics appear sooner. See `views::lyrics::active_line`.
    lyrics_nudge_ms: i32,
    /// Whether the sync popover's offset value is being typed, and the edit buffer
    /// (mirrors `eq_edit`/`eq_edit_buf`): double-clicking the value opens it, Enter or
    /// blur commits the parsed seconds via `commit_lyrics_sync`.
    lyrics_sync_editing: bool,
    lyrics_sync_buf: rune::TextEdit,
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
    /// "Previously played": the context tracks BEHIND the current position, OLDEST-first,
    /// `(track_id, natural position)`, from the backend's `Event::Queue` (projected from position,
    /// so it un-greys on rewind). Rendered greyed as the Now Playing page's "Previously played"
    /// band; clicking a row sends `Command::Goto(pos)` to rewind to it. Empty elsewhere.
    previously_played: Vec<(u32, u32)>,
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
    /// A back-nav wants the just-remounted list re-scrolled to `.1`; `.2` is a frame
    /// budget so the clamp case (the list shrank) can never poll forever. Set by
    /// `go_back`, flushed by `scroll_restore_poll`.
    pending_scroll_restore: Option<(&'static str, f32, u8)>,
    /// Artist-page Discography view mode (ephemeral): `false` = album-card grid
    /// (default), `true` = compact row list. Toggled by the grid/list buttons.
    discography_list: bool,
    /// The Genres GRID search box: filters the genre tiles by name. Persists across
    /// navigation so returning to the list restores it (the sticky-search contract).
    /// A SEPARATE field from [`State::genre_detail_search`] so the list's query never
    /// crosses into a genre's track search; mirrors `album_search`/`artist_search`,
    /// where each grid owns its own field.
    genre_search: rune::TextEdit,
    /// The genre-DETAIL track search box (ephemeral): filters the OPEN genre's track
    /// list. Reset on every [`navigate_to`]/[`go_back`] so it never carries over from
    /// the genres list, nor from one genre's tracks to another's.
    genre_detail_search: rune::TextEdit,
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
    /// Whether the Settings → Updates release notes are expanded past the first few
    /// lines (toggled by their Show more/less link). Reset when a new update check runs.
    update_notes_expanded: bool,
    /// Which Settings category the content pane shows (ephemeral; defaults to
    /// `Appearance`). Switched by the settings page's own category rail.
    settings_tab: SettingsTab,
    /// Selected theme (persisted): `system` | `day` | `night` | a custom id.
    active_theme: String,
    /// User-created themes, loaded from `<config>/soul-audio-player/themes/*.json`.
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
    /// Which artist credits the Artists list groups by (Roon-style Main / Performers /
    /// All-credits). Persisted (Settings -> Appearance); folded into
    /// [`State::artists_fingerprint`] so every artist memo (grid, discography, search)
    /// invalidates when it changes.
    artist_credit_view: config::ArtistCreditView,
    /// Settings -> Behavior: when the window is closed, keep running in the system tray
    /// (still playing) instead of quitting. Persisted; drives [`close_action`] in `on_close`.
    minimize_to_tray: bool,
    /// Settings -> Music Data: after the queue ends, autoplay a radio of similar tracks.
    /// Persisted; opt-in (default off), see ADR 0001.
    radio_autoplay: bool,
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
    /// Set when a `TrackLoudnessAnalyzed` event arrives; a later Tick re-fetches the library
    /// so the loudness/DR column fills in, coalescing a sweep's event burst.
    loudness_dirty: bool,
    /// When the library was last re-fetched for loudness. A full sweep keeps `loudness_dirty`
    /// set every tick, so the re-fetch (an O(library) `views_by` + re-group) is THROTTLED to a
    /// few Hz against this, not run at the full 8 Hz tick rate during the whole sweep.
    loudness_last_refresh: Option<std::time::Instant>,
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
    /// Whether an animated-GIF cover is being re-encoded on a background worker (kicked off by the
    /// crop dialog's "Set cover"). While true the dialog shows a processing spinner and disables its
    /// buttons; cleared when the worker lands (or fails to land) the cover. See
    /// [`views::artwork_crop::confirm`].
    artwork_crop_busy: bool,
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
    /// The last local root whose scan state could NOT be persisted to disk (from the
    /// host's [`Event::LibraryStateNotSaved`]): the root kept its last saved library,
    /// but its newest scan was not written, so a restart would lose it. Drives a
    /// bottom-right toast so the failure is visible, not just logged. Same one-shot
    /// lifecycle as [`identity_rebuilt_notice`](Self::identity_rebuilt_notice): the event
    /// lands just before the completing [`apply_watch`], which keeps it (via
    /// [`save_failed_pending`](Self::save_failed_pending)) for that scan then clears it on
    /// the next clean one. Global, not per-root: concurrent multi-root failures show the
    /// last name (harmless, the log carries every root).
    save_failed_notice: Option<PathBuf>,
    /// Set alongside [`save_failed_notice`](Self::save_failed_notice) by the same event and
    /// consumed by the next [`apply_watch`] so the notice survives the apply that follows
    /// the event (events land before it), then clears on the next scan with no failure.
    save_failed_pending: bool,
    /// Keys (a source's `path`/url string) of unavailable-source toasts the user has
    /// dismissed, so a known-offline source stays silenced. Pruned on each
    /// [`apply_watch`] to only still-unavailable sources, so a source that recovers and
    /// later fails again re-raises its toast rather than staying silenced forever.
    source_toast_dismissed: std::collections::HashSet<String>,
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
    /// The local source ROOT paths currently mid-scan, so each Sources row shows its
    /// OWN "Scanning…" state (not just the one global title-bar widget): set when a
    /// scan is kicked off for them (a fresh add, a rescan, an enable toggle) and
    /// cleared on the completing [`apply_watch`] (or an error). The global
    /// `scan_progress` carries the aggregate count; this says WHICH sources it covers.
    scanning_sources: Vec<PathBuf>,
    /// Free-running phase (seconds) advancing while `scan_progress` is `Some`, driven
    /// by the per-frame poll; the activity icon's pulse is a function of it.
    scan_anim: f32,
    /// The chosen output device (persisted), rendered by Settings → Output;
    /// `None` = follow the system default. Applies to the next playback session.
    output_device: Option<String>,
    /// The live active device from the backend, distinct from the user's pinned
    /// `output_device`: reflects both a manual pick AND a follow-default auto-switch,
    /// refreshed every tick from [`soul_player_host::PlayerHandle::output_device`].
    /// `None` = the system default is in effect.
    output_device_active: Option<String>,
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
    /// Whether **exclusive** (bit-perfect) output is requested (persisted), rendered
    /// as a toggle in Settings → Output. Applies to the next playback session; the
    /// device may fall back to shared if it can't open exclusive (reflected live in
    /// the signal path's Exclusive stage).
    exclusive: bool,
    /// Whether **strict** exclusive (exclusive-or-stop) is requested (persisted). With
    /// `exclusive`, the next session won't fall back to shared if exclusive can't open,
    /// playback stops instead (the purist stance). Only meaningful when `exclusive`.
    exclusive_strict: bool,
    /// Whether playback follows the OS default output device when it changes
    /// (persisted), rendered as a toggle in Settings -> Output. Off by default;
    /// applies to shared output only, a pinned exclusive device is never
    /// retargeted (see `soul_player_host::PlayerHandle::set_follow_default`).
    follow_default: bool,
    /// ReplayGain normalization mode (persisted), toggled by Settings → ReplayGain
    /// and the signal-path chip; `Off` = no normalization, `Auto` = the single "on"
    /// mode (album gain on album playback, track gain on shuffle).
    replaygain_mode: ReplayGainMode,
    /// The non-`Off` mode the on/off toggle restores when flipped back on. Always
    /// `Auto` now (the single on-mode), kept as a field so the signal-path toggle's
    /// generic off/on logic is unchanged. Session-only, seeded from the loaded mode.
    rg_mode_last_on: ReplayGainMode,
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
    /// Hash of the loaded track's last-pushed title/artist/album, so a Fix-Tags edit to
    /// the CURRENTLY playing track (same id) re-pushes its metadata to the OS session
    /// instead of leaving the stale title until the next track.
    media_last_meta_rev: u64,
    media_last_push: Option<std::time::Instant>,
    /// Last now-playing id / play-state reflected in the system-tray menu (its header +
    /// Play/Pause label), so a tray refresh only rebuilds the native menu on a real change.
    /// No tray on macOS, so these do not exist there (the refresh is `cfg`-gated to match).
    #[cfg(not(target_os = "macos"))]
    tray_last_id: Option<u32>,
    #[cfg(not(target_os = "macos"))]
    tray_last_playing: bool,
    /// The title last pushed to the tray, so a Fix-Tags edit to the CURRENTLY playing
    /// track (same id) refreshes the tray menu/tooltip instead of leaving a stale title.
    #[cfg(not(target_os = "macos"))]
    tray_last_title: Option<String>,
    /// The core-backed `soul-audio-media::MediaStore` wrapper (`media::MediaCache`): covers,
    /// artists, generated, custom images AND the album-scans gallery resolve through it.
    /// Wired with the app's `Waker` in `setup_art`, rebound on every library swap, and pumped
    /// each frame (`view`) so a decode that lands while the app is idle still appears. A later
    /// step renames this field to `media` and drops the `V2` suffixes crate-wide.
    media: media::MediaCache,
    /// The open fullscreen scans viewer (`None` = closed), opened from a grid cell
    /// (`open_scans_viewer`). The overlay compositing + keyboard navigation land in
    /// Task 5; the grid's cell `on_press` already routes here (writes it), but nothing
    /// reads it until the Task 5 overlay composites from it.
    #[allow(dead_code)] // read by the Task 5 fullscreen viewer overlay
    scans_viewer: Option<ScansViewer>,
    /// Pan offset captured at the start of a scans-viewer pan drag, so each `Move` sets
    /// `ScansViewer::pan` to this plus the gesture's cumulative travel. Transient, not persisted.
    scans_pan_start: [f32; 2],
    /// The hero cover shown FULL-SCREEN (`views::cover_viewer`), set by a press on a real
    /// album/artist/playlist cover; `None` = closed. Holds the same `HeroArt` the hero
    /// drew, re-rendered large over a dim backdrop.
    cover_viewer: Option<views::detail_page::HeroArt>,
    /// The content pane's laid-out device-independent width, cached each frame from
    /// `cx.layout_size("content")` so render-only sections off the `cx` path (the album
    /// Scans grid, via [`State::content_pane_w`]) can size their responsive flow without
    /// a `Cx`. Interior-mutable (set through `&State` in `content_pane`); previous-frame
    /// layout, like the zoom wrapper, so the first frame uses the stored default.
    content_pane_w_px: std::cell::Cell<f32>,
    /// Settings → Updates: the update flow's status and its two switches (see
    /// `updater`). Fed by the background schedule and the page's buttons.
    update: updater::UpdateUi,
    /// The dev-only hardware device manager slice (see `devices`): the connected
    /// Soul Audio device, if any, fed by a background USB hotplug watch. Stays
    /// `Disconnected` unless `devices::enabled()`.
    devices: devices::DevicesState,
    /// Whether the device manager dialog is open (toggled by the dev-only Device
    /// button next to the Settings gear). Dismissed by an outside press or Escape.
    devices_open: bool,
    /// The firmware-update check for the connected device, run when the dialog
    /// opens (see `devices::check_update`).
    firmware_update: devices::FirmwareCheck,
    /// The firmware-flash (DFU update) progress; `Idle` until a flash is started
    /// (see `devices::flash_firmware`).
    flash: devices::FlashState,
    /// The library-import progress; `Idle` until an import is started (see
    /// `devices::import_library`).
    import: devices::ImportState,
    /// Albums (by `TrackView::album_key`) checked in the device-import checklist.
    import_selection: std::collections::BTreeSet<u32>,
    /// The device-import checklist's search box (filters albums by album/artist/title).
    import_search: rune::TextEdit,
    /// Which axis the device-import checklist groups by: albums or artists.
    import_axis: devices::ImportAxis,
    /// The device sync preview (new vs already-present) for the current selection;
    /// `Idle` until the user runs a device check, reset when the selection changes.
    import_diff: devices::DiffState,
    /// Whether a device import also writes the user's playlists as `.m3u8` (dev import).
    import_playlists: bool,
    /// Whether a device import mirrors: after copying, removes previously-imported files
    /// (tracked in the device's import manifest) no longer in the selection. Destructive
    /// but scoped to files the importer itself placed; never the user's own files.
    import_mirror: bool,
    /// Whether a device import also writes the player's EQ/DSP profiles to the device
    /// (as the shared `soul-audio-dsp` portable JSON the firmware reads).
    import_dsp: bool,
    /// The SD-format (#37) state: idle, arming the typed confirmation, the elevated
    /// format running, or its result.
    format: devices::FormatState,
    /// The drive-letter the user types to confirm a destructive SD format.
    format_confirm: rune::TextEdit,
    /// Which device-dialog tab is showing (Info / Manage).
    devices_tab: devices::DeviceTab,
    /// Settings → Appearance (dev builds): hide the dev-only Device button from the
    /// sidebar. Persisted; the button renders only when `devices::enabled()` and this
    /// is false. Does not affect the background watch, only the button's visibility.
    hide_device_manager: bool,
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
    /// The Metadata Manager's "Fix Tags" modal search field: a live text filter
    /// over the review grid (matched against each candidate's label + guessed
    /// values). Lives here, not in `metadata_mgr`, because `rune::TextEdit` is
    /// not `Clone`/`PartialEq` (which that slice derives); the slice's filter
    /// logic reads this as a query string. Cleared when the modal opens.
    pub(crate) metadata_search: rune::TextEdit,
    /// (All tracks) the in-progress text for the cell being edited inline, if
    /// any (`metadata_mgr.editing` says which cell). On State for the same reason
    /// as `metadata_search`: `rune::TextEdit` is not `Clone`/`PartialEq`.
    pub(crate) metadata_edit_buf: rune::TextEdit,
    /// (All tracks) the value typed into the bulk "Set field" bar, applied to every
    /// selected track at once. On State for the same reason as `metadata_search`.
    pub(crate) metadata_bulk_buf: rune::TextEdit,
    /// (All tracks) the "add a value" draft for the multi-value token field
    /// (artists / genres), and which `(audio_key, field)` token field it belongs
    /// to. Kept separate from `metadata_edit_buf` (the inline scalar cell) because
    /// a token add APPENDS a chip rather than replacing the whole value.
    pub(crate) metadata_token_buf: rune::TextEdit,
    pub(crate) metadata_token_target: Option<(u64, crate::metadata_manager::UiField)>,
    /// (All tracks) the search text in the genre multi-select popover. Which
    /// track's genre combo is open is held by `open_dropdown` (keyed
    /// `meta-genre-<audio_key>`); this is its live filter query.
    pub(crate) metadata_combo_query: rune::TextEdit,
    /// (All tracks) the album group header being renamed inline, as the library
    /// indices it spans; committing writes the new Album to every one. `None` when
    /// no group header is being edited. Reuses `metadata_edit_buf` for the text.
    pub(crate) metadata_group_edit: Option<std::rc::Rc<[usize]>>,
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
    /// Now Playing cover/backdrop crossfade, driven MANUALLY from the poll clock (rune's
    /// spring/`.transition` animations can't survive the `tx.instant()` every backend event
    /// commits with, see `spectrum_poll`). `np_cover_shown` is the settled cover id; when
    /// `now_playing_id` changes the poll moves the old one to `np_cover_prev` and runs
    /// `np_cover_fade` 0->1. The page renders the new cover under the old one (which fades out) and
    /// lerps the backdrop colours by the same eased progress.
    np_cover_shown: Option<u32>,
    np_cover_prev: Option<u32>,
    np_cover_fade: f32,
    /// Whether the INCOMING cover (`np_cover_shown`) already has a decoded tier to show, set each
    /// render by the view. The track crossfade holds (keeps the old cover fully opaque on top)
    /// until this is true, so the outgoing cover never fades out into a not-yet-decoded (dark) new
    /// one. Read by the poll's `tick_np_crossfade`.
    np_cover_ready: std::cell::Cell<bool>,
    /// Seconds the track crossfade has held waiting for the incoming cover, so it releases rather
    /// than holding (and waking) forever if a cover's art never decodes.
    np_cover_wait: f32,
    /// The hero's blur-up sharpen progress (0 = the soft low-res tier only, 1 = the sharp high-res
    /// tier fully faded in OVER it). Poll-driven (rune animates only input-caused commits, and a
    /// decode landing is a wake), reset to 0 on a track change so each new cover blurs in from its
    /// low-res tier. Advanced by `tick_np_crossfade` while `np_sharp_ready` is set.
    np_sharp: f32,
    /// Whether the hero's SHARP (requested high) tier is decoded and present, set each render by the
    /// view. The poll advances `np_sharp` only while this is true (so the sharpen fades in exactly as
    /// the high-res tier lands, not before).
    np_sharp_ready: std::cell::Cell<bool>,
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
    /// The Home page's re-roll seed: every pick the page draws (the album preview
    /// grid's sampling, and the Random / crate-digging picks) is a pure function of
    /// `(home_seed, library)`. Advanced by [`refresh_home_all`] (the Home page's
    /// single global refresh control) and once per library change (see
    /// `reapply_sort`), so a rescan re-rolls the picks.
    home_seed: u64,
    /// The Home page's memoized pick layer: `(fingerprint, seed, picks)`, mirrors
    /// [`albums_cache`](Self::albums_cache)'s shape. See [`State::home_picks`] /
    /// [`HomePicks`]: a re-render reads the same `(library_fingerprint, home_seed)`
    /// and gets back the SAME `Rc<HomePicks>` rather than resampling, so the pick
    /// layer's cost is paid once per change, not every frame.
    home_picks_cache: std::cell::RefCell<Option<(u64, u64, std::rc::Rc<HomePicks>)>>,
    /// The Home genre-discovery section's own re-roll seed (Task 2): a separate
    /// field from [`home_seed`](Self::home_seed) so its ~3-minute auto-rotate (see
    /// `Event::Tick`) never disturbs the crate-digging / featured-band picks; the
    /// Home page's global manual refresh ([`refresh_home_all`]) advances both at once.
    home_genre_seed: u64,
    /// When the genre-discovery seed was last stamped (Task 2); `None` until the
    /// first `Tick`, which stamps the clock WITHOUT rotating (nothing to compare
    /// against yet). A later `Tick` past the ~3-minute interval rotates
    /// `home_genre_seed` and re-stamps.
    home_genre_last_refresh: Option<std::time::Instant>,
    /// The Home genre-discovery pick, memoized by `(library_fingerprint,
    /// home_genre_seed)`, mirroring [`home_picks_cache`](Self::home_picks_cache). See
    /// [`State::home_genre_pick`] / [`GenreDiscovery`].
    home_genre_cache: std::cell::RefCell<Option<(u64, u64, std::rc::Rc<GenreDiscovery>)>>,
    /// The radio-continuation re-roll seed (ADR 0001): the splitmix seed
    /// [`radio_batch`](Self::radio_batch) samples a batch with. Advanced each time a
    /// batch starts so the next reseed differs. Seeded per launch from boot entropy
    /// like [`home_seed`](Self::home_seed); the fixed `State::new` default keeps
    /// tests deterministic.
    radio_seed: u64,
    /// The track ids of the radio batch we most recently generated, as a SET, so
    /// the [`Event::Queue`] echo that follows a `PlayContext` can recognise the
    /// live context as our radio by MEMBERSHIP. The backend's `context_ids` is the
    /// upcoming context EXCLUDING the now-playing track, shuffle-reordered and
    /// capped, so it is never an ordered copy of the batch; it is always a subset
    /// of it. `None` until a radio starts.
    radio_context: Option<std::collections::HashSet<u32>>,
    /// Whether a radio session is LIVE: set when a radio starts (see
    /// [`maybe_start_radio`](Self::maybe_start_radio)) and cleared in the
    /// `Event::Queue` arm once the generated set no longer intersects the live
    /// queue (the user played a different album/playlist, or stopped the radio).
    /// A durable session signal, NOT a context-band membership check: once the
    /// top-up fills the manual band with appended radio tracks the context band
    /// alone no longer identifies the radio, but this still does. It gates the
    /// infinite top-up so refills only ever extend the radio's own session,
    /// never a user-curated queue (ADR 0001).
    radio_session: bool,
    /// Per-track "why this is in the radio" reason (id -> a short, already
    /// localized phrase like "similar to Radiohead"), populated on the initial
    /// batch and every top-up. The queue radio badge reads it by resolved id for
    /// its hover tooltip. Only ever holds entries for the radio's own tracks.
    radio_reasons: std::collections::HashMap<u32, String>,
    /// The track id an explicit new-context start ([`play_context`](State::play_context))
    /// is waiting to see go live, while that is pending. `maybe_start_radio` holds off
    /// whenever this is `Some`, so the context swap's transient Playing -> Stopped tick
    /// (read against the OLD end-of-context snapshot) can't be mistaken for the queue
    /// ending and start a radio from the context the user just left. Cleared once
    /// `now_playing_id` reaches it (the swap completed).
    radio_suppress_start: Option<u32>,
    /// The context a radio CONTINUED from, in natural play order, so Prev at the radio's
    /// head can return to it: the album/playlist the queue was on when the radio took over
    /// (auto-continue or Next-at-end), or the seed a "Start radio" acted on. Prev on the
    /// Whether the backend has a context PARKED under this radio (the album/playlist the radio
    /// continued from), i.e. `Command::PlayRadio` parked something that `Command::ReturnFromRadio`
    /// can restore. Gates Prev-at-the-radio-head (see [`at_radio_head`](Self::at_radio_head));
    /// the backend owns the parked snapshot (position + prev-history), so the app only tracks
    /// that one IS parked. Cleared on return (consumed) or any plain new-context start.
    radio_parked: bool,
    /// The CURRENT (or just-left) radio's ordered batch, so the toggle can re-enter the SAME
    /// radio: after Prev returns to the album, Next at its end replays THIS batch rather than
    /// generating a different radio. Set whenever a radio starts; cleared by a plain new-context
    /// start. Empty = none.
    radio_order: Vec<u32>,
}

/// The current Unix time in whole seconds, clamped to `0` if the system clock
/// reads before the epoch. The listening-history engine is clockless (pure,
/// `no_std`); this is the one place the app stamps it.
fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl State {
    fn new(host: PlayerHandle) -> Self {
        let library = host.views();
        // Load user-created playlists from the on-disk store (empty store if none
        // exist yet, or the folder hasn't been created).
        let playlists = playlists::PlaylistStore::load();
        // Load the per-album "hidden from album" set from its own on-disk store
        // (empty if nothing has been hidden yet).
        let hidden = hidden::HiddenStore::load();
        // Load the persisted listening-history log (if any), pruning anything
        // older than the configured retention window. Disabled by default
        // (opt-in via Settings -> Music Data); a disabled store is inert.
        let history = history::HistoryStore::load(
            config::load_history_enabled(),
            Self::history_retention_cutoff(&config::load_history_retention(), now_unix_secs()),
        );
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
        // Seed the live active device from the host's config, read back before `host`
        // moves into the struct literal below; the per-tick refresh in `apply` keeps
        // this current as the pump switches (manual pick or follow-default).
        let output_device_active = host.output_device();
        // Restore the persisted ReplayGain choice (defaults: Off, 0 dB); main()
        // has already pushed the same value to the host before the first spawn.
        let (replaygain_mode, _) = config::load_replaygain();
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
            artist_name_index_cache: std::cell::RefCell::new(None),
            artist_fallback_cache: std::cell::RefCell::new(None),
            genres_cache: std::cell::RefCell::new(None),
            artist_discography_cache: std::cell::RefCell::new(None),
            artist_discography_classified_cache: std::cell::RefCell::new(None),
            album_page_cache: std::cell::RefCell::new(None),
            scan_model_cache: std::cell::RefCell::new(None),
            scan_model_async_cache: std::cell::RefCell::new(None),
            scan_revalidated: std::cell::Cell::new(false),
            library_arc_cache: std::cell::RefCell::new(None),
            warmer: warm::Warmer::new(),
            track_index_cache: std::cell::RefCell::new(None),
            visible_tracks_cache: std::cell::RefCell::new(None),
            tracks_warm_fp: std::cell::Cell::new(None),
            tracks_skeleton_shown_for: std::cell::Cell::new(None),
            recently_played_cache: std::cell::RefCell::new(None),
            visible_genre_tracks_cache: std::cell::RefCell::new(None),
            visible_albums_cache: std::cell::RefCell::new(None),
            album_genre_set_cache: std::cell::RefCell::new(None),
            needs_review_count_cache: std::cell::RefCell::new(None),
            metadata_rows_cache: std::cell::RefCell::new(None),
            visible_artists_cache: std::cell::RefCell::new(None),
            visible_genres_cache: std::cell::RefCell::new(None),
            resolved_playlist_cache: std::cell::RefCell::new(None),
            playlist_cover_cache: std::cell::RefCell::new(None),
            playlists,
            hidden,
            metadata_mgr: metadata_manager::MetadataManager {
                dest: config::load_metadata_default_dest(),
                ..metadata_manager::MetadataManager::default()
            },
            metadata_apply_gen: 0,
            metadata_cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            metadata_default_dest: config::load_metadata_default_dest(),
            metadata_embed_backup: config::load_metadata_embed_backup(),
            metadata_fill_only: false,
            playlist_new_buf: rune::TextEdit::new(""),
            playlist_search: rune::TextEdit::new(""),
            playlists_adding: false,
            playlist_renaming: None,
            playlist_rename_buf: rune::TextEdit::new(""),
            playlist_desc_buf: rune::TextEdit::new(""),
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
            history,
            history_clear_confirm: false,
            playhead_interp: 0.0,
            lyrics: crate::lyrics::LyricsCache::default(),
            lyrics_scroll_y: 0.0,
            lyrics_target_y: std::cell::Cell::new(0.0),
            lyrics_scroll_primed: false,
            lyrics_active: None,
            lyrics_autoscroll: true,
            lyrics_hovered: None,
            hovered_cover: None,
            lyrics_nudge_ms: 0,
            lyrics_sync_editing: false,
            lyrics_sync_buf: rune::TextEdit::new(""),
            maximized: false,
            play_state: PlayState::Stopped,
            volume: 1.0,
            muted: false,
            shuffle: false,
            repeat: RepeatMode::Off,
            up_next: Vec::new(),
            previously_played: Vec::new(),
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
            pending_scroll_restore: None,
            discography_list: false,
            genre_search: rune::TextEdit::new(""),
            genre_detail_search: rune::TextEdit::new(""),
            album_search: rune::TextEdit::new(""),
            albums_filters_open: false,
            tracks_sort_open: false,
            album_genre_filter: std::collections::BTreeSet::new(),
            artist_search: rune::TextEdit::new(""),
            artist_top_expanded: false,
            update_notes_expanded: false,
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
            artist_credit_view: config::load_artist_credit_view(),
            minimize_to_tray: config::load_minimize_to_tray(),
            radio_autoplay: config::load_radio_autoplay(),
            tray_hint_seen: config::load_tray_hint_seen(),
            tray_hint_pending: false,
            update_toast_dismissed: None,
            sort_axis: BrowseAxis::ArtistAlbumTrack,
            loudness_sort: None,
            loudness_dirty: false,
            loudness_last_refresh: None,
            analysis_pending: 0,
            sources,
            remote_health_refreshing: false,
            artwork_crop_busy: false,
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
            save_failed_notice: None,
            save_failed_pending: false,
            source_toast_dismissed: std::collections::HashSet::new(),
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
            scanning_sources: Vec::new(),
            scan_anim: 0.0,
            indexing_mode: IndexingMode::from_config(&config::load_indexing_mode()),
            loudness_mode: LoudnessAnalysisMode::from_config(&config::load_loudness_analysis()),
            // Restore the persisted device choice (None = system default); the
            // enumerated list came from `host` just above.
            output_device: config::load_output_device(),
            output_device_active,
            output_devices,
            // Cleared when the first off-thread enumeration lands (see the device-refresh
            // loop in `main`); until then the picker shows a "scanning" row.
            output_devices_loading: true,
            output_transports: Default::default(),
            pending_open: Vec::new(),
            startup_scan_pending: false,
            exclusive: config::load_output_exclusive(),
            exclusive_strict: config::load_output_exclusive_strict(),
            follow_default: config::load_output_follow_default(),
            replaygain_mode,
            rg_mode_last_on: if replaygain_mode == ReplayGainMode::Off {
                ReplayGainMode::Auto
            } else {
                replaygain_mode
            },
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
            media_last_meta_rev: 0,
            media_last_push: None,
            #[cfg(not(target_os = "macos"))]
            tray_last_id: None,
            #[cfg(not(target_os = "macos"))]
            tray_last_playing: false,
            #[cfg(not(target_os = "macos"))]
            tray_last_title: None,
            media: media::MediaCache::new(),
            scans_viewer: None,
            scans_pan_start: [0.0, 0.0],
            cover_viewer: None,
            // A sane desktop default until the first layout measures the real pane.
            content_pane_w_px: std::cell::Cell::new(900.0),
            update: updater::UpdateUi::load(),
            devices: devices::DevicesState::default(),
            devices_open: false,
            firmware_update: devices::FirmwareCheck::default(),
            flash: devices::FlashState::default(),
            import: devices::ImportState::default(),
            import_selection: std::collections::BTreeSet::new(),
            import_search: rune::TextEdit::new(""),
            import_axis: devices::ImportAxis::default(),
            import_diff: devices::DiffState::default(),
            import_playlists: false,
            import_mirror: false,
            import_dsp: false,
            format: devices::FormatState::default(),
            format_confirm: rune::TextEdit::new(""),
            devices_tab: devices::DeviceTab::default(),
            hide_device_manager: config::load_hide_device_manager(),
            // Set from `logging::begin_session()` in `main`; `false` in tests.
            crashed_last_session: false,
            move_offer: None,
            rosetta_offer: false,
            uninstall_confirm: false,
            library_search: rune::TextEdit::new(""),
            metadata_search: rune::TextEdit::new(""),
            metadata_edit_buf: rune::TextEdit::new(""),
            metadata_bulk_buf: rune::TextEdit::new(""),
            metadata_token_buf: rune::TextEdit::new(""),
            metadata_token_target: None,
            metadata_combo_query: rune::TextEdit::new(""),
            metadata_group_edit: None,
            sidebar_width,
            sidebar_collapsed,
            ui_zoom: sane_zoom(config::load_ui_zoom()),
            // The menu is the mobile home view; a nav tap flips this true.
            mobile_show_content: false,
            nav_hidden: config::load_nav_hidden(),
            nav_reveal: std::collections::HashMap::new(),
            albums_filters_reveal: 0.0,
            reveal_clock: 0.0,
            np_cover_shown: None,
            np_cover_prev: None,
            np_cover_fade: 1.0,
            np_cover_ready: std::cell::Cell::new(false),
            np_cover_wait: 0.0,
            np_sharp: 1.0,
            np_sharp_ready: std::cell::Cell::new(false),
            locale_pref,
            open_dropdown: None,
            dragging_slider: None,
            scrub_secs: None,
            home_seed: crate::views::home::HOME_SEED_STEP,
            home_picks_cache: std::cell::RefCell::new(None),
            home_genre_seed: crate::views::home::HOME_SEED_STEP,
            home_genre_last_refresh: None,
            home_genre_cache: std::cell::RefCell::new(None),
            radio_seed: crate::views::home::HOME_SEED_STEP,
            radio_context: None,
            radio_session: false,
            radio_reasons: std::collections::HashMap::new(),
            radio_suppress_start: None,
            radio_parked: false,
            radio_order: Vec::new(),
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

    /// The Home page's current re-roll seed, read by [`State::home_picks`] and the
    /// pick functions in [`views::home`]. Advanced by [`refresh_home_all`] (the
    /// global refresh control) and once per library change (see `reapply_sort`).
    pub(crate) fn home_seed(&self) -> u64 {
        self.home_seed
    }

    /// A cheap fingerprint of the current library that changes whenever the set,
    /// ORDER, or per-track LOUDNESS of tracks changes, used to invalidate the
    /// grouping / `library_arc` caches. Samples ~16 tracks at even strides plus the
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
        // A metadata write (overlay/embed Apply) bumps this, so every grouping
        // memo rebuilds even when the change touches only a few tracks that the
        // track sampling below would otherwise skip.
        self.metadata_apply_gen.hash(&mut h);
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

    /// Like [`library_fingerprint`](Self::library_fingerprint) but WITHOUT the loudness term: a
    /// fingerprint of the library's STRUCTURE (length + sampled id + album key) that is stable
    /// across a background loudness/DR sweep, which only lands `loudness.dr` values. Gates the
    /// cold-Tracks skeleton so the sweep (which moves the full fingerprint ~2.5 Hz) never
    /// re-triggers the skeleton while the page is open; only a genuine library change (launch,
    /// rescan, add/remove source) moves it.
    pub(crate) fn structural_fingerprint(&self) -> u64 {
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
                lib[i].album_key.hash(&mut h);
                i += step;
            }
            lib[n - 1].id.hash(&mut h);
            lib[n - 1].album_key.hash(&mut h);
        }
        h.finish()
    }

    /// Whether a scan (a fresh source add, a rescan, a streaming fill) is in flight. While one is,
    /// the Tracks page shows its real (progressively-growing) rows rather than a cold skeleton, so
    /// the streaming partials stay visible instead of being hidden behind placeholder tiles.
    pub(crate) fn tracks_scan_in_flight(&self) -> bool {
        self.scan_progress.is_some() || !self.scanning_sources.is_empty()
    }

    /// Whether the Tracks landing page should paint its real rows (`true`) or a cheap cold-load
    /// skeleton (`false`). Real when the library is empty (the page shows its own empty state),
    /// while a scan streams partials, or once the real rows have painted for the current
    /// [`structural_fingerprint`](Self::structural_fingerprint). On a cold result it records that
    /// the skeleton is being shown (via interior mutability through `&self`, like the memo caches)
    /// so [`settle_tracks_skeleton`](Self::settle_tracks_skeleton) can later flip it to real.
    pub(crate) fn tracks_body_ready(&self) -> bool {
        // Unwired warmer = headless test / command handler: build the real rows synchronously, as
        // the browse-grid skeletons do when the warmer is not wired, so only the running app (and
        // the benches) take the cold skeleton path. Empty library shows its own empty state; a scan
        // keeps the streaming partials visible. A client-side loudness sort re-orders the library
        // every sweep tick (so the structural fingerprint, sampled by position, moves ~2.5 Hz) -
        // suppress the skeleton then so it never flashes; it is a non-default session toggle, off
        // on launch where the cold skeleton matters.
        if !self.warmer.is_wired()
            || self.library.is_empty()
            || self.tracks_scan_in_flight()
            || self.loudness_sort.is_some()
        {
            return true;
        }
        let fp = self.structural_fingerprint();
        if self.tracks_warm_fp.get() == Some(fp) {
            return true;
        }
        self.tracks_skeleton_shown_for.set(Some(fp));
        false
    }

    /// Advance the cold-Tracks skeleton toward the real rows, called each frame from the poll
    /// while on the Tracks route. Returns whether the page still needs another frame (so the poll
    /// schedules a repaint): `true` while a skeleton is pending or has just flipped to real,
    /// `false` once the real rows are warm. Flips to real only AFTER the skeleton has painted for
    /// the current structural fingerprint, so the instant skeleton is never skipped.
    pub(crate) fn settle_tracks_skeleton(&self) -> bool {
        if !self.warmer.is_wired()
            || self.library.is_empty()
            || self.tracks_scan_in_flight()
            || self.loudness_sort.is_some()
        {
            return false;
        }
        let fp = self.structural_fingerprint();
        if self.tracks_warm_fp.get() == Some(fp) {
            return false;
        }
        if self.tracks_skeleton_shown_for.get() == Some(fp) {
            self.tracks_warm_fp.set(Some(fp));
        }
        true
    }

    /// The fingerprint that keys every ARTIST memo (grid grouping, discography,
    /// search): the library fingerprint salted by the `artist_credit_view`, so switching
    /// Main/Performers/All-credits invalidates the artist caches (and schedules a
    /// distinct warm build) without disturbing the albums/genres/library caches, which
    /// stay on the plain [`library_fingerprint`]. The salt is a fixed 64-bit constant
    /// (golden-ratio bits) XOR-ed in, so the two modes never collide.
    pub(crate) fn artists_fingerprint(&self) -> u64 {
        // Salt the library fingerprint by the credit view so switching Main/Performers/
        // All-credits invalidates every artist memo. A fixed 64-bit constant (golden-ratio
        // bits) times the view's discriminant, so the three modes never collide.
        const CREDIT_VIEW_SALT: u64 = 0x9E37_79B9_7F4A_7C15;
        let discriminant = match self.artist_credit_view {
            config::ArtistCreditView::Main => 1,
            config::ArtistCreditView::Performers => 2,
            config::ArtistCreditView::AllCredits => 3,
        };
        self.library_fingerprint() ^ CREDIT_VIEW_SALT.wrapping_mul(discriminant)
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

    /// The Home page's memoized pick layer (see [`HomePicks`]), read-or-fill against
    /// `(library_fingerprint, home_seed)` exactly like [`grouped_albums`](Self::grouped_albums).
    /// On a cache MISS this builds the three bento sections' album picks ONCE and keeps
    /// them mutually DISJOINT: the crate-digging band is picked first (rediscovery-biased,
    /// steered away from recently played albums), then the featured band's fallback-big and
    /// small-random picks are sampled from the albums the crate band did NOT take, so no
    /// album is ever shown twice on the same Home render. Previously `band::featured_band`
    /// and `sections::crate_digging` each resampled (and `crate_digging` also rebuilt a
    /// `recently_played` -> album-index map) EVERY render, an O(albums) cost per frame;
    /// this pays that cost once per `(fingerprint, seed)` change instead.
    pub(crate) fn home_picks(&self) -> std::rc::Rc<HomePicks> {
        let fp = self.library_fingerprint();
        let seed = self.home_seed();
        if let Some((cfp, cseed, rc)) = self.home_picks_cache.borrow().as_ref()
            && *cfp == fp
            && *cseed == seed
        {
            return rc.clone();
        }
        note_home_pick_build();

        // How many recently played tracks the crate-digging pick steers away from.
        const RECENT_HISTORY: usize = 40;

        let albums = self.grouped_albums();
        let key_to_idx: std::collections::HashMap<u32, usize> =
            albums.iter().enumerate().map(|(i, a)| (a.key, i)).collect();
        let recent_albums: std::collections::HashSet<usize> = self
            .recently_played(RECENT_HISTORY)
            .iter()
            .filter_map(|t| key_to_idx.get(&t.album_key).copied())
            .collect();

        let crate_albums = views::home::pick::rediscover(
            seed,
            albums.len(),
            &recent_albums,
            views::home::CRATE_TILES,
        );

        let picks = std::rc::Rc::new(HomePicks { crate_albums });
        *self.home_picks_cache.borrow_mut() = Some((fp, seed, picks.clone()));
        picks
    }

    /// The Home genre-discovery section's pick (Task 2, see [`GenreDiscovery`]):
    /// read-or-fill against `(library_fingerprint, home_genre_seed)`, mirroring
    /// [`home_picks`](Self::home_picks). On a cache MISS, picks one random genre out
    /// of [`grouped_genres`](Self::grouped_genres) and up to
    /// [`views::home::GENRE_DISC_MAX`] of the albums that carry it (filtering
    /// [`grouped_albums`](Self::grouped_albums) by [`views::albums::Album::genres`]).
    /// The candidate genres EXCLUDE the importer's "Unknown Genre" sentinel (compared
    /// on the canonical, un-localized `Genre::name`, never the display label) and any
    /// genre with no matching album (a real gap: `grouped_genres` groups by a track's
    /// full multi-genre membership while `Album::genres` only aggregates each member
    /// track's single primary genre, so a genre that exists only via that multi-genre
    /// list surfaces NO album here). An empty candidate list (no genres, or only
    /// Unknown Genre / genre-less albums) yields an empty [`GenreDiscovery`], and the
    /// view renders nothing for it.
    pub(crate) fn home_genre_pick(&self) -> std::rc::Rc<GenreDiscovery> {
        let fp = self.library_fingerprint();
        let seed = self.home_genre_seed;
        if let Some((cfp, cseed, rc)) = self.home_genre_cache.borrow().as_ref()
            && *cfp == fp
            && *cseed == seed
        {
            return rc.clone();
        }
        note_home_genre_build();

        let genres = self.grouped_genres();
        let albums = self.grouped_albums();
        let candidates: Vec<&str> = genres
            .iter()
            .map(|g| g.name.as_str())
            .filter(|name| !name.is_empty() && *name != "Unknown Genre")
            .filter(|name| albums.iter().any(|a| a.genres.iter().any(|g| g == name)))
            .collect();
        let disc = if candidates.is_empty() {
            GenreDiscovery {
                genre: String::new(),
                albums: Vec::new(),
            }
        } else {
            let gi = views::home::pick::sample_indices(seed, candidates.len(), 1);
            let genre = candidates[gi[0]].to_string();
            let matching: Vec<usize> = albums
                .iter()
                .enumerate()
                .filter(|(_, a)| a.genres.iter().any(|g| g == &genre))
                .map(|(i, _)| i)
                .collect();
            let picks = views::home::pick::sample_indices(
                seed ^ 0xA1,
                matching.len(),
                views::home::GENRE_DISC_MAX,
            )
            .into_iter()
            .map(|p| matching[p])
            .collect();
            GenreDiscovery {
                genre,
                albums: picks,
            }
        };

        let rc = std::rc::Rc::new(disc);
        *self.home_genre_cache.borrow_mut() = Some((fp, seed, rc.clone()));
        rc
    }

    /// The single shared `Arc` snapshot of the library, memoized by the library fingerprint.
    /// Serves both the off-thread warm builders (`Arc` is `Send`) and the virtualized Tracks
    /// list, so there is ONE snapshot copy, not a separate `Rc` one for the UI.
    pub(crate) fn library_arc(&self) -> std::sync::Arc<[TrackView]> {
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
        // ALWAYS async, even while a scan is live: building the O(library) grouping on the
        // UI thread froze the first browse of a large library, and a live scan is exactly
        // when that first browse happens. The stale-while-revalidate below keeps a scan's
        // progress visible without that freeze. (This used to return a synchronous build
        // during a scan, which is the nav-freeze this removes.)
        self.warmer
            .ensure_albums(fp, &self.host, self.library_arc(), self.app_handle.clone());
        // Stale-while-revalidate: while the off-thread rebuild runs, show the LAST-built
        // grouping (if any) rather than a skeleton, so a CHANGING library (a streaming
        // scan that lands a new partial every tick) fills in progressively instead of
        // flashing a skeleton on every partial - a completed build would otherwise be
        // discarded the instant the next partial moves the fingerprint (`pump_warm` accepts
        // the latest completed build, so progress is kept). Only a cold first load (nothing
        // built yet) paints the skeleton.
        self.albums_cache
            .borrow()
            .as_ref()
            .map(|(_, rc)| rc.clone())
    }

    /// The artist grouping if READY, else `None` after scheduling the off-thread build
    /// (F-P1). See [`grouped_albums_ready`](Self::grouped_albums_ready).
    pub(crate) fn grouped_artists_ready(&self) -> Option<std::rc::Rc<[views::artists::Artist]>> {
        let fp = self.artists_fingerprint();
        if let Some((cfp, rc)) = self.artists_cache.borrow().as_ref()
            && *cfp == fp
        {
            return Some(rc.clone());
        }
        if !self.warmer.is_wired() {
            return Some(self.grouped_artists());
        }
        // ALWAYS async, even while a scan is live (see `grouped_albums_ready`): never build
        // the O(library) artist grouping on the UI thread, so a first browse during a scan
        // never freezes. The stale-while-revalidate below keeps scan progress visible.
        self.warmer.ensure_artists(
            fp,
            self.artist_credit_view,
            self.library_arc(),
            self.app_handle.clone(),
        );
        // Stale-while-revalidate (see `grouped_albums_ready`): show the last-built grouping
        // while the rebuild runs, so a streaming scan fills the Artists page progressively.
        self.artists_cache
            .borrow()
            .as_ref()
            .map(|(_, rc)| rc.clone())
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
                    // Accept this build if it is the CURRENT library, OR the cached grouping
                    // is already stale (not the current library). During a STREAMING scan
                    // the fingerprint moves every partial, so an exact match rarely lands in
                    // time; taking the latest completed build (while `grouped_albums_ready`
                    // shows the last one) fills the grid in progressively instead of
                    // discarding every intermediate build and only updating at the end.
                    let cur = self.library_fingerprint();
                    let stale = self
                        .albums_cache
                        .borrow()
                        .as_ref()
                        .is_none_or(|(cfp, _)| *cfp != cur);
                    if fp == cur || stale {
                        let rc: std::rc::Rc<[views::albums::Album]> = albums.into();
                        *self.albums_cache.borrow_mut() = Some((fp, rc));
                    }
                }
                warm::WarmResult::Artists { fp, artists } => {
                    let cur = self.artists_fingerprint();
                    let stale = self
                        .artists_cache
                        .borrow()
                        .as_ref()
                        .is_none_or(|(cfp, _)| *cfp != cur);
                    if fp == cur || stale {
                        let rc: std::rc::Rc<[views::artists::Artist]> = artists.into();
                        *self.artists_cache.borrow_mut() = Some((fp, rc));
                    }
                }
                warm::WarmResult::Genres { fp, genres } => {
                    let cur = self.library_fingerprint();
                    let stale = self
                        .genres_cache
                        .borrow()
                        .as_ref()
                        .is_none_or(|(cfp, _)| *cfp != cur);
                    if fp == cur || stale {
                        let rc: std::rc::Rc<[views::genres::Genre]> = genres.into();
                        *self.genres_cache.borrow_mut() = Some((fp, rc));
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
        // The tracks the user has hidden from THIS album: kept in `discs` (still
        // shown, greyed) but dropped from `play_ids`, so Play-All, a row click,
        // and auto-advance all skip them while they still play elsewhere.
        let hidden = self.album_hidden_ids(&album.identity, &album.ids);
        let play_ids: std::rc::Rc<[u32]> = discs
            .iter()
            .flat_map(|d| d.rows.iter().map(|row| row.0))
            .filter(|id| !hidden.contains(id))
            .collect();
        let total_secs = members.iter().map(|t| t.duration_secs).sum();
        let page = std::rc::Rc::new(views::albums::AlbumPage {
            album,
            discs,
            play_ids,
            hidden,
            total_secs,
        });
        *self.album_page_cache.borrow_mut() = Some((fp, r.clone(), page.clone()));
        Some(page)
    }

    /// A track's durable identity for the hidden-from-album store, captured off
    /// the host exactly as [`views::add_to_playlist::add_track_to_playlist`] does:
    /// the locator (always), the stable ref, the content audio key (the `0`
    /// untagged sentinel dropped), and the MBID. `None` when the id resolves to no
    /// locator (no library open, or it has since vanished).
    fn capture_hidden(&self, id: u32) -> Option<hidden::TrackKey> {
        let locator = self.host.locator_of(id)?;
        Some(hidden::TrackKey {
            locator,
            track_ref: self.host.persistent_ref(id),
            audio_key: self
                .host
                .audio_key(id)
                .filter(|&k| k != 0)
                .map(soul_player_host::HexU64),
            mbid: self.host.mbid(id),
        })
    }

    /// The set of `member_ids` the user has hidden from the album identified by
    /// `identity`. Takes the store's O(1) early-out when nothing is hidden for the
    /// album (the common case), so no track's identity is captured unless the
    /// album actually has hidden tracks.
    fn album_hidden_ids(
        &self,
        identity: &covers::AlbumIdentity,
        member_ids: &[u32],
    ) -> std::collections::HashSet<u32> {
        let key = hidden::album_key(identity);
        if self.hidden.is_empty_for(&key) {
            return std::collections::HashSet::new();
        }
        member_ids
            .iter()
            .copied()
            .filter(|&id| {
                self.capture_hidden(id)
                    .is_some_and(|k| self.hidden.is_hidden(&key, &k))
            })
            .collect()
    }

    /// The play context for `album` as a unit (an album card's Play / Shuffle /
    /// queue actions), with the tracks hidden from it removed, so playing the
    /// album from anywhere skips them. Returns the full member list unchanged
    /// (and allocates no set) when the album has nothing hidden.
    pub(crate) fn album_play_ids(&self, album: &views::albums::Album) -> Vec<u32> {
        let hidden = self.album_hidden_ids(&album.identity, &album.ids);
        if hidden.is_empty() {
            return album.ids.clone();
        }
        album
            .ids
            .iter()
            .copied()
            .filter(|id| !hidden.contains(id))
            .collect()
    }

    /// Hide (`hide = true`) or show (`hide = false`) track `id` within the
    /// currently open album, persisting through the store and dropping the
    /// memoized album page so the next render recomputes its `play_ids`. A no-op
    /// if no album is open or the track resolves to no durable identity. Hiding
    /// does not move the library fingerprint, so the page cache MUST be cleared
    /// here or the greyed row and the filtered play list would not appear.
    pub(crate) fn toggle_album_hidden(&mut self, id: u32, hide: bool) {
        let Some(r) = self.open_album.clone() else {
            return;
        };
        let Some(page) = self.album_page(&r) else {
            return;
        };
        let key = hidden::album_key(&page.album.identity);
        let Some(track) = self.capture_hidden(id) else {
            return;
        };
        if hide {
            self.hidden.hide(&key, &track);
        } else {
            self.hidden.show(&key, &track);
        }
        *self.album_page_cache.borrow_mut() = None;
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
    /// in `content_pane`). The whole app is zoomed via Rune's `cx.zoom`, so the measured
    /// width is already in the zoomed layout's points (the same space this off-`cx` grid
    /// lays out in); just subtract the detail pane's `space::PANE` padding on each edge.
    /// Clamped to at least one cell so a mid-resize or first-frame measurement never
    /// yields a zero/negative width. The responsive flow reflows on the real container
    /// width via flex-wrap regardless; this only sizes each cell to fill a row evenly.
    pub(crate) fn content_pane_w(&self) -> f32 {
        let outer = self.content_pane_w_px.get();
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
        let fp = self.artists_fingerprint();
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

    /// The open Artist detail page's discography CLASSIFICATION: the own/appears partition and
    /// the own-bucket (Albums / Singles&EPs / Compilations) split, as INDICES into the shared
    /// discography `Rc`, memoized by `(artists_fingerprint, artist, album-year source)`. The page
    /// otherwise re-ran the whole O(discography) partition ([`views::artists::is_album_artist_of`],
    /// each allocating a name `Vec`) and bucket split ([`views::artists::album_bucket`]) EVERY
    /// frame; this recomputes only when the library, the open artist, or the year source changes,
    /// and the page reads a cheap `Rc` clone.
    pub(crate) fn artist_discography_classified(
        &self,
        artist: &str,
        ids: &[u32],
        src: crate::config::AlbumYearSource,
    ) -> std::rc::Rc<views::artists::ClassifiedDiscography> {
        let fp = self.artists_fingerprint();
        if let Some((cfp, ca, cs, c)) = self.artist_discography_classified_cache.borrow().as_ref()
            && *cfp == fp
            && ca == artist
            && *cs == src
        {
            return c.clone();
        }
        note_artist_disco_classified_build();
        // The discography itself is memoized (this is a cache hit after the detail page's own
        // `artist_discography` call this frame); the classification holds that same `Rc`.
        let disc = self.artist_discography(artist, ids, src);
        let mut own = Vec::new();
        let mut appears = Vec::new();
        for (i, alb) in disc.iter().enumerate() {
            if views::artists::is_album_artist_of(self, alb, artist) {
                own.push(i);
            } else {
                appears.push(i);
            }
        }
        let (mut own_albums, mut own_singles, mut own_comps) = (Vec::new(), Vec::new(), Vec::new());
        for &i in &own {
            match views::artists::album_bucket(self, &disc[i]) {
                views::artists::DiscBucket::Albums => own_albums.push(i),
                views::artists::DiscBucket::SinglesEps => own_singles.push(i),
                views::artists::DiscBucket::Compilations => own_comps.push(i),
            }
        }
        let classified = std::rc::Rc::new(views::artists::ClassifiedDiscography {
            disc,
            own,
            appears,
            own_albums,
            own_singles,
            own_comps,
        });
        *self.artist_discography_classified_cache.borrow_mut() =
            Some((fp, artist.to_string(), src, classified.clone()));
        classified
    }

    /// The library grouped into artists, memoized like [`grouped_albums`].
    pub(crate) fn grouped_artists(&self) -> std::rc::Rc<[views::artists::Artist]> {
        let fp = self.artists_fingerprint();
        if let Some((cfp, rc)) = self.artists_cache.borrow().as_ref()
            && *cfp == fp
        {
            return rc.clone();
        }
        let grouped: std::rc::Rc<[views::artists::Artist]> =
            views::artists::group_artists(&self.library, self.artist_credit_view).into();
        *self.artists_cache.borrow_mut() = Some((fp, grouped.clone()));
        grouped
    }

    /// The index into [`grouped_artists`](Self::grouped_artists) of the artist whose display name
    /// is exactly `name`, or `None`. Backed by an artist-name index memoized by
    /// `artists_fingerprint` (see `artist_name_index_cache`), so a repeated exact-name lookup is
    /// O(1) rather than an O(artists) `.iter().find()` scan. Used by the Now Playing "More from
    /// artist" strip, which resolves its artist every (poll-driven, ~60 Hz) frame.
    pub(crate) fn artist_index_by_name(&self, name: &str) -> Option<usize> {
        let fp = self.artists_fingerprint();
        if let Some((cfp, map)) = self.artist_name_index_cache.borrow().as_ref()
            && *cfp == fp
        {
            return map.get(name).copied();
        }
        note_artist_name_index_build();
        let artists = self.grouped_artists();
        let map: std::collections::HashMap<String, usize> = artists
            .iter()
            .enumerate()
            .map(|(i, a)| (a.name.clone(), i))
            .collect();
        let rc = std::rc::Rc::new(map);
        let idx = rc.get(name).copied();
        *self.artist_name_index_cache.borrow_mut() = Some((fp, rc));
        idx
    }

    /// The artist-detail page's fallback resolver: an [`Artist`](views::artists::Artist)
    /// SYNTHESIZED from the library for `name` when no grid group's display name matches it.
    /// See [`views::artists::synthesize_artist`] for why a clicked name can miss the grouping
    /// (entity-folded spelling variants; album-artist collectives with no Performers-view
    /// card). Memoized by `(artists_fingerprint, name)` - a `None` miss included - so the
    /// O(library) scan runs once per navigation, not every frame. Returns `None` when `name`
    /// credits no track (a stale target), leaving the page's empty state in place.
    pub(crate) fn resolved_artist_fallback(
        &self,
        name: &str,
    ) -> Option<std::rc::Rc<views::artists::Artist>> {
        let fp = self.artists_fingerprint();
        if let Some((cfp, cname, rc)) = self.artist_fallback_cache.borrow().as_ref()
            && *cfp == fp
            && cname == name
        {
            return rc.clone();
        }
        let resolved = views::artists::synthesize_artist(&self.library, name).map(std::rc::Rc::new);
        *self.artist_fallback_cache.borrow_mut() = Some((fp, name.to_string(), resolved.clone()));
        resolved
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

    /// The genre grouping if READY, else `None` after scheduling the off-thread build, exactly
    /// mirroring [`grouped_albums_ready`](Self::grouped_albums_ready). The Home/Genres/Genre
    /// render paths otherwise ran the synchronous O(library) [`grouped_genres`](Self::grouped_genres)
    /// on the UI thread (a cold-nav freeze, and a re-freeze after every loudness-sweep tick, which
    /// moves the fingerprint). Wired -> schedule the build off-thread + stale-while-revalidate;
    /// unwired (headless tests / command handlers) -> build synchronously.
    pub(crate) fn grouped_genres_ready(&self) -> Option<std::rc::Rc<[views::genres::Genre]>> {
        let fp = self.library_fingerprint();
        if let Some((cfp, rc)) = self.genres_cache.borrow().as_ref()
            && *cfp == fp
        {
            return Some(rc.clone());
        }
        if !self.warmer.is_wired() {
            return Some(self.grouped_genres());
        }
        self.warmer
            .ensure_genres(fp, self.library_arc(), self.app_handle.clone());
        self.genres_cache
            .borrow()
            .as_ref()
            .map(|(_, rc)| rc.clone())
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

    /// Fold a landed background loudness/DR sweep into the library (throttled to ~2.5 Hz),
    /// re-applying any active loudness sort, then EAGERLY re-warm the fingerprint-keyed
    /// caches the browse pages read synchronously.
    ///
    /// A full-library sweep sets `loudness_dirty` every tick, and each refresh re-fetches
    /// the library (an O(library) `views_by` Vec whose fingerprint moves because the sampled
    /// tracks now carry DR), which invalidates every fingerprint-keyed cache. Previously
    /// nothing re-warmed them, so the FIRST Albums/Artists/Tracks nav after each sweep tick
    /// paid the O(library) rebuild (`library_arc`, the no-search `visible_tracks` index)
    /// synchronously on the UI thread, which is the "usually instant but sometimes lags while
    /// analysis runs" navigation stutter. Doing the re-warm HERE moves those rebuilds OFF the
    /// nav path: the next nav is a cache hit. The album/artist regroup stays async via
    /// [`prewarm_browse`] + the warmer's stale-while-revalidate, so the grid paints instantly
    /// and the DR badges fill in when the off-thread build lands (nothing blocks the nav).
    ///
    /// The `library_arc`/`visible_tracks` calls are cheap no-ops when the fingerprint did not
    /// actually move (loudness landed on a track outside the ~16-sample set).
    pub(crate) fn refresh_loudness_if_dirty(&mut self) {
        if !self.loudness_dirty
            || !self
                .loudness_last_refresh
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(400))
        {
            return;
        }
        self.library = self.host.views_by(self.sort_axis);
        // Re-apply an active loudness sort so freshly-analyzed tracks slot into their place
        // (and drop out of the un-analyzed tail) as values land.
        if let Some(key) = self.loudness_sort {
            sort_by_loudness(&mut self.library, key);
        }
        self.loudness_dirty = false;
        self.loudness_last_refresh = Some(std::time::Instant::now());
        // Pre-warm the caches a nav reads synchronously (off the nav path), and schedule the
        // off-thread browse regroup so the DR badges fill in without blocking the grid.
        let _ = self.library_arc();
        let _ = self.visible_tracks("");
        prewarm_browse(self);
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
        // Filter the grouping the page is ACTUALLY showing (via `grouped_albums_ready`,
        // which is the last-built one - possibly a partial during a streaming scan), keyed
        // by THAT grouping's fingerprint, so the visible indices always match the displayed
        // grouping and a scan never forces a synchronous O(library) regroup per frame. An
        // unwired warmer builds the current grouping synchronously, so this is unchanged
        // for tests/headless.
        let Some(grouped) = self.grouped_albums_ready() else {
            return std::rc::Rc::from([]);
        };
        let fp = self
            .albums_cache
            .borrow()
            .as_ref()
            .map_or(0, |(cfp, _)| *cfp);
        if let Some((cfp, cq, cfilter, vis)) = self.visible_albums_cache.borrow().as_ref()
            && *cfp == fp
            && cq == q
            && *cfilter == self.album_genre_filter
        {
            return vis.clone();
        }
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
    /// Tracks needing metadata review, memoized by the library fingerprint so the
    /// banner / universal toast / Settings warning share one scan per library
    /// change instead of re-scanning every frame. See [`needs_review_count_cache`].
    pub(crate) fn needs_review_count(&self) -> usize {
        // A scan in flight means the library is still filling: its partial, not-yet-
        // resolved rows would flag a jarring and WRONG "needs review" count, so hold
        // the badge at 0 until the scan settles. The real count is computed on the
        // completed library's fingerprint right after (this early return skips the
        // cache, so the stale pre-scan value is never served either).
        if self.tracks_scan_in_flight() {
            return 0;
        }
        let fp = self.library_fingerprint();
        if let Some((cfp, n)) = self.needs_review_count_cache.borrow().as_ref()
            && *cfp == fp
        {
            return *n;
        }
        let n = metadata_manager::needs_metadata_count(&self.library);
        *self.needs_review_count_cache.borrow_mut() = Some((fp, n));
        n
    }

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
        // Filter the grouping the page is actually showing (the last-built one), keyed by
        // its fingerprint, so a streaming scan never forces a synchronous regroup and the
        // indices match the displayed grouping (see `visible_albums`).
        let Some(grouped) = self.grouped_artists_ready() else {
            return std::rc::Rc::from([]);
        };
        let fp = self
            .artists_cache
            .borrow()
            .as_ref()
            .map_or(0, |(cfp, _)| *cfp);
        if let Some((cfp, cq, vis)) = self.visible_artists_cache.borrow().as_ref()
            && *cfp == fp
            && cq == q
        {
            return vis.clone();
        }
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
            // Match the canonical English name OR its localized display, so a search
            // typed in the UI language finds the genre too.
            .filter(|(_, g)| {
                q.is_empty()
                    || g.name.to_lowercase().contains(q)
                    || crate::views::genres::localize_genre(&g.name)
                        .to_lowercase()
                        .contains(q)
            })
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

    /// Map a retention token (Settings -> Music Data) to a prune cutoff: events
    /// strictly before it are dropped. `"off"` (or anything unrecognised) keeps
    /// everything.
    pub(crate) fn history_retention_cutoff(token: &str, now_unix: u64) -> Option<u64> {
        let days = match token {
            "6m" => 182u64,
            "1y" => 365,
            "2y" => 730,
            _ => return None, // "off"
        };
        Some(now_unix.saturating_sub(days * 86_400))
    }

    /// Fold one tick into the listening-history recorder. `self.now_playing_id`/
    /// `position_secs`/`duration_secs` still hold the OUTGOING track here: this
    /// must run at the TOP of the `Event::Tick` arm, before they are
    /// overwritten with the incoming tick's values.
    pub(crate) fn record_tick(&mut self, new_id: Option<u32>, new_pos: f64, new_dur: f64) {
        if !self.history.enabled() {
            return;
        }
        let now = now_unix_secs();
        let chosen = self.host.take_user_start();
        // The track the tick is ABOUT is the incoming now-playing id: the
        // recorder keys its in-progress entry by `new_id` and stamps it with
        // this track's ref/duration when it starts, carrying them forward
        // across same-track ticks until it later finalizes.
        let track_ref = new_id.and_then(|id| self.track(id)).and_then(|tv| tv.uid);
        let input = history::TickInput {
            track_ref,
            position_secs: new_pos,
            duration_secs: new_dur,
            now_unix: now,
            playing: self.playing,
        };
        if let Some(ev) = self.history.recorder_mut().observe(new_id, input, chosen) {
            self.history.record(ev);
        }
    }

    /// The most recently PLAYED tracks (skips already excluded by the engine),
    /// resolved to current library tracks. A stored ref that no longer resolves
    /// (the track moved, was retagged off a source, or was removed) is skipped,
    /// not rendered.
    #[allow(dead_code)] // the Home recents shelf shows ALBUMS now; kept for the resolve-round-trip test
    pub(crate) fn recently_played(&self, limit: usize) -> Vec<&TrackView> {
        self.history
            .history()
            .recently_played(limit)
            .into_iter()
            .filter_map(|e| self.host.resolve_persistent(e.track))
            .filter_map(|id| self.track(id))
            .collect()
    }

    /// Recently-played ALBUMS (the context you played from), newest-first and
    /// deduplicated, like Spotify's Recently Played. Unlike [`recently_played`] this
    /// INCLUDES quick samples and skips: an album is "recent" if you played anything
    /// from it, and the scrobble-qualified set (what `recently_played` returns) is
    /// far narrower than what you actually opened. Scans only the newest slice of
    /// the log, so a long history stays cheap per frame.
    pub(crate) fn recently_played_albums(&self, limit: usize) -> Vec<views::albums::Album> {
        let Some(albums) = self.grouped_albums_ready() else {
            return Vec::new();
        };
        // Memoize by (library, play history, requested count): the O(albums) by-key map + the
        // newest-slice scan below otherwise ran every frame on the Home shelf. The history
        // LENGTH is a cheap change signal (a new play appends an event).
        let fp = self.library_fingerprint();
        let hist_len = self.history.history().events().len();
        if let Some((cfp, chl, cl, rc)) = self.recently_played_cache.borrow().as_ref()
            && *cfp == fp
            && *chl == hist_len
            && *cl == limit
        {
            return rc.to_vec();
        }
        note_recently_played_build();
        let by_key: std::collections::HashMap<u32, usize> =
            albums.iter().enumerate().map(|(i, a)| (a.key, i)).collect();
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        // A comfortable newest-first window: enough to find `limit` distinct albums
        // for any real listener without walking a lifetime of events every frame.
        const SCAN_CAP: usize = 128;
        for ev in self.history.history().events().iter().rev().take(SCAN_CAP) {
            if out.len() >= limit {
                break;
            }
            let Some(id) = self.host.resolve_persistent(ev.track) else {
                continue;
            };
            let Some(tv) = self.track(id) else {
                continue;
            };
            if !seen.insert(tv.album_key) {
                continue; // an album already shown higher up the strip
            }
            if let Some(&idx) = by_key.get(&tv.album_key) {
                out.push(albums[idx].clone());
            }
        }
        let rc: std::rc::Rc<[views::albums::Album]> = out.into();
        *self.recently_played_cache.borrow_mut() = Some((fp, hist_len, limit, rc.clone()));
        rc.to_vec()
    }

    /// Tracks ranked by lifetime play count, resolved to current library
    /// tracks. Unresolvable refs are skipped.
    #[allow(dead_code)] // used by tests only; SP3 (Home page) is the first production caller
    pub(crate) fn top_tracks_recent(&self, limit: usize) -> Vec<&TrackView> {
        self.history
            .history()
            .top_tracks(soul_audio_history::TimeWindow::ALL, limit)
            .into_iter()
            .filter_map(|(r, _n)| self.host.resolve_persistent(r))
            .filter_map(|id| self.track(id))
            .collect()
    }

    /// The Time Capsule query: plays within `span` days of (`month`, `day`)
    /// across all years, newest-first, resolved to current library tracks.
    /// Unresolvable refs are skipped.
    #[allow(dead_code)] // the featured band (its only caller) was removed; kept for its test + future use
    pub(crate) fn time_capsule(
        &self,
        month: u32,
        day: u32,
        span: u32,
        limit: usize,
    ) -> Vec<&TrackView> {
        self.history
            .history()
            .played_around(month as u8, day as u8, span as u8)
            .into_iter()
            .take(limit)
            .filter_map(|e| self.host.resolve_persistent(e.track))
            .filter_map(|id| self.track(id))
            .collect()
    }

    /// Lifetime listening totals (plays, listened ms, distinct tracks), a raw
    /// aggregate over the stored log independent of whether a ref still
    /// resolves to a current library track.
    pub(crate) fn listening_totals(&self) -> soul_audio_history::Totals {
        self.history.totals()
    }

    /// Fold one backend event into the UI state (the UI's event sink).
    fn apply(&mut self, ev: &Event) {
        match ev {
            Event::Tick(t) => {
                // Record listening history before `self.playing` below is
                // overwritten with this tick's state: `record_tick` reads
                // `self.playing`, which must still hold what was true for the
                // ticks already folded into the in-progress entry, not this
                // incoming tick's state.
                self.record_tick(
                    t.now_playing_id,
                    t.position_secs,
                    t.duration_secs.unwrap_or(0.0),
                );
                // A track change (next / prev / auto-advance) makes any held seek
                // preview stale: it points into the previous track, so the new
                // track's seek bar would freeze at the old position until live
                // playback happened to converge (or stay pinned if the new track is
                // shorter). Drop it on the change, unless the user is actively
                // dragging the seek knob (then the live preview is theirs to keep).
                let track_changed = self.now_playing_id != t.now_playing_id;
                self.now_playing_id = t.now_playing_id;
                // An explicit new-context start (`play_context`) suppresses the radio
                // auto-start until its chosen track is the one playing; lift the guard
                // the moment the swap completes so a LATER natural end can radio again.
                if self.radio_suppress_start.is_some()
                    && self.radio_suppress_start == self.now_playing_id
                {
                    self.radio_suppress_start = None;
                }
                self.position_secs = t.position_secs;
                // Snap the interpolated playhead to the authoritative tick; the frame
                // poll advances it from here between ticks (see `playhead_interp`).
                self.playhead_interp = t.position_secs;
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
                // The device actually in effect: a user pick or a follow-default
                // auto-switch, both live in the host's `output_config`. Read back every
                // tick so Settings' picker highlight and the signal-path popover show
                // the device that is really playing, not just the pinned choice.
                self.output_device_active = self.host.output_device();
                self.shuffle = t.shuffle;
                self.repeat = t.repeat;
                // The menu bar's Shuffle / Repeat / Mute checkmarks follow.
                #[cfg(target_os = "macos")]
                macos_menu::sync(self);
                // Background loudness sweep progress, for the Settings "Analyzing N" line.
                self.analysis_pending = t.analysis_pending;
                // Fold any freshly-analyzed loudness into the library (throttled), and pre-warm the
                // fingerprint-keyed caches so a nav during the sweep stays a warm cache hit rather
                // than paying an O(library) rebuild on the UI thread. See `refresh_loudness_if_dirty`.
                self.refresh_loudness_if_dirty();
                // The genre-discovery section's own ~3-minute auto-rotate (Task 2),
                // independent of the manual refresh control's `home_seed`: the first
                // tick only stamps the clock (nothing to compare against yet); every
                // tick after that past the interval rotates the seed and re-stamps.
                if self
                    .home_genre_last_refresh
                    .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(180))
                {
                    if self.home_genre_last_refresh.is_some() {
                        self.home_genre_seed = self
                            .home_genre_seed
                            .wrapping_add(crate::views::home::HOME_SEED_STEP);
                    }
                    self.home_genre_last_refresh = Some(std::time::Instant::now());
                }
            }
            Event::Queue(q) => {
                self.up_next = q.up_next_ids.clone();
                self.previously_played = q.history.clone();
                self.context_ids = q.context_ids.clone();
                self.context_pos = q.context_pos;
                self.context_len = q.context_len;
                // A genuine non-radio context just went live: the user played an
                // album or playlist (its context band is non-empty and not one of
                // the radio's own generated tracks). `PlayContext` replaces only the
                // context band, so the radio's topped-up tracks can still linger in
                // the MANUAL band; remove them so the user gets just their album,
                // then end the session. ADR 0001: only the radio's OWN tracks are
                // pulled, never a track the user explicitly enqueued, never their
                // context.
                let started_foreign_context = self.radio_session
                    && !q.context_ids.is_empty()
                    && !q.context_ids.iter().all(|id| {
                        self.radio_context
                            .as_ref()
                            .is_some_and(|set| set.contains(id))
                    });
                if started_foreign_context {
                    // `RemoveFromQueue` takes a manual-band INDEX and removes a
                    // single occurrence, so collect the radio-owned rows and issue
                    // them HIGHEST index first: removing a low index would shift
                    // every later row down one (dropping a user-queued track
                    // instead), while descending order keeps each index valid as the
                    // band shrinks and clears duplicates per occurrence.
                    let radio_rows: Vec<usize> = match self.radio_context.as_ref() {
                        Some(set) => self
                            .up_next
                            .iter()
                            .enumerate()
                            .filter(|(_, id)| set.contains(id))
                            .map(|(i, _)| i)
                            .collect(),
                        None => Vec::new(),
                    };
                    for i in radio_rows.into_iter().rev() {
                        self.host.send(Command::RemoveFromQueue(i as u32));
                    }
                    self.radio_session = false;
                    self.radio_context = None;
                    self.radio_reasons.clear();
                    // A foreign context displaced the radio: the album<->radio toggle is over,
                    // so forget the parked return and the remembered batch.
                    self.radio_parked = false;
                    self.radio_order.clear();
                }
                // A live radio session also ends once none of the tracks it
                // generated remain anywhere in the live queue: the user stopped the
                // radio outright, or played a context that also displaced the manual
                // band. Membership, not context-band equality, so a session survives
                // the top-up filling the manual band with radio tracks. Guarding on
                // the session being live keeps our own RemoveFromQueue echoes (which
                // land after it is cleared) from re-entering either arm.
                else if self.radio_session && !self.radio_set_intersects_live() {
                    self.radio_session = false;
                    self.radio_context = None;
                    self.radio_reasons.clear();
                    self.radio_parked = false;
                    self.radio_order.clear();
                }
                // While the session is live, keep the upcoming buffer topped up so
                // the radio never hits a wall (ADR 0001: append via Enqueue, which
                // never interrupts the current track nor touches a user context).
                self.maybe_top_up_radio();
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
                // Surface it: the root kept its last saved library but its newest scan
                // was not written, so a restart would silently lose it. A bottom-right
                // toast (kept across the completing `apply_watch` via the pending flag)
                // makes that visible instead of burying it in the log.
                self.save_failed_notice = Some(root.clone());
                self.save_failed_pending = true;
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

/// How many tracks a radio batch targets.
const RADIO_BATCH: usize = 30;
/// How many recent tracks seed the similarity.
const RADIO_SEED_WINDOW: usize = 8;
/// While a radio session is live, keep at least this many upcoming tracks ahead
/// of the listener; below it the buffer tops itself up toward `RADIO_BATCH`.
const RADIO_MIN_AHEAD: usize = 10;

/// Resolve a [`radio::RadioReason`] into the short, localized phrase the queue
/// badge shows as its "why" tooltip, named from the PICKED track's own tags (the
/// value the user actually sees). `None` when the dominant component has no
/// display value to name.
fn radio_reason_text(reason: radio::RadioReason, track: &TrackView) -> Option<String> {
    match reason {
        radio::RadioReason::Artist => track
            .artist
            .as_deref()
            .filter(|a| !a.is_empty())
            .map(|a| t!("queue.radioReasonArtist", artist => a).to_string()),
        radio::RadioReason::Genre => track
            .genre
            .as_deref()
            .filter(|g| !g.is_empty())
            .map(|g| t!("queue.radioReasonGenre", genre => g).to_string()),
        radio::RadioReason::Decade => Some(t!("queue.radioReasonEra").to_string()),
    }
}

impl State {
    /// Build a radio batch similar to what was just played: the track ids plus a
    /// per-id "why it was picked" reason map, or empty when there is no usable
    /// seed / library. Pure-ranked via `radio::rank_and_sample_with_reasons`.
    /// A radio batch for the end-of-queue AUTO-continue: seed from the JUST-FINISHED context,
    /// which is always available whether or not the opt-in listening history is enabled, its
    /// played-tracks band (`previously_played`, oldest-first) plus the track that was playing
    /// when it ended, newest-first. (History still shapes scoring via `History::stat` and the
    /// recently-played exclusion, both simply neutral when history is off.) Delegates to
    /// [`radio_batch_from_seed`](State::radio_batch_from_seed).
    pub(crate) fn radio_batch(
        &self,
        last_now_playing: Option<u32>,
    ) -> (Vec<u32>, std::collections::HashMap<u32, String>) {
        let mut seed_ids_ordered: Vec<u32> = Vec::new();
        if let Some(id) = last_now_playing {
            seed_ids_ordered.push(id);
        }
        seed_ids_ordered.extend(self.previously_played.iter().rev().map(|(id, _)| *id));
        self.radio_batch_from_seed(&seed_ids_ordered)
    }

    /// A radio batch seeded from an EXPLICIT ordered set of track ids, the shared core of
    /// both the auto-continue ([`radio_batch`](State::radio_batch)) and the on-demand "Start
    /// radio" from a track/album/artist ([`start_radio_from`](State::start_radio_from)). Takes
    /// the first [`RADIO_SEED_WINDOW`] distinct resolvable tracks, scores the library against
    /// their artists/genres/decades, excludes the seed + recently-played, and (for a
    /// single-source seed) stays on that source.
    pub(crate) fn radio_batch_from_seed(
        &self,
        seed_ids: &[u32],
    ) -> (Vec<u32>, std::collections::HashMap<u32, String>) {
        let mut seen = std::collections::HashSet::new();
        let seed_tracks: Vec<&TrackView> = seed_ids
            .iter()
            .copied()
            .filter(|id| seen.insert(*id))
            .filter_map(|id| self.track(id))
            .take(RADIO_SEED_WINDOW)
            .collect();
        if seed_tracks.is_empty() {
            return (Vec::new(), std::collections::HashMap::new());
        }
        let hash = |s: &str| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            s.hash(&mut h);
            h.finish()
        };
        let mut seed_artists = std::collections::HashSet::new();
        let mut seed_genres = std::collections::HashSet::new();
        let mut seed_decades = std::collections::HashSet::new();
        let mut seed_ids = std::collections::HashSet::new();
        for t in &seed_tracks {
            seed_ids.insert(t.id);
            if let Some(a) = t.artist_entity_key.as_deref().or(t.artist.as_deref()) {
                seed_artists.insert(hash(a));
            }
            if let Some(g) = t.genre.as_deref() {
                seed_genres.insert(hash(g));
            }
            seed_decades.insert(((t.original_date >> 9) / 10) as u16);
        }
        let recent_ids: std::collections::HashSet<u32> =
            self.recently_played(40).iter().map(|t| t.id).collect();
        // Scope candidates to the seed's SOURCE: a radio seeded from local tracks stays
        // local, one seeded from a single remote host stays on that host, so a local album
        // never continues into remote tracks (or vice versa). Only a unanimous seed source
        // imposes a scope; a mixed (local + remote) seed leaves the whole library in play.
        // `seed_tracks` is non-empty here (checked above).
        let seed_source = seed_tracks[0].remote_source.as_deref();
        let scoped = seed_tracks
            .iter()
            .all(|t| t.remote_source.as_deref() == seed_source);
        // `rank_and_sample_with_reasons` returns indices into `candidates`; after filtering,
        // keep each candidate's ORIGINAL library index so picks resolve back to the right track.
        let mut cand_lib_idx: Vec<usize> = Vec::new();
        let candidates: Vec<radio::RadioCandidate> = self
            .library
            .iter()
            .enumerate()
            .filter(|(_, t)| !scoped || t.remote_source.as_deref() == seed_source)
            .map(|(i, t)| {
                cand_lib_idx.push(i);
                let stat = t.uid.as_ref().and_then(|r| self.history.history().stat(r));
                radio::RadioCandidate {
                    artist_key: t
                        .artist_entity_key
                        .as_deref()
                        .or(t.artist.as_deref())
                        .map(hash),
                    genre_key: t.genre.as_deref().map(hash),
                    decade: Some(((t.original_date >> 9) / 10) as u16),
                    play_count: stat.map_or(0, |s| s.play_count),
                    skip_count: stat.map_or(0, |s| s.skip_count),
                    is_seed: seed_ids.contains(&t.id),
                    recently_played: recent_ids.contains(&t.id),
                }
            })
            .collect();
        let picks = radio::rank_and_sample_with_reasons(
            &seed_artists,
            &seed_genres,
            &seed_decades,
            &candidates,
            self.radio_seed,
            RADIO_BATCH,
        );
        let mut ids = Vec::with_capacity(picks.len());
        let mut reasons = std::collections::HashMap::new();
        for (ci, reason) in picks {
            let track = &self.library[cand_lib_idx[ci]];
            ids.push(track.id);
            if let Some(text) = reason.and_then(|r| radio_reason_text(r, track)) {
                reasons.insert(track.id, text);
            }
        }
        (ids, reasons)
    }

    /// After a `Playing -> Stopped` transition, start a radio if the queue ended
    /// naturally (exhausted, not a user stop, not repeat-all) and the toggle is on.
    /// This is a UI-level heuristic: the backend collapses Stopped and Ended, so
    /// the queue-position math is what distinguishes a natural end from a stop.
    ///
    /// `prev_now_playing` is the track that was playing BEFORE this Stopped tick
    /// cleared `now_playing_id`; it seeds the batch together with the finished
    /// context's played-tracks band (see [`radio_batch`](Self::radio_batch)).
    /// Start a NEW playback context the user explicitly chose (an album / artist /
    /// playlist / a track in a list). A user-chosen context fully resets the queue:
    /// it ends any live radio session and clears the manual Up-Next band (so the
    /// fresh context never inherits leftover or radio tracks), and it suppresses the
    /// radio auto-start until the chosen track is actually playing, so the context
    /// swap's transient Playing -> Stopped tick cannot be mistaken for the queue
    /// ending and start a radio seeded from the context being left. The radio's OWN
    /// continuation ([`maybe_start_radio`](State::maybe_start_radio)) sends
    /// `PlayContext` directly and must NOT route through here.
    pub(crate) fn play_context(&mut self, ids: Vec<u32>, start: u32) {
        if ids.is_empty() {
            return;
        }
        // The track we expect to go live; `maybe_start_radio` holds off until it does.
        self.radio_suppress_start = ids.get(start as usize).copied();
        self.reset_queue_for_new_context();
        self.host.send(Command::PlayContext { ids, start });
    }

    /// Play a SPECIFIC track the user clicked within a list (the track row, or a track's
    /// context-menu Play), starting the whole list as the context from that track. Core seats
    /// `start` as a PLAY-ORDER position, so under shuffle a plain [`play_context`] would land on
    /// the wrong track (play-order position `start` maps to some other natural index). Fix it
    /// WITHOUT a core change: play the exact track in linear order, then re-enable shuffle, which
    /// anchors to the now-current track, so the clicked track plays and the rest keeps shuffling
    /// (the Spotify behavior). With shuffle off this is just [`play_context`].
    pub(crate) fn play_track_in_context(&mut self, ids: Vec<u32>, start: u32) {
        if self.shuffle {
            self.host.send(Command::SetShuffle(false));
            self.play_context(ids, start);
            self.host.send(Command::SetShuffle(true));
        } else {
            self.play_context(ids, start);
        }
    }

    /// Like [`play_context`](State::play_context) but shuffled (the context-menu
    /// Shuffle). Shuffle picks its own first track, so there is no single id to
    /// suppress the radio against; the reset (end the radio + clear the queue) still
    /// applies, and clearing the guard avoids leaving a stale one from a prior start.
    pub(crate) fn play_shuffled(&mut self, ids: Vec<u32>) {
        if ids.is_empty() {
            return;
        }
        self.radio_suppress_start = None;
        self.reset_queue_for_new_context();
        self.host.send(Command::PlayShuffled { ids });
    }

    /// Dispatch a card/row play action that is either "toggle the current track" or
    /// "start this context": a context start routes through [`play_context`] (queue
    /// reset + radio suppression); a toggle (or any other command) is sent as-is.
    pub(crate) fn dispatch_play(&mut self, cmd: Command) {
        match cmd {
            Command::PlayContext { ids, start } => self.play_context(ids, start),
            other => self.host.send(other),
        }
    }

    /// End any live radio session and clear the manual Up-Next band: the shared reset
    /// a user-chosen context start performs before issuing its play command, so the
    /// fresh context starts from an empty queue with no radio lingering.
    fn reset_queue_for_new_context(&mut self) {
        self.radio_session = false;
        self.radio_context = None;
        self.radio_reasons.clear();
        // A plain new context forgets the album<->radio toggle: nothing to return to and no
        // remembered radio to re-enter. (The backend drops its parked snapshot on the same
        // new-context command.)
        self.radio_parked = false;
        self.radio_order.clear();
        self.host.send(Command::ClearQueue);
    }

    /// Start a radio ON DEMAND, seeded from `seed_ids` (a single track, or an album's/artist's
    /// tracks). Ends any current context + radio and clears the manual queue (like a fresh
    /// play), then plays a generated similar-tracks batch as a radio session. A no-op if the
    /// seed yields no candidates (e.g. a one-track or single-source library with nothing
    /// similar). Mirrors the end-of-queue auto-radio setup in [`maybe_start_radio`].
    pub(crate) fn start_radio_from(&mut self, seed_ids: Vec<u32>) {
        let (ids, reasons) = self.radio_batch_from_seed(&seed_ids);
        if ids.is_empty() {
            return;
        }
        self.install_radio(ids, reasons);
    }

    /// Install `batch` as a LIVE radio session via [`Command::PlayRadio`], which PARKS whatever
    /// is playing (its position + prev-history) in the backend so Prev at the radio head can
    /// restore it. Records the batch (ordered, so the toggle can re-enter the SAME radio), the
    /// membership set + reasons, suppresses the end-of-queue heuristic until the first batch
    /// track is live, and advances the seed. The one place a radio is put on the deck: the
    /// on-demand start, the end-of-queue auto-continue, and the re-enter path all route here.
    fn install_radio(&mut self, batch: Vec<u32>, reasons: std::collections::HashMap<u32, String>) {
        // We can return to the current context iff something is actually playing; the backend
        // parks it under the radio. (It parks nothing from an idle deck, so neither do we.)
        self.radio_parked = self.now_playing_id.is_some() || self.context_len > 0;
        self.radio_suppress_start = batch.first().copied();
        self.radio_context = Some(batch.iter().copied().collect());
        self.radio_reasons = reasons;
        self.radio_order = batch.clone();
        self.radio_session = true;
        self.host.send(Command::PlayRadio { ids: batch });
        self.radio_seed = self
            .radio_seed
            .wrapping_add(crate::views::home::HOME_SEED_STEP);
    }

    /// Start a radio continuation of the CURRENT context on demand: Next pressed at the end of
    /// the queue when radio-autoplay is on (and no radio is remembered to re-enter). Seeds from
    /// the current track + recently played (the same seed the end-of-queue auto-radio uses),
    /// but triggered explicitly rather than waiting for the track to finish, so Next at the
    /// last track flows straight into radio instead of doing nothing.
    pub(crate) fn start_radio_continuation(&mut self) {
        let mut seed: Vec<u32> = Vec::new();
        if let Some(id) = self.now_playing_id {
            seed.push(id);
        }
        seed.extend(self.previously_played.iter().rev().map(|(id, _)| *id));
        self.start_radio_from(seed);
    }

    /// Re-enter the SAME radio we returned from (the album<->radio toggle's Next direction):
    /// Next at the end of a restored album replays the remembered batch rather than generating
    /// a different radio. A no-op without a remembered batch (callers gate on
    /// [`has_radio_to_resume`](Self::has_radio_to_resume)). Per-track reasons are not
    /// regenerated (the badges simply return once the session tops up).
    pub(crate) fn resume_radio(&mut self) {
        if self.radio_order.is_empty() {
            return;
        }
        let batch = self.radio_order.clone();
        self.install_radio(batch, std::collections::HashMap::new());
    }

    /// Whether Next at the end should RE-ENTER a remembered radio instead of starting a fresh
    /// one: true only after Prev returned from a radio (its batch is remembered) and nothing
    /// else has been played since. Lets the Next control keep the album<->radio toggle.
    pub(crate) fn has_radio_to_resume(&self) -> bool {
        !self.radio_session && !self.radio_order.is_empty()
    }

    /// Whether the Next control has a REAL next track to advance to: a manually queued track, a
    /// later track in the current context, or a repeat-all wrap. At the natural end of a
    /// non-repeating queue this is false and core's `next` is a no-op, so the transport either
    /// greys Next out, or (when radio-autoplay is on) turns Next into "start radio" instead.
    pub(crate) fn has_next_track(&self) -> bool {
        !self.up_next.is_empty()
            || (self.repeat == RepeatMode::All && self.context_len > 0)
            || self.context_pos + 1 < self.context_len
    }

    fn maybe_start_radio(&mut self, prev_playing: bool, prev_now_playing: Option<u32>) {
        // An explicit new-context start ([`play_context`]) is in flight: hold off
        // until its chosen track is live, so the context swap's transient
        // Playing -> Stopped is not misread as the queue ending (and a radio started
        // from the context the user just left). The guard lifts in the Tick handler.
        if self.radio_suppress_start.is_some() {
            return;
        }
        // Never re-arm while a radio is already the thing playing: a live session
        // continues by TOPPING UP (`maybe_top_up_radio`), never by starting a second
        // radio on top of itself. Guards against a radio's own end-of-batch stop (if
        // the top-up ever fell behind) spawning a nested session.
        if self.radio_session {
            return;
        }
        // Must be a genuine Playing -> Stopped transition. `self.playing` is false
        // for both Paused and Stopped, so checking `!self.playing` would spuriously
        // fire on a pause of the context's last track.
        let just_stopped = prev_playing && self.play_state == PlayState::Stopped;
        // The deck must have actually EMPTIED, not advanced. At a natural queue-end the
        // backend's Stopped tick clears now-playing to `None` (it collapses user-Stop and
        // queue-end into the same headless tick); a parked-on-last-track backend would
        // instead leave it unchanged. EITHER is an end. But if now-playing has moved to a
        // DIFFERENT track, something started playing (a context swap, an auto-advance),
        // which is NOT the queue ending, even if a stale end-of-context Queue snapshot is
        // briefly still live. This makes the swap case robust on its own, not only via the
        // `radio_suppress_start` guard above: the two together mean a user starting a new
        // album on the last track can never trip the radio. (A backend `Ended` event would
        // be the clean long-term fix; this reads the signals we have.)
        let deck_emptied = self.now_playing_id.is_none() || self.now_playing_id == prev_now_playing;
        // The last Queue snapshot must show the context genuinely exhausted: nothing
        // manually queued, a real context, the current position at its last track, and
        // not repeating (repeat-all never ends).
        let queue_ended = self.up_next.is_empty()
            && self.context_len > 0
            && self.context_pos + 1 >= self.context_len
            && self.repeat != RepeatMode::All;
        if !(self.radio_autoplay && just_stopped && deck_emptied && queue_ended) {
            return;
        }
        // If we RETURNED from a radio and then let the album play out again, re-enter the
        // SAME radio (the toggle), not a freshly generated, different one.
        if self.has_radio_to_resume() {
            self.resume_radio();
            return;
        }
        let (ids, reasons) = self.radio_batch(prev_now_playing);
        if ids.is_empty() {
            return;
        }
        // `install_radio` sends `PlayRadio`, which parks the album that just finished (its
        // position + prev-history) in the backend, so Prev at the radio head restores it whole.
        self.install_radio(ids, reasons);
    }

    /// At the FIRST track of a live radio that PARKED a context, with nothing played behind the
    /// current track (the radio's head). Pressing Prev here EXITS the radio, restoring the parked
    /// context, rather than dead-ending or restarting the head track. The empty played-band pins
    /// "the head": one track into the radio it is non-empty and Prev walks back WITHIN the radio.
    pub(crate) fn at_radio_head(&self) -> bool {
        self.radio_session && self.radio_parked && self.previously_played.is_empty()
    }

    /// Exit a radio from its head: ask the backend to restore the context it parked under the
    /// radio ([`Command::ReturnFromRadio`]), which brings back the position AND the prev-history,
    /// so Prev afterwards walks the tracks actually visited before the radio. KEEPS the remembered
    /// batch so Next at the restored album's end re-enters the SAME radio (the toggle). A no-op if
    /// nothing is parked (callers gate on [`at_radio_head`](Self::at_radio_head)).
    pub(crate) fn return_from_radio(&mut self) {
        if !self.radio_parked {
            return;
        }
        self.host.send(Command::ReturnFromRadio);
        self.radio_session = false;
        self.radio_parked = false;
        self.radio_context = None;
        self.radio_reasons.clear();
        // The restored album plays its last track immediately, so clear the radio's swap guard;
        // `radio_order` stays so Next can re-enter this radio.
        self.radio_suppress_start = None;
    }

    /// Handle the Prev transport control: at a radio head, EXIT to the parked album
    /// ([`return_from_radio`]); anywhere else the ordinary previous-track. No special walk-back
    /// logic is needed because the backend restores the album's prev-history on return, so a
    /// subsequent Prev steps through the tracks actually visited, natively.
    pub(crate) fn prev_pressed(&mut self) {
        if self.at_radio_head() {
            self.return_from_radio();
        } else {
            self.host.send(Command::Prev);
        }
    }

    /// Whether the generated radio set still overlaps the live queue (the
    /// now-playing track, the manual band, or the upcoming context). While it
    /// does, the radio is still the thing playing; once it is false the user has
    /// moved on and the `Event::Queue` arm ends the session.
    fn radio_set_intersects_live(&self) -> bool {
        let Some(set) = self.radio_context.as_ref() else {
            return false;
        };
        self.now_playing_id.is_some_and(|id| set.contains(&id))
            || self.up_next.iter().any(|id| set.contains(id))
            || self.context_ids.iter().any(|id| set.contains(id))
    }

    /// Keep the live radio's upcoming buffer topped up so it never hits a wall.
    /// While a radio SESSION is live and the upcoming buffer (manual band +
    /// context band) has fallen below `RADIO_MIN_AHEAD`, generate more similar
    /// tracks and append them to the MANUAL band one id at a time via
    /// `Command::Enqueue`. ADR 0001: Enqueue is the sanctioned append (it never
    /// interrupts the current track and never edits a user-curated context), and
    /// we only ever top up the radio's own session. Each Enqueue echoes an
    /// `Event::Queue`, so a buffer that is still low re-triggers this until it
    /// reaches `RADIO_BATCH`; a per-call cap bounds a single event so it can
    /// never enqueue thousands.
    fn maybe_top_up_radio(&mut self) {
        if !self.radio_session {
            return;
        }
        let ahead = self.up_next.len() + self.context_ids.len();
        if ahead >= RADIO_MIN_AHEAD {
            return;
        }
        // Reseed from the just-/recently-played context (as the initial batch
        // does); `radio_batch` advances `radio_seed` nowhere, so we rotate it
        // below once we actually append, making successive top-ups differ.
        let (batch, reasons) = self.radio_batch(self.now_playing_id);
        if batch.is_empty() {
            return;
        }
        // Never re-append a track that is already live or already behind us.
        let mut live: std::collections::HashSet<u32> = std::collections::HashSet::new();
        live.extend(self.up_next.iter().copied());
        live.extend(self.context_ids.iter().copied());
        live.extend(self.now_playing_id);
        live.extend(self.previously_played.iter().map(|(id, _)| *id));
        // Bring the buffer up toward a full batch, capped per event so a single
        // queue echo can never enqueue thousands.
        let want = RADIO_BATCH.saturating_sub(ahead);
        let mut appended = 0usize;
        for id in batch {
            if appended >= want {
                break;
            }
            if live.contains(&id) {
                continue;
            }
            // ADR 0001: Enqueue appends to the manual band without interrupting
            // the current track or touching a user-curated context.
            self.host.send(Command::Enqueue(id));
            if let Some(set) = self.radio_context.as_mut() {
                set.insert(id);
            }
            if let Some(text) = reasons.get(&id) {
                self.radio_reasons.insert(id, text.clone());
            }
            appended += 1;
        }
        if appended > 0 {
            self.radio_seed = self
                .radio_seed
                .wrapping_add(crate::views::home::HOME_SEED_STEP);
        }
    }
}

/// Fold a library swap's id remap into every `TrackId` the UI still holds, so they
/// keep pointing at the SAME songs after a rescan renumbered ids (v9 sorts ids by
/// artist/album, so inserting one album shifts every later id). `map` is the swap's
/// [`soul_player_host::IdRemap`] lookup (`old -> Some(new)`, or `None` when the
/// track is gone). The now-playing panel reads `now_playing_id` to render the
/// current track between the swap and the next `Tick`; without this it would show
/// whatever now sits at the stale id. The OS-media tracker follows so no stale
/// metadata is pushed to the media session. A ghost (gone) clears to `None`; the
/// next `Tick` confirms whatever the actor is actually playing.
pub(crate) fn remap_held_ids(s: &mut State, map: impl Fn(u32) -> Option<u32>) {
    s.now_playing_id = s.now_playing_id.and_then(&map);
    s.media_last_id = s.media_last_id.and_then(&map);
    // The pending explicit-context-start guard names a track id; keep it pointing
    // at the same song across the renumber (a ghost clears it, which at worst lets
    // the next Tick lift the guard early, harmless).
    s.radio_suppress_start = s.radio_suppress_start.and_then(&map);
    // The remembered radio batch (re-entered on Next after a return) translates id-by-id,
    // dropping any now-gone (a ghost can't be played anyway). The parked album the toggle
    // returns to lives in the backend, which remaps its own queue on the same swap.
    s.radio_order = s.radio_order.iter().filter_map(|id| map(*id)).collect();
}

/// Advance ONLY the Home page's `home_seed`: re-rolls the album preview (and
/// the Random / crate-digging) picks, which [`State::home_picks`] then folds
/// against the current library to produce a fresh, still deterministic,
/// selection. The home_seed half of [`refresh_home_all`] (the Home page's
/// single global refresh control), factored out so the pick-layer
/// memoization tests can bump `home_seed` in isolation from the
/// genre-discovery seed.
pub(crate) fn refresh_home(s: &mut State) {
    s.home_seed = s.home_seed.wrapping_add(crate::views::home::HOME_SEED_STEP);
}

/// The Home page's single global refresh control: re-roll the random/crate
/// picks AND the genre-discovery pick together, restarting the
/// genre-discovery auto-rotate clock from the moment of this manual refresh.
pub(crate) fn refresh_home_all(s: &mut State) {
    refresh_home(s);
    s.home_genre_seed = s
        .home_genre_seed
        .wrapping_add(crate::views::home::HOME_SEED_STEP);
    s.home_genre_last_refresh = Some(std::time::Instant::now());
}

/// Fold a `WatchUpdate` (from add/remove/set-folders) into UI state: refresh the
/// library + Sources list. Playback is deliberately left untouched, managing
/// what's watched is separate from what's playing (the host's own contract).
pub(crate) fn apply_watch(s: &mut State, up: WatchUpdate) {
    s.library = up.views;
    // `up.views` is the host's default (Artist-Album-Track) order; re-apply the
    // user's active sort so a rescan / Sources edit doesn't silently revert the
    // Tracks list while the sort pill stays highlighted. This is the terminal,
    // SETTLED update: it re-rolls the Home seed, and passes `streaming = false`
    // for the authoritative cover-texture clear at scan end.
    reapply_sort(s, false, true);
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
    // A WatchUpdate marks a scan complete, retire the title-bar activity widget and
    // every per-source "Scanning…" line (the fresh `s.sources` now carries real counts).
    s.scan_progress = None;
    s.scanning_sources.clear();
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
    // The save-failed notice follows the same one-shot lifecycle: its event lands just
    // before this apply and sets `save_failed_pending`, which we honour once here then
    // clear; a later scan with no failure retires the notice.
    if s.save_failed_pending {
        s.save_failed_pending = false;
    } else {
        s.save_failed_notice = None;
    }
    // Prune the unavailable-source toast silences to the sources that are STILL
    // unavailable (the fresh `s.sources` above): a source that came back (or was removed)
    // drops its silence, so a later outage alerts again instead of staying muted.
    let still_unavailable: std::collections::HashSet<String> = s
        .sources
        .iter()
        .filter(|x| x.enabled && !x.available)
        .map(|x| x.path.to_string_lossy().into_owned())
        .collect();
    s.source_toast_dismissed
        .retain(|k| still_unavailable.contains(k));
    // Warm-start cache: mirror this authoritative library's local index bytes to disk OFF the
    // UI thread, so the NEXT launch can publish the library before its rescan runs (see the
    // startup `warm_publish` path). Best-effort; the bytes already exist in the host's store
    // (no recompute), this only writes them. This is the terminal update for EVERY path
    // (startup, a Sources edit, and the live filesystem watcher), so a background change keeps
    // the cache fresh too. Running app only (`app_handle` set); headless tests exercise persist
    // / publish directly.
    if s.app_handle.is_some() {
        let host = s.host.clone();
        std::thread::spawn(move || config::persist_library_index(&host.local_index_bytes()));
    }
    // Kick the off-thread album/artist grouping for the fresh library so the next visit to
    // Albums/Artists is a warm cache hit, not a skeleton (see `prewarm_browse`).
    prewarm_browse(s);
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
/// [`apply_watch`], against the freshly published library: playlists re-resolve
/// each stale ref through the locator / audio-key / MBID fallbacks
/// ([`PlayerHandle::resolve_playlist`]) and HEAL onto the live track, so the entry
/// points at the same song under its new ref (not missing).
///
/// Nothing is read through the old uids: the new uids are resolved from the live
/// catalog.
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
/// remote listed.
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
            _ => covers::AlbumIdentity::new(key),
        };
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
pub(crate) fn build_grouped_artists(
    lib: &[TrackView],
    view: config::ArtistCreditView,
) -> Vec<views::artists::Artist> {
    views::artists::group_artists(lib, view)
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
#[cfg(test)]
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

/// Guards the one-time `album-<slug>` title-cover migration (Task 12, below) so it runs AT
/// MOST ONCE per process no matter how many times a library swap calls
/// `adopt_legacy_album_covers` (every rescan, every Sources edit, every remote connect). The
/// migration itself is idempotent (a second run finds no `album-` files left), so a stray extra
/// run would be harmless, but gating avoids re-scanning `custom_dir` on every later rescan once
/// the one-time re-link has already happened.
static LEGACY_TITLE_COVER_MIGRATION: std::sync::Once = std::sync::Once::new();

/// Run the ONE-TIME `media::legacy_migrate::migrate_legacy_title_covers` pass (Task 12)
/// against the albums now in the library: core's `CustomStore` (reached through `media`)
/// recognizes only the `albumuid-`/`albumid-` stems, never the retired
/// `album-<slug(title)>` title stem a pre-identity app wrote, so this re-links any such file
/// in place, once per process. A cheap no-op while the library is empty.
pub(crate) fn adopt_legacy_album_covers(s: &mut State) {
    if s.library.is_empty() {
        return;
    }
    let albums = s.grouped_albums();
    let mut run_legacy_title_cover_migration = false;
    LEGACY_TITLE_COVER_MIGRATION.call_once(|| run_legacy_title_cover_migration = true);
    if run_legacy_title_cover_migration {
        media::legacy_migrate::migrate_legacy_title_covers(
            &media::store_wrapper::MediaCache::custom_dir_pub(),
            albums.iter().map(|a| {
                (
                    a.name.clone(),
                    views::detail_page::entity_of_album(&a.identity),
                )
            }),
        );
        // Re-seed the presence set: `rebind_library` (called by `reapply_sort` just before this
        // function, from `apply_watch`) already scanned `custom_dir` once; the migration above
        // may have just renamed a file in place, so re-scan now to pick it up as present.
        s.media.reload_custom_presence_pub();
    }
}

/// Apply a `WatchUpdate` and persist the new source set (with each source's
/// enabled flag), used by the Sources add/remove/enable handlers. Kept separate
/// from the pure `apply_watch` so unit tests never touch the user's config on disk.
pub(crate) fn apply_and_save(s: &mut State, up: WatchUpdate) {
    apply_watch(s, up);
    // Persist ONLY local watched folders. A remote source's `SourceStatus.path` is
    // its server URL (a synthetic path, see `remote_statuses`), and remotes are
    // persisted separately in `config.remotes`. Writing them here too would restore
    // each URL as a bogus local "folder" next launch (an offline, 0-track duplicate
    // of the remote), and the duplicate would grow by one every save.
    let entries: Vec<(PathBuf, bool)> = s
        .sources
        .iter()
        .filter(|x| matches!(x.kind, SourceKind::Local { .. }))
        .map(|x| (x.path.clone(), x.enabled))
        .collect();
    config::save_sources_enabled(&entries);
    // The rescan this mutation triggered already persisted each root's identity
    // durably (persist before publish) and scheduled its metadata flush through the
    // host's `ScanStatePersister`, so there is nothing to save here any more. (The
    // warm-start index cache is written in `apply_watch`, the terminal update this calls.)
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

/// Warm-start preamble for the startup scan: publish the persisted library index (if any)
/// for `roots` as the FIRST streaming partial, so the restored library is browsable
/// immediately instead of waiting for the (warm) rescan that follows. Returns whether it
/// published anything: `false` on a first-ever launch (no cache) or when the cache is an
/// unreadable stale format, in which case the subsequent rescan fills the library as usual.
/// See [`config::load_library_index`] / `PlayerHandle::publish_index_bytes`.
pub(crate) fn warm_publish(
    host: &PlayerHandle,
    roots: &[PathBuf],
    on_partial: &mut dyn FnMut(Vec<soul_player_host::TrackView>),
) -> bool {
    let cached = config::load_library_index(roots);
    if cached.is_empty() {
        return false;
    }
    let views = host.publish_index_bytes(cached);
    if views.is_empty() {
        return false;
    }
    on_partial(views);
    true
}

/// Like [`scan_in_background`], but STREAMING: `op` is handed an `on_partial` callback
/// it invokes with the growing library views as each source folder finishes baking, so
/// the UI fills in folder-by-folder DURING the scan. Each partial is marshalled to the
/// UI thread and applied via `apply_partial`; the final [`WatchUpdate`] lands through
/// `apply_final` (the authoritative result). Falls back to synchronous (collect the
/// partials, then apply them in order, then the final) when there is no `app_handle`,
/// so headless tests exercise the same path.
pub(crate) fn scan_in_background_streaming(
    s: &mut State,
    op: impl FnOnce(
        &PlayerHandle,
        &mut dyn FnMut(Vec<soul_player_host::TrackView>),
    ) -> anyhow::Result<WatchUpdate>
    + Send
    + 'static,
    apply_partial: fn(&mut State, Vec<soul_player_host::TrackView>),
    apply_final: fn(&mut State, WatchUpdate),
    on_err: fn(&mut State, anyhow::Error),
) {
    match s.app_handle.clone() {
        Some(handle) => {
            let host = s.host.clone();
            let h2 = handle.clone();
            std::thread::spawn(move || {
                let mut on_partial = |views: Vec<soul_player_host::TrackView>| {
                    h2.update(move |s: &mut State, _tx: &mut Tx| apply_partial(s, views));
                };
                match op(&host, &mut on_partial) {
                    Ok(up) => handle.update(move |s: &mut State, _tx: &mut Tx| apply_final(s, up)),
                    Err(e) => handle.update(move |s: &mut State, _tx: &mut Tx| on_err(s, e)),
                }
            });
        }
        None => {
            // Synchronous (no app_handle, e.g. tests): can't borrow `s` while `s.host`
            // is borrowed by `op`, so collect the partials, then apply them in order
            // once the scan returns, then the final update.
            let mut collected: Vec<Vec<soul_player_host::TrackView>> = Vec::new();
            let r = {
                let mut on_partial =
                    |views: Vec<soul_player_host::TrackView>| collected.push(views);
                op(&s.host, &mut on_partial)
            };
            for views in collected {
                apply_partial(s, views);
            }
            match r {
                Ok(up) => apply_final(s, up),
                Err(e) => on_err(s, e),
            }
        }
    }
}

/// Apply ONE streaming partial from an in-progress scan: grow the displayed library so
/// Albums / Tracks / Artists fill in folder-by-folder while the scan runs. Deliberately
/// minimal: it does NOT clear the scan UI (`scan_progress` / `scanning_sources` stay, the
/// scan is still going) and does NOT persist or remap (the completing [`apply_watch`]
/// replaces this with the authoritative library). Monotonic: a partial smaller than the
/// current library is ignored, so an in-place rescan never momentarily SHRINKS the view
/// before it grows past the old count.
pub(crate) fn apply_partial(s: &mut State, views: Vec<soul_player_host::TrackView>) {
    if views.len() < s.library.len() {
        return;
    }
    let was_empty = s.library.is_empty();
    s.library = views;
    // A streaming partial: keep durable cover textures so on-screen covers don't flicker (#534).
    // NOT settled: more partials (and then the terminal `apply_watch`) are still
    // coming, so this must not re-roll the Home seed. Re-rolling here would
    // reshuffle Home's picks on every partial while the scan is still running.
    reapply_sort(s, true, false);
    // The FIRST content to land (a warm-start publish, or a cold scan's first folder): kick
    // the off-thread browse grouping now so the first visit to Albums/Artists is warm, not a
    // skeleton. Only on the empty -> non-empty edge, so a streaming scan does not re-schedule
    // it on every partial (the terminal `apply_watch` re-warms once the library is settled).
    if was_empty {
        prewarm_browse(s);
    }
}

/// Kick the off-thread album + artist grouping builds for the CURRENT library, so the first
/// visit to Albums/Artists is a warm cache hit (an instant grid) instead of a skeleton that
/// fills in a frame or two later. The `*_ready` accessors schedule the build on the warm pool
/// and return immediately; `pump_warm` lands it (usually before the user navigates). A no-op
/// when the warmer is unwired (headless tests / command handlers build synchronously on
/// demand, so there is nothing to pre-warm) or the library is empty. Cheap on an unchanged
/// library: `grouped_*_ready` is then a cache hit, scheduling nothing.
fn prewarm_browse(s: &State) {
    if !s.warmer.is_wired() || s.library.is_empty() {
        return;
    }
    let _ = s.grouped_albums_ready();
    let _ = s.grouped_artists_ready();
    let _ = s.grouped_genres_ready();
}

/// Default failure handler for a background scan: record it. Most scans (a Sources
/// rescan, enable/disable, add/remove a folder) have no gating to unwind, so the only
/// bug was the silent drop that made a failure undiagnosable.
pub(crate) fn log_scan_error(s: &mut State, e: anyhow::Error) {
    tracing::error!(error = %e, "background library scan failed");
    // The scan that failed never produced a `WatchUpdate`, so reconcile the Sources list
    // back to the host's truth (dropping any optimistic row for an add that didn't take)
    // and stop every "Scanning…" line + the title-bar widget, so nothing spins forever.
    s.sources = s.host.sources();
    s.scanning_sources.clear();
    s.scan_progress = None;
}

/// Mark `paths` (local source roots) as mid-scan, so each shows its own "Scanning…"
/// line in the Sources card while the background scan runs. De-duplicates, so a root
/// already scanning isn't listed twice. Cleared by [`apply_watch`] / [`log_scan_error`].
pub(crate) fn mark_sources_scanning(s: &mut State, paths: impl IntoIterator<Item = PathBuf>) {
    for p in paths {
        if !s.scanning_sources.contains(&p) {
            s.scanning_sources.push(p);
        }
    }
}

/// Stop the scan currently running: cancel it cooperatively (the scan aborts within a file,
/// commits nothing, and keeps the current library) and clear the scanning UI at once so the
/// control responds immediately. The aborting background scan lands a graceful result that
/// reconciles state. A no-op when nothing is scanning (`cancel_scan` is itself a no-op then).
pub(crate) fn stop_scan(s: &mut State) {
    s.host.cancel_scan();
    s.scan_progress = None;
    s.scanning_sources.clear();
}

/// Optimistically show a freshly added local `root` in the Sources card RIGHT AWAY,
/// before its (possibly long) background scan returns the real `WatchUpdate`: append a
/// provisional count-0 row (the completing `apply_watch` replaces `s.sources` with the
/// real counts) and mark it scanning. A no-op if a row for `root` is already present
/// (e.g. re-adding an existing root), so it never duplicates. Mirrors how startup paints
/// count-0 rows from `host.sources()` and the remote path sets `s.sources` on connect.
pub(crate) fn add_local_source_optimistic(s: &mut State, root: &std::path::Path) {
    let already = s
        .sources
        .iter()
        .any(|x| matches!(&x.kind, soul_player_host::SourceKind::Local { path } if path == root));
    if !already {
        s.sources.push(soul_player_host::SourceStatus {
            path: root.to_path_buf(),
            enabled: true,
            available: true,
            track_count: 0,
            kind: soul_player_host::SourceKind::Local {
                path: root.to_path_buf(),
            },
            remote: None,
            index_skew: None,
        });
    }
    mark_sources_scanning(s, [root.to_path_buf()]);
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

/// Set + persist which artist credits the Artists list groups by (Main / Performers /
/// All-credits), used by the Appearance settings selector. The grouping memos key on
/// [`State::artists_fingerprint`], which this changes, so the Artists grid, artist pages,
/// and search all pick up the new grouping on the next frame with no explicit cache clear.
pub(crate) fn set_artist_credit_view(s: &mut State, view: config::ArtistCreditView) {
    s.artist_credit_view = view;
    config::save_artist_credit_view(view);
}

/// Set + persist whether closing the window keeps Soul Audio Player running in the tray,
/// used by the Behavior settings toggle.
pub(crate) fn set_minimize_to_tray(s: &mut State, on: bool) {
    s.minimize_to_tray = on;
    config::save_minimize_to_tray(on);
}

/// Set + persist whether the dev-only Device button is hidden from the sidebar
/// (the Appearance settings toggle, shown only in dev builds). The background USB
/// watch is unaffected; this only controls the button's visibility.
pub(crate) fn set_hide_device_manager(s: &mut State, on: bool) {
    s.hide_device_manager = on;
    config::save_hide_device_manager(on);
}

/// Set + persist whether a radio autoplays when the queue ends (the Music Data
/// settings toggle). See ADR 0001: this opt-in is the explicit action that lets
/// playback continue past the user's queue.
pub(crate) fn set_radio_autoplay(s: &mut State, on: bool) {
    s.radio_autoplay = on;
    config::save_radio_autoplay(on);
}

/// Set + persist the Metadata Manager's default write destination (Settings ->
/// Music Data). Only seeds a FRESH review session going forward
/// (`State::new`/the next time `metadata_default_dest` is read); an already-open
/// session's live `metadata_mgr.dest` is untouched, see `State::metadata_default_dest`.
pub(crate) fn set_metadata_default_dest(s: &mut State, dest: MetaDest) {
    s.metadata_default_dest = dest;
    config::save_metadata_default_dest(dest);
}

/// Set + persist whether an Embed/Both write keeps a `.bak` of each original file
/// (Settings -> Music Data). See `State::metadata_embed_backup`'s doc: v1
/// persists/displays this only, the host's embed writer still always backs up.
pub(crate) fn set_metadata_embed_backup(s: &mut State, on: bool) {
    s.metadata_embed_backup = on;
    config::save_metadata_embed_backup(on);
}

/// Set + persist whether listening history is recorded at all (Settings -> Music
/// Data -> Listening History "Record listening history" toggle). Turning it off
/// stops new recording; it does not erase what is already stored, only "Clear
/// history" (`confirm_clear_history`) does that.
pub(crate) fn set_history_enabled(s: &mut State, on: bool) {
    s.history.set_enabled(on);
    config::save_history_enabled(on);
}

/// Set + persist whether listening history is also shared with connected remote
/// servers (the Listening History card's sub-toggle). Stage A only persists the
/// preference, nothing consumes it until a later sync path exists; `s` stays in
/// the signature for symmetry with the other Settings toggles, and so that
/// future sync hook has state to act on.
pub(crate) fn set_history_share_servers(_s: &mut State, on: bool) {
    config::save_history_share_servers(on);
}

/// Set + persist the listening-history retention window (Settings -> Music
/// Data -> Listening History), then immediately prune anything now outside it
/// (via `State::history_retention_cutoff`), so the effect is visible right
/// away, not just on the next load.
pub(crate) fn set_history_retention(s: &mut State, token: &str) {
    config::save_history_retention(token);
    if let Some(cutoff) = State::history_retention_cutoff(token, now_unix_secs()) {
        s.history.prune(cutoff);
    }
}

/// Open the "Clear listening history" destructive-action confirm (the Clear
/// button in the Listening History card).
pub(crate) fn request_clear_history(s: &mut State) {
    s.history_clear_confirm = true;
}

/// Dismiss the clear-history confirm without clearing anything.
pub(crate) fn cancel_clear_history(s: &mut State) {
    s.history_clear_confirm = false;
}

/// Confirmed: empty the listening-history log, in memory and on disk, and
/// close the confirm.
pub(crate) fn confirm_clear_history(s: &mut State) {
    s.history.clear();
    s.history_clear_confirm = false;
}

/// Write the whole listening-history log to `path` as JSON (the Export button;
/// `path` comes from the native save-file dialog in the view, the only way the
/// app opens a file dialog, see `views::dialog`/`FileDialogOptions` siblings).
/// Best-effort: a write failure is silently dropped, mirroring
/// `export_eq`/`export_profile`.
pub(crate) fn export_history(s: &State, path: &std::path::Path) {
    let _ = s.history.export_json(path);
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
                // Probe health over the network (blocking) so the cached health is
                // fresh; the returned listing is deliberately discarded. The apply
                // below RE-READS the library + sources on the UI thread instead of
                // carrying a snapshot captured here: this worker races the concurrent
                // startup local scan (see `main`'s first-frame kickoff), and a snapshot
                // taken before the local library's bytes were baked would hold a
                // remote-first aggregate (every track stamped `remote_source`) that,
                // applied after the scan, would clobber the scanned library and show the
                // cloud badge on every local track.
                let _ = host.refresh_remote_health();
                handle.update(move |s: &mut State, _tx: &mut Tx| apply_reconnected_remotes(s));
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
            let _ = s.host.refresh_remote_health();
            apply_reconnected_remotes(s);
        }
    }
}

/// Fold a completed startup remote-reconnect pass into UI state, reading the host's
/// CURRENT library + sources FRESH. Reading here (on the UI thread), rather than from
/// a snapshot captured on the reconnect worker, is deliberate: the worker runs
/// concurrently with the deferred startup local scan, and a snapshot taken before the
/// local library was baked would carry a remote-first aggregate that, applied after
/// the scan, would overwrite the correctly-scanned library with one where every local
/// track is stamped `remote_source` (the cloud badge on every track). By the time any
/// apply runs, the host's aggregate is authoritative, so re-read it.
pub(crate) fn apply_reconnected_remotes(s: &mut State) {
    let sources = s.host.sources();
    seed_synced_baseline(s, &sources);
    s.library = s.host.views();
    s.sources = sources;
    reapply_sort(s, false, true);
    adopt_legacy_album_covers(s);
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

// ---- Metadata Manager apply flow (Fix Tags -> choose destination -> Apply) ----

/// The Apply button's handler: start writing the accepted guesses, or open the
/// "write to your files" confirm first for a destructive destination.
///
/// A no-op when there is nothing accepted (the button is disabled then too) or
/// an apply is already in flight (so a double-press can't start a second batch).
/// `Embed`/`Both` write the user's audio files, so they park on the confirm
/// ([`confirm_metadata_apply`] runs the actual write); `Overlay` is the
/// reversible host overlay, so it applies straight away.
/// Open the Metadata Manager's "Fix Tags" modal: clear the search field and let
/// the slice reset its filters + rebuild the review candidates from the live
/// library. The Library "N tracks need metadata" banner's one entry point.
pub(crate) fn open_metadata_manager(s: &mut State) {
    // The Manager edits the live library; while a scan is filling it, the rows are
    // partial and an apply would race the scan, so the launcher is disabled and
    // this is a no-op until the scan settles.
    if s.tracks_scan_in_flight() {
        return;
    }
    s.metadata_search = rune::TextEdit::new("");
    s.metadata_mgr.show(&s.library);
    // Open on the review tab when the scanner has flagged something; otherwise
    // land straight on the free-form All-tracks editor (nothing to review).
    let mode = if s.needs_review_count() > 0 {
        metadata_manager::MetadataMode::Review
    } else {
        metadata_manager::MetadataMode::AllTracks
    };
    s.metadata_mgr.set_mode(mode);
}

/// Close the "Fix Tags" modal (backdrop click / Escape / the ✕). Leaves the
/// review decisions intact; a reopen rebuilds from the live library.
pub(crate) fn close_metadata_manager(s: &mut State) {
    s.metadata_mgr.hide();
}

/// Whether the current library is entirely remote (no local files). Embedding writes to
/// local files, so for a remote-only library the embed destinations are unavailable and
/// the effective destination is always the reversible overlay. The `all` short-circuits
/// on the first local track, so a local/mixed library costs O(1).
pub(crate) fn metadata_remote_only(s: &State) -> bool {
    !s.library.is_empty() && s.library.iter().all(|t| t.remote_source.is_some())
}

pub(crate) fn request_metadata_apply(s: &mut State) {
    if s.metadata_mgr.applying || !s.metadata_mgr.has_pending_edits() {
        return;
    }
    // A remote-only library can't embed (no local files); the apply falls back to the
    // overlay, which needs no "write to your files" confirm.
    if !metadata_remote_only(s) && matches!(s.metadata_mgr.dest, MetaDest::Embed | MetaDest::Both) {
        s.metadata_mgr.confirm_embed = true;
        return;
    }
    spawn_metadata_apply(s);
}

/// Confirm the "write to your files" dialog: close it and run the write for the
/// (destructive) destination the user picked.
pub(crate) fn confirm_metadata_apply(s: &mut State) {
    s.metadata_mgr.confirm_embed = false;
    spawn_metadata_apply(s);
}

/// Dismiss the "write to your files" confirm without writing anything.
pub(crate) fn cancel_metadata_apply(s: &mut State) {
    s.metadata_mgr.confirm_embed = false;
}

/// Write the accepted guesses off the UI thread, folding the result back via
/// [`finish_apply`]. `apply_metadata_edits` may touch the filesystem (the
/// `Embed` path copies + atomically renames each file, then rescans), so it is
/// never run inline on the UI thread in the running app. Mirrors
/// `connect_remote_source`'s shape: spawn with a cloned host + `AppHandle`, or
/// fall back to an inline call when there is no `app_handle` (headless tests).
/// Drop, from each edit, any field the track already has a non-blank value for,
/// so a "fill empty only" apply never overwrites an existing tag. An edit left
/// with no fields is removed entirely.
fn filter_fill_only(
    mut edits: Vec<soul_player_host::TrackEdit>,
    library: &[TrackView],
) -> Vec<soul_player_host::TrackEdit> {
    use crate::metadata_manager::UiField;
    let by_key: std::collections::HashMap<u64, &TrackView> =
        library.iter().map(|t| (t.audio_key, t)).collect();
    edits.retain_mut(|e| {
        if let Some(t) = by_key.get(&e.audio_key) {
            e.fields.retain(|(mf, _)| {
                UiField::from_meta_field(*mf)
                    .value_of(t)
                    .is_none_or(|v| v.trim().is_empty())
            });
        }
        !e.fields.is_empty()
    });
    edits
}

fn spawn_metadata_apply(s: &mut State) {
    // Flush a value typed into an inline cell but not yet Enter-committed, so a
    // press of Apply never silently drops the edit the user is mid-typing.
    views::metadata::commit_meta_edit(s);
    views::metadata::commit_group_edit(s);
    let mut edits = s.metadata_mgr.pending_edits();
    // Fill-empty policy: keep only edits to fields the track does not already have.
    if s.metadata_fill_only {
        edits = filter_fill_only(edits, &s.library);
    }
    if edits.is_empty() {
        // Under Fill-empty, the batch can legitimately empty out (every accepted field
        // is already populated). The Apply button was enabled on the PRE-filter count,
        // so a silent return reads as a dead button: surface a "nothing to fill" result
        // instead of doing nothing visible.
        if s.metadata_fill_only {
            s.metadata_mgr.apply_notice = Some(metadata_manager::ApplyNotice::Applied {
                applied: 0,
                failed: 0,
            });
        }
        return;
    }
    // Remote-only libraries can't embed; force the reversible overlay so a remote apply
    // never fails every track on a path it can't resolve.
    let dest = if metadata_remote_only(s) {
        MetaDest::Overlay
    } else {
        s.metadata_mgr.dest
    };
    let keep_backup = s.metadata_embed_backup;
    // The (track, field) pairs THIS batch writes, snapshotted before the edits move to
    // the worker: finish_apply removes exactly these on success, so an edit the user
    // makes while the apply runs (not in this set) is never wiped.
    let applied_pairs: Vec<(u64, metadata_manager::UiField)> = edits
        .iter()
        .flat_map(|e| {
            let key = e.audio_key;
            e.fields
                .iter()
                .map(move |(mf, _)| (key, metadata_manager::UiField::from_meta_field(*mf)))
        })
        .collect();
    s.metadata_mgr.applying = true;
    // Clear any stale toast from a previous apply so only this run's result shows.
    s.metadata_mgr.apply_notice = None;
    // Fresh cancel flag for this run; the Cancel button sets it, the host checks
    // it between files. Shared with the worker thread via the Arc.
    s.metadata_cancel
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let cancel = s.metadata_cancel.clone();
    match s.app_handle.clone() {
        Some(handle) => {
            let host = s.host.clone();
            std::thread::spawn(move || {
                // Guard the worker: finish_apply is the ONLY place that clears
                // `applying`, so a panic here (e.g. a poisoned lock) would otherwise
                // strand the Manager busy forever. Fold a synthetic error instead.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    host.apply_metadata_edits_cancellable(&edits, dest, keep_backup, &cancel)
                }))
                .unwrap_or_else(|_| Err(std::io::Error::other("the metadata write panicked")));
                handle.update(move |s: &mut State, _tx: &mut Tx| {
                    finish_apply(s, result, &applied_pairs);
                });
            });
        }
        None => {
            let result =
                s.host
                    .apply_metadata_edits_cancellable(&edits, dest, keep_backup, &cancel);
            finish_apply(s, result, &applied_pairs);
        }
    }
}

/// Fold a finished Apply back onto the UI thread (see [`spawn_metadata_apply`]).
/// Records the report for the in-view result panel, raises a summary toast, then
/// re-reads the library and rebuilds the review session so the applied edits drop
/// out of it (an overlay edit shows up on the very next `views_by`; an embed
/// rescan has already refreshed the projection host-side). On a hard failure
/// there is no report, so the panel clears and only the error toast remains.
pub(crate) fn finish_apply(
    s: &mut State,
    result: std::io::Result<WriteReport>,
    applied_pairs: &[(u64, metadata_manager::UiField)],
) {
    s.metadata_mgr.applying = false;
    s.metadata_mgr.apply_notice = Some(match &result {
        Ok(report) => metadata_manager::ApplyNotice::Applied {
            applied: report.applied,
            failed: report.failed.len(),
        },
        Err(err) => metadata_manager::ApplyNotice::Failed(err.to_string()),
    });
    // Bump the apply generation ONLY on a successful write: mixed into
    // library_fingerprint, it forces every memoized album/artist/track/genre
    // grouping to rebuild (the fingerprint's sampling alone can miss a handful
    // of changed tracks). A hard failure wrote nothing, so skip the rebuild.
    let wrote = result.is_ok();
    s.metadata_mgr.last_report = result.ok();
    if wrote {
        s.metadata_apply_gen = s.metadata_apply_gen.wrapping_add(1);
        // Drop the written edits ONLY when the whole batch landed: the embed backend
        // returns Ok even when some tracks are in `report.failed`, and a mid-batch
        // Cancel leaves the rest unwritten (and absent from `failed`). The report
        // exposes failed keys but not applied keys, so on any failure/cancel we keep
        // every edit for a retry (re-applying a written track is idempotent). The
        // overlay dest never fails or cancels, so a pure-overlay apply always clears.
        let cancelled = s.metadata_cancel.load(std::sync::atomic::Ordering::Relaxed);
        let fully_applied = s
            .metadata_mgr
            .last_report
            .as_ref()
            .is_none_or(|r| r.failed.is_empty());
        if fully_applied && !cancelled {
            // Remove ONLY the pairs this batch wrote, keeping any edit the user made
            // after the apply started (never in the batch, so never written).
            s.metadata_mgr.clear_applied(applied_pairs);
        }
    }
    // Refetch the library so applied overrides show and rebuild the review
    // session so applied tracks drop out of it.
    s.library = s.host.views_by(s.sort_axis);
    s.metadata_mgr.rebuild(&s.library);
}

/// Open the "remove the whole overlay?" confirm. A no-op when there is no overlay
/// to remove (the launcher button only shows then anyway).
pub(crate) fn request_remove_metadata_overlay(s: &mut State) {
    if !s.host.metadata_overlay_is_empty() {
        s.metadata_mgr.confirm_remove_overlay = true;
    }
}

/// Dismiss the remove-overlay confirm without removing anything.
pub(crate) fn cancel_remove_metadata_overlay(s: &mut State) {
    s.metadata_mgr.confirm_remove_overlay = false;
}

/// Remove the ENTIRE reversible overlay (revert every override to its scanned
/// value) and refresh the library the same way an Apply does. The audio files are
/// untouched - an embed write stays in the files with its `.bak`.
pub(crate) fn remove_metadata_overlay(s: &mut State) {
    s.metadata_mgr.confirm_remove_overlay = false;
    let removed = s.host.clear_metadata_overlay().unwrap_or(0);
    if removed == 0 {
        return;
    }
    s.metadata_apply_gen = s.metadata_apply_gen.wrapping_add(1);
    s.metadata_mgr.last_report = None;
    s.library = s.host.views_by(s.sort_axis);
    s.metadata_mgr.rebuild(&s.library);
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
            reapply_sort(s, false, true);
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
                    reapply_sort(s, false, true);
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
            reapply_sort(s, false, true);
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
    reapply_sort(s, false, true);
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
                    reapply_sort(s, false, true);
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
            reapply_sort(s, false, true);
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

/// Open or close the dev-only hardware device manager dialog (the Device button
/// next to the Settings gear). The dialog itself dismisses via its Close button,
/// an outside press, or Escape.
pub(crate) fn toggle_device_manager(s: &mut State) {
    s.devices_open = !s.devices_open;
    if s.devices_open {
        devices::check_update(s);
    }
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

/// Toggle + persist follow-default output (used by the Output settings toggle).
/// Updates the UI, writes the config, and tells the host, which re-points a
/// shared, unpinned stream to the new OS default from then on; exclusive owns
/// its device and is never retargeted.
pub(crate) fn set_follow_default(s: &mut State, on: bool) {
    tracing::info!(follow_default = on, "follow-default output toggled");
    s.follow_default = on;
    config::save_output_follow_default(on);
    s.host.set_follow_default(on);
}

/// Choose + persist the ReplayGain mode (`Off` or `Auto`). Updates the UI selection,
/// writes the config, and tells the host, which applies it to the live actor
/// immediately. The preamp control was removed, so the host always gets a 0 dB
/// offset.
pub(crate) fn set_replaygain_mode(s: &mut State, mode: ReplayGainMode) {
    s.replaygain_mode = mode;
    config::save_replaygain(mode, 0.0);
    s.host.set_replay_gain(mode, 0.0);
}

/// Flip loudness normalization on (`Auto`) or off, the single ReplayGain control
/// (Settings toggle + the signal-path chip).
pub(crate) fn toggle_replaygain(s: &mut State) {
    let next = if s.replaygain_mode == ReplayGainMode::Off {
        ReplayGainMode::Auto
    } else {
        ReplayGainMode::Off
    };
    set_replaygain_mode(s, next);
}

mod state_ops;
pub(crate) use state_ops::*;

fn view(s: &State, cx: &mut Cx<State>) -> El {
    // Drain the media wrapper's completion mailbox for a request issued BEFORE the store's
    // `on_ready` callback was wired (the first `rebind_library`/`set_app_handle`). Once wired,
    // `on_ready` is the authoritative drainer (it fires on every completion and commits animated),
    // so this steps aside: draining again here every frame would, on the instant frames a scan
    // pins at 60fps, land the decode on an instant commit before the animated `on_ready` update and
    // eat the cover's blur-up enter fade. `pump` is interior-mutable, so `&State` suffices.
    s.media.pump_fallback();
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

    // The root's committed size this frame (= the window size). The first frame has no prior
    // layout to read, so it falls back to a desktop size, a one-frame settle, invisible in the
    // running app. The width drives the responsive viewport; the scans viewer also reads the
    // height, to anchor its cursor-zoom at the pointer's offset from the window centre.
    let window_wh = cx
        .layout_size("app-root")
        .filter(|size| size[0] > 0.0 && size[1] > 0.0)
        .unwrap_or([1100.0, 720.0]);
    let window_w = window_wh[0];
    // The app-wide responsive handle for this frame, derived once from the
    // committed root width. Consumers read `vp.is_mobile()` instead of comparing
    // against a breakpoint literal (enforced by the arch test). `mobile` stays a
    // local alias because several sites below (the shell branch, the title bar)
    // already read a bool.
    let vp = ui::Viewport::from_width(window_w);
    let mobile = vp.is_mobile();

    // Whole-app zoom (Ctrl +/-/0): drive Rune's native host zoom so the ENTIRE UI (sidebar,
    // content pane and title bar together) lays out at `window / ui_zoom` and scales to fill, a
    // true reflow zoom that also goes below 100% (fit more). Rune reports the chrome and titlebar
    // insets in the zoomed view's points, so the window controls stay aligned (see
    // `views::titlebar`, which scales `titlebar_height` by the zoom per Rune's contract).
    cx.zoom(s.ui_zoom);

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
    overlays.extend(views::lyrics::sync_overlay(s, &p));
    overlays.extend(views::signal_path::overlay(s, &p));
    overlays.extend(views::titlebar::overlay(s, &p));
    // The dev-only hardware device manager dialog (returns None unless open and
    // the feature is enabled; see `crate::devices`).
    overlays.extend(views::devices::overlay(s, &p));
    overlays.extend(views::add_to_playlist::overlay(s, &p));
    // The Metadata Manager's "Fix Tags" modal workspace, then its "write to your
    // files" confirm above it (Embed/Both destinations draw over the modal).
    overlays.extend(views::metadata::overlay(s, &p, cx, scale));
    overlays.extend(views::metadata::confirm_overlay(s, &p));
    overlays.extend(views::metadata::confirm_remove_overlay(s, &p));
    // The genre multi-select popover, anchored to whichever "+ Add Genre" is open
    // (mounted at root so it escapes the modal's scroll clip).
    overlays.extend(views::metadata::genre_combo_overlay(s, &p));
    // Before the artwork dialogs, so pressing the edit-details cover opens the manage/crop
    // flow layered ABOVE this dialog (and returns to it on dismiss).
    overlays.extend(views::playlist_detail::edit_details_overlay(s, &p, scale));
    overlays.extend(views::scans::overlay(s, &p, scale, window_wh));
    overlays.extend(views::cover_viewer::overlay(s, &p, cx));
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
    // Image-decode scale for the zoomed app: Rune's `cx.zoom` scales the whole render but not
    // `env().scale`, so a cover laid out at `card_w` is drawn at `card_w * ui_zoom` on screen and
    // must be DECODED at that size. Folding the zoom into the scale the pages hand `media_card`
    // loads covers at the right resolution instead of upscaling the unzoomed texture. At 100% this
    // is a no-op (`* 1.0`).
    let scale = scale * s.ui_zoom;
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
        Route::NowPlaying => views::now_playing::page(s, p, cx, scale).grow(1.0),
        Route::Lyrics => views::lyrics::page(s, p, cx).grow(1.0),
        Route::Settings => views::settings::settings_page(s, p, cx, vp).grow(1.0),
    };
    // The whole app is zoomed through Rune's native `cx.zoom` (driven in `view`), so the page
    // lays out normally here, no per-pane scale wrapper. `min_w(0)`: the content column tracks the
    // shell's width, so a wide browse grid's min-content can't hold it open when the window shrinks
    // (reflow, don't overflow). The "couldn't play that track" notice is a bottom-right toast now
    // (views::toast), not a banner pinned above the page.
    let content = col().key("content").grow(1.0).min_h(0.0).min_w(0.0);
    content.child(page)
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
    tracing::info!("uninstalling: removing Soul Audio Player and its data on quit");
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

/// Start playing the loaded library on launch when `SOUL_AUDIO_PLAYER_AUTOPLAY` is
/// set, the hook the Linux session E2E test uses to get a track playing.
///
/// Why a hook rather than driving the UI: the end-to-end test asserts what the
/// OS media session publishes (MPRIS metadata, artwork, transport), and that
/// needs a track LOADED. Clicking a row to get there would mean injecting
/// synthetic pointer events into a compositor, a far more fragile dependency
/// than one env var, and it would test the click path rather than the thing
/// under test.
///
/// Joins the existing `SOUL_AUDIO_PLAYER_*` dev/e2e family (`SOUL_AUDIO_PLAYER_FOLDER`,
/// `SOUL_AUDIO_PLAYER_NO_UPDATE`); unset in any normal run, so a user never trips it.
/// Issues the same `PlayContext` the "Play All" pill does, so the test exercises
/// the real play path.
fn autoplay_from_env(s: &mut State) {
    if std::env::var_os("SOUL_AUDIO_PLAYER_AUTOPLAY").is_none() {
        return;
    }
    let ids: Vec<u32> = s.library.iter().map(|t| t.id).collect();
    if ids.is_empty() {
        tracing::warn!("SOUL_AUDIO_PLAYER_AUTOPLAY set but the library is empty");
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
    // Best-effort finalize whatever listen was still in progress (e.g. the
    // track playing when the window closed), so a Quit doesn't silently drop
    // it. `record()` is itself a no-op when history recording is disabled.
    if let Some(ev) = s.history.recorder_mut().finalize() {
        s.history.record(ev);
    }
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
    tracing::info!("Soul Audio Player exiting");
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
    s.tray_last_title = title.clone();
    if let Ok(guard) = TRAY.lock()
        && let Some(tray) = guard.as_ref()
    {
        systray::refresh(tray, title.as_deref(), s.playing);
    }
}

/// Push now-playing changes to the OS media session after each event is folded
/// into `State`. No-op until the session is up (`media_tx`).
fn feed_media_session(s: &mut State) {
    // Keep the tray menu's now-playing header + Play/Pause label current, gated on an actual
    // (track, playing) change so the native menu is not rebuilt every tick. Done before the
    // media-session gate below so it tracks playback even if the OS session never came up.
    #[cfg(not(target_os = "macos"))]
    {
        // Refresh on a track change, a play/pause flip, OR a retag of the SAME playing
        // track (its title changed) so a Fix-Tags edit updates the tray immediately.
        let cur_title = s
            .now_playing_id
            .and_then(|id| s.track(id))
            .and_then(|t| t.title.clone());
        if s.now_playing_id != s.tray_last_id
            || s.playing != s.tray_last_playing
            || cur_title != s.tray_last_title
        {
            refresh_tray_menu(s);
        }
    }

    let Some(tx) = s.media_tx.clone() else {
        return;
    };
    // A track that is loaded but stopped (MPRIS `Stop`, or a deck that ended)
    // is NOT the same as paused: the OS transport has a distinct Stopped
    // status. `now_playing_id.is_none()` alone misses it, because Stop leaves
    // the track loaded.
    let stopped_now = s.now_playing_id.is_none() || s.play_state == PlayState::Stopped;
    // Hash the loaded track's displayed title/artist/album so a Fix-Tags edit to the
    // currently-playing track (same id) re-pushes its metadata to the OS session.
    let cur_meta_rev = s.now_playing_id.and_then(|id| s.track(id)).map_or(0, |t| {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        t.title.hash(&mut h);
        t.artist.hash(&mut h);
        t.album.hash(&mut h);
        h.finish()
    });
    let prev = media_session::Snapshot {
        id: s.media_last_id,
        playing: s.media_last_playing,
        stopped: s.media_last_stopped,
        meta_rev: s.media_last_meta_rev,
    };
    let cur = media_session::Snapshot {
        id: s.now_playing_id,
        playing: s.playing,
        stopped: stopped_now,
        meta_rev: cur_meta_rev,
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
    s.media_last_meta_rev = cur_meta_rev;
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

/// `AppSpec::setup`: wires the app's `Waker` into the media wrapper (covers, artists,
/// custom/generated images and the album-scans gallery; cheat-sheet §5b/§6a) so a decoded cover
/// or scan wakes a redraw instead of needing a poll loop. The wrapper stays idle (`store` is
/// `None`) until the first `rebind_library` call (`reapply_sort`, below) builds it over the
/// live library.
fn setup_art(s: &mut State, waker: Waker) {
    s.media.wire(waker);
    // Spin up the off-thread browse-model builder too (F-P1), so a cold first visit to
    // Albums / Artists / an album / a playlist paints a skeleton and streams the heavy
    // O(library) build in, instead of stalling the UI thread on it.
    s.warmer.wire();
    // A SOUL_AUDIO_PLAYER_FOLDER / demo launch loads the library synchronously BEFORE the window
    // opens, so there is no deferred-scan completion to fire the first `rebind_library` that
    // builds the `MediaStore` over the live library (covers would stay unresolved -> blank).
    // Wire it now when a library is already present; a no-op for the normal deferred-scan
    // path, where `core_library()` is still empty here and the scan completion rebinds.
    if s.host.core_library().is_some() {
        s.media.rebind_library(&s.host);
    }
}

/// App zoom bounds and step (Ctrl +/-/0). 1.0 = 100 %. The whole app is zoomed through Rune's
/// native `cx.zoom` (laid out at `window / zoom` and scaled to fill), so it ranges BELOW 100 %
/// (fit more on screen) up to `MAX_ZOOM`.
const MIN_ZOOM: f32 = 0.5;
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

/// Set the app zoom and persist it (a no-op when unchanged).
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
                // arch-allow: Escape cancels keybind capture, not an action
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
                        // Append, not replace: an action can hold several chords (for
                        // example Back is Escape plus Backspace), so capturing a key adds a
                        // binding rather than overwriting the existing one(s).
                        s.shortcuts.add(action, chord);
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
        // arch-allow: modal light-dismiss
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
        // arch-allow: modal light-dismiss
        views::track_menu::close_track_menu(s);
        return true;
    }
    // Focus the Tracks filter with "/" (a focused field then consumes keys itself); not a
    // rebindable transport action, and route-specific, so it stays a dedicated branch.
    if let Key::Text(t) = &ev.key // arch-allow: route-specific search focus, not a rebindable action
        && t == "/"
        && matches!(s.route, Route::Library)
    {
        s.library_search.focused = true;
        return true;
    }
    // The rebindable transport shortcuts, dispatched through the live keybinding table so
    // what the Settings → Keyboard pane shows is exactly what fires (see `crate::shortcuts`).
    if let Some(action) = s.shortcuts.action_for(ev) {
        dispatch_shortcut(s, action, tx);
        return true;
    }
    // Content zoom (Ctrl +/-/0, ⌘ on macOS): "=" / "+" zoom in, "-" / "_" out, "0" resets to
    // 100 %. Ctrl/⌘ chords arrive as `Key::Command(char)`. Not rebindable.
    match &ev.key {
        Key::Command('=') | Key::Command('+') => set_zoom(s, stepped_zoom(s.ui_zoom, 1)), // arch-allow: non-rebindable content zoom chord
        Key::Command('-') | Key::Command('_') => set_zoom(s, stepped_zoom(s.ui_zoom, -1)), // arch-allow: non-rebindable content zoom chord
        Key::Command('0') => set_zoom(s, 1.0), // arch-allow: non-rebindable content zoom chord
        _ => return false,
    }
    true
}

/// Run the effect of a rebindable [`shortcuts::ShortcutAction`].
fn dispatch_shortcut(s: &mut State, action: shortcuts::ShortcutAction, tx: &mut Tx) {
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
        // Jump the current route's active list/grid to its top or bottom (Ctrl+Home /
        // Ctrl+End). A route with no single list to scroll (Home, Settings) is a no-op.
        A::ScrollTop => {
            if let Some(key) = scroll::scroll_key_for(s.route) {
                tx.scroll_to_y(key, 0.0);
            }
        }
        A::ScrollBottom => {
            if let Some(key) = scroll::scroll_key_for(s.route) {
                tx.scroll_to_bottom(key);
            }
        }
        // The lyrics sync nudge acts only on the lyrics page (where the Sync control
        // lives). `+`/earlier leads the lyrics, `-`/later delays them, `0` resets. Bound
        // globally but a no-op elsewhere, so the key is free on every other page.
        A::LyricsSyncEarlier => {
            if s.route == Route::Lyrics {
                set_lyrics_sync(s, s.lyrics_nudge_ms + LYRICS_SYNC_STEP_MS);
            }
        }
        A::LyricsSyncLater => {
            if s.route == Route::Lyrics {
                set_lyrics_sync(s, s.lyrics_nudge_ms - LYRICS_SYNC_STEP_MS);
            }
        }
        A::LyricsSyncReset => {
            if s.route == Route::Lyrics {
                set_lyrics_sync(s, 0);
            }
        }
        // Step back to the previous view (default Escape / Backspace). Dispatched at the
        // `action_for` site below the dropdown/scans/track-menu Escape early-returns, so Esc
        // still closes an open overlay first; Backspace is consumed by a focused text field
        // before it reaches here, so it only steps back when not typing.
        A::Back => go_back(s),
        // Undo / redo the Fix-Tags Manager's pending edits, only while it is open
        // (a no-op key everywhere else). A focused cell editor consumes the key for
        // its own text undo before this is reached, so it steps the edit history
        // only when not typing in a cell.
        A::ManagerUndo => {
            if s.metadata_mgr.open {
                s.metadata_mgr.undo();
            }
        }
        A::ManagerRedo => {
            if s.metadata_mgr.open {
                s.metadata_mgr.redo();
            }
        }
    }
}

/// One nudge step for the lyrics sync offset (ms), and the clamp bound.
pub(crate) const LYRICS_SYNC_STEP_MS: i32 = 100;
const LYRICS_SYNC_MAX_MS: i32 = 30_000;

/// Clamp and set the lyrics sync nudge (ms); the shared path for the rebindable keybinds
/// (`dispatch_shortcut`) and the Sync popover's -, + and reset buttons.
pub(crate) fn set_lyrics_sync(s: &mut State, nudge_ms: i32) {
    s.lyrics_nudge_ms = nudge_ms.clamp(-LYRICS_SYNC_MAX_MS, LYRICS_SYNC_MAX_MS);
}

/// Open the sync popover's value for typing (double-click): seed the buffer with the
/// current offset in seconds and select-all, so typing replaces it. Mirrors
/// `eq_edit_start`.
pub(crate) fn lyrics_sync_edit_start(s: &mut State) {
    commit_lyrics_sync(s);
    let secs = s.lyrics_nudge_ms as f32 / 1000.0;
    s.lyrics_sync_buf = rune::TextEdit::new(format!("{secs:.1}"));
    s.lyrics_sync_buf.focused = true;
    s.lyrics_sync_buf.anchor = 0; // caret at end, anchor at start => select-all
    s.lyrics_sync_editing = true;
}

/// Commit the typed sync offset: parse the buffer as seconds (a trailing `s` is fine)
/// and apply it clamped, then close the editor. A non-finite or unparsable value leaves
/// the offset unchanged. Mirrors `commit_eq_edit`.
pub(crate) fn commit_lyrics_sync(s: &mut State) {
    if !s.lyrics_sync_editing {
        return;
    }
    s.lyrics_sync_editing = false;
    let txt = s.lyrics_sync_buf.text.trim().trim_end_matches('s').trim();
    if let Ok(secs) = txt.parse::<f32>()
        && secs.is_finite()
    {
        set_lyrics_sync(s, (secs * 1000.0).round() as i32);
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

/// Drop one chord from an action (Settings -> Keyboard, the per-chord remove) and persist.
/// The table keeps at least one chord per action, so this is a no-op on the last one.
pub(crate) fn remove_keybind(s: &mut State, action: shortcuts::ShortcutAction, chord: rune::Chord) {
    s.shortcuts.remove(action, chord);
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

mod scenes;
pub(crate) use scenes::*;

fn main() -> anyhow::Result<()> {
    // Start heap profiling FIRST (before any app allocation) when built with `--features
    // dhat-heap`, so `dhat::Alloc` captures everything. Flushed in the `on_quit` hook.
    #[cfg(all(not(test), feature = "dhat-heap"))]
    {
        *DHAT_PROFILER.lock().expect("dhat profiler mutex") = Some(dhat::Profiler::new_heap());
    }
    // Reattach to the launching terminal's console (Windows GUI subsystem has none of
    // its own), so `--version` / `--help` and any error printed below reach the
    // terminal the user ran us from. No-op off Windows and when launched from Explorer
    // (no parent console), so a normal double-click stays windowless. Must run before
    // the first println! below.
    soul_window_icon::attach_parent_console();
    // `--uninstall`: remove the app and everything it stored, then exit,
    // before logging starts, so it doesn't recreate what it removes.
    if std::env::args().skip(1).any(|a| a == "--uninstall") {
        std::process::exit(uninstall::cli());
    }
    // Elevated helper (#37): the device manager self-elevates a fresh instance with
    // `--format-volume <letter> <label> <bytes>` to FAT32-format the device SD (a raw
    // volume write needs admin). That instance does only the format and exits here,
    // before any window opens.
    if let Some(code) = devices::format_cli() {
        std::process::exit(code);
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
        println!("soul-audio-player {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // Start file logging before anything else, so startup, every subsystem, and
    // any panic are recorded. The guard must outlive the process, binding it to
    // a named local keeps the non-blocking writer thread alive until `main` ends.
    let _log_guard = logging::init();
    // Catch termination signals before anything else, and crucially before the
    // "... starting" log below that the release e2e waits on before it sends
    // SIGTERM: registering here means the handler is always in place first, so a
    // SIGTERM/SIGINT/SIGHUP during startup exits cleanly (status 0) instead of the
    // process's default kill (-15, which the next launch would report as an
    // unclean exit). Once the app exists, `signal_quit::set_quit` below makes the
    // first signal quit it like Cmd-Q (the quit hooks run).
    #[cfg(unix)]
    signal_quit::spawn();
    let os = os_info::get();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        pid = std::process::id(),
        os = %os,
        arch = std::env::consts::ARCH,
        cpus = std::thread::available_parallelism().map_or(0, |n| n.get()),
        exe = %std::env::current_exe().map_or_default(|p| p.display().to_string()),
        rosetta = update::under_rosetta(),
        "Soul Audio Player starting",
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
    if !cfg!(debug_assertions) && !rune::single_instance("co.soulaudio.player") {
        return Ok(());
    }

    // macOS: running from a disk image, Downloads or a translocated copy. Offer
    // to move into Applications (the window's first prompt), or do it right
    // away when `SOUL_AUDIO_PLAYER_MOVE_TO_APPLICATIONS` asks (the release e2e).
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
    // Restore the persisted follow-default choice too, so a shared, unpinned
    // stream already tracks OS default-device changes from the first session if
    // the user asked for it.
    host.set_follow_default(config::load_output_follow_default());
    // Restore the persisted ReplayGain choice before any spawn, so the first
    // playback session is already normalized (the host banks it and tells the
    // actor on spawn).
    let (rg_mode, _) = config::load_replaygain();
    host.set_replay_gain(rg_mode, 0.0);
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
    if std::env::var_os("SOUL_AUDIO_PLAYER_FOLDER").is_some() {
        host.autoload_from_env()?;
        // e2e harness only (never set in normal use): start playing the loaded folder
        // from track 0, so OS-integration tests (Now Playing, media keys) can drive a
        // real playing app without UI clicks.
        if std::env::var_os("SOUL_AUDIO_PLAYER_AUTOPLAY").is_some() {
            let ids: Vec<u32> = host.views().iter().map(|t| t.id).collect();
            tracing::info!(
                tracks = ids.len(),
                "SOUL_AUDIO_PLAYER_AUTOPLAY: playing the loaded folder"
            );
            host.send(soul_player_host::Command::PlayContext { ids, start: 0 });
        }
    } else if std::env::var_os("SOUL_AUDIO_PLAYER_DEMO").is_some() {
        // Dev-only visual check: skip restoring real sources (and the scan that
        // would overwrite the seeded demo library in the init hook below).
        tracing::info!("SOUL_AUDIO_PLAYER_DEMO: skipping source restore, using the demo library");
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
            ("now-playing", scene_now_playing),
            ("now-playing-deep", scene_now_playing_deep),
            ("now-playing-empty", scene_now_playing_empty),
            ("now-playing-idle", scene_now_playing_idle),
            ("now-playing-light", scene_now_playing_light),
            ("now-playing-scans", scene_now_playing_scans),
            ("maximized", scene_maximized),
            ("settings-music", scene_settings_music),
            ("settings-music-scanning", scene_settings_music_scanning),
            ("settings-music-review", scene_settings_music_review),
            ("settings-keyboard", scene_settings_keyboard),
            ("settings-audio", scene_settings_audio),
            ("settings-audio-eq", scene_settings_audio_eq),
            (
                "settings-audio-eq-silent-high",
                scene_settings_audio_eq_silent_high,
            ),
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
            ("cover-viewer", scene_cover_viewer),
            ("album-scans", scene_album_scans),
            ("album-scans-viewer", scene_album_scans_viewer),
            ("album-scans-viewer-next", scene_album_scans_viewer_next),
            ("artists", scene_artists),
            ("artist-detail", scene_artist_detail),
            ("genres", scene_genres),
            ("metadata", scene_metadata),
            ("metadata-empty", scene_metadata_empty),
            ("metadata-search-empty", scene_metadata_search_empty),
            ("metadata-de", scene_metadata_de),
            ("metadata-es", scene_metadata_es),
            ("metadata-zh", scene_metadata_zh),
            ("metadata-cs", scene_metadata_cs),
            ("metadata-ja", scene_metadata_ja),
            ("metadata-all", scene_metadata_all),
            ("metadata-bulk", scene_metadata_bulk),
            ("metadata-genre", scene_metadata_genre),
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
            ("collapsed-detail", scene_collapsed_detail),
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
            ("playlist-edit", scene_playlist_edit),
            ("add-to-playlist-open", scene_add_to_playlist_open),
            ("artwork-crop", scene_artwork_crop),
            ("artwork-edit", scene_artwork_edit),
            ("remote-health-open", scene_remote_health_open),
        ],
        ..AppSpec::new(
            "Soul Audio Player",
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
            // Vary the Home re-roll seeds PER LAUNCH, so the random genre-discovery and
            // crate-digging picks differ each time the app opens (otherwise every launch
            // shows the same genre). `State::new`'s fixed default stays, so tests and
            // `--snap` scenes remain deterministic; only the real app seeds from the clock.
            // A nanosecond read is ample entropy; the pick layer hashes it (splitmix).
            let boot = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0u64, |d| d.as_nanos() as u64);
            s.home_seed = boot | 1;
            s.home_genre_seed = boot.rotate_left(32) | 1;
            // The radio batch sampler gets its own per-launch seed too, so a
            // queue-end radio differs run-to-run (reseed advances it from here).
            s.radio_seed = boot.rotate_left(16) | 1;
            apply_locale(&s.locale_pref);
            s.crashed_last_session = crashed_last_session;
            s.move_offer = move_offer.clone();
            // Only where the switch can actually happen: updates on, and not
            // somewhere the move prompt has to deal with first.
            s.rosetta_offer = update::under_rosetta() && s.update.supported && move_offer.is_none();
            // Set from the start (not in the first-frame update that kicks the scan off): a
            // file that launched the app arrives during AppKit's launch, before that frame.
            s.startup_scan_pending = needs_startup_scan;
            // Dev-only visual check (`SOUL_AUDIO_PLAYER_DEMO=1`): seed a synthetic library with
            // mixed-length album titles so the Albums grid can be eyeballed live without a
            // real music folder. Skips the startup scan so the seed is not clobbered.
            if std::env::var_os("SOUL_AUDIO_PLAYER_DEMO").is_some() {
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
            // Write the heap numbers + the JSON attribution before rune fast-exits (dhat-heap
            // builds only). This runs on the main thread as the app winds down, the one
            // quiescent point where dropping the profiler is safe.
            #[cfg(all(not(test), feature = "dhat-heap"))]
            {
                dhat_write_stats();
                dhat_drop_profiler();
            }
            flush_on_exit(s);
            // A confirmed uninstall goes once nothing will write again.
            uninstall::finish();
            // rune fast-exits from inside the event loop on quit (libc::_exit /
            // TerminateProcess), on EVERY platform, so `app.run()` never returns on
            // a normal quit. An install-on-quit update therefore has to run in this
            // hook, which rune always runs before the exit, or it never happens: a
            // staged "Install & Restart" / auto-update would otherwise be dropped
            // (the user quits to install and comes back to the same version). The
            // post-run call below is an idempotent backstop for the rare path where
            // the loop does return (an update is applied once; the later call is a
            // no-op).
            update::apply_pending();
            // "Move to Applications": start the moved copy now that this one
            // has let go of its session (no-op without a move).
            app_location::finish_move();
        })
        // When the window rests (hidden to the tray, minimised, or covered whole),
        // rune has already given back its own renderer/GPU memory; drop the app's
        // CPU-resident cover textures too (the decoded RGBA a `rune::Image` pins).
        // Returns false: nothing is on screen, so there is no view to redraw.
        .on_rest(|s: &mut State, _tx: &mut Tx| {
            s.media.drop_resident_textures();
            false
        });
    let ah = app.handle();
    let _ = media_ah_cell.set(app.handle());
    // Headless heap-profile capture (dhat-heap builds only): if `SOUL_DHAT_SECS` is set, quit
    // cleanly after that many seconds so the library has loaded and settled to idle, triggering
    // the `on_quit` flush that writes dhat-heap.json. A clean `tx.quit()` (not a kill) is required
    // because the profile is only written from the quit hook.
    #[cfg(all(not(test), feature = "dhat-heap"))]
    if let Some(secs) = std::env::var("SOUL_DHAT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(secs));
            // Write the heap NUMBERS (safe from any thread) and exit cleanly. We do NOT drop the
            // profiler here (that would deadlock mid-run, see `dhat_drop_profiler`), so the
            // headless capture yields dhat-stats.txt but not the JSON. `process::exit` rather
            // than `tx.quit()`: a quit posted from a background thread is not reliably drained on
            // the fast-exit app.
            dhat_write_stats();
            std::process::exit(0);
        });
    }
    // kill / Ctrl-C / a closed terminal quit like ⌘Q (quit hooks run, no crash report).
    // The signal thread was spawned early (before app construction); wire the app
    // quit action now that the handle exists.
    #[cfg(unix)]
    {
        let qh = ah.clone();
        signal_quit::set_quit(move |_| qh.quit());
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
            s.app_handle = Some(h.clone());
            // Give the new wrapper the handle too (Task 8), so its `on_ready` can schedule a
            // pump + redraw the moment a decode lands, even before the next frame's manual
            // pump (`view`) would have drained it anyway.
            s.media.set_app_handle(h);
            // The event loop runs now: install the menus with the current language
            // and state; that also gives AppKit's app-menu items their labels.
            #[cfg(target_os = "macos")]
            macos_menu::sync(s);
            // Now that the window is up (first frame painted on the count-0 Sources
            // list + empty library), run the restored library's first scan OFF the
            // main thread. Results fold in via `apply_and_save` and the title-bar
            // activity widget animates meanwhile, no blocked first paint (#102).
            if needs_startup_scan {
                // Each configured local root shows its own "Scanning…" line during the
                // restored library's first scan, not just the global title-bar widget.
                let local_roots: Vec<PathBuf> = s
                    .sources
                    .iter()
                    .filter(|x| matches!(x.kind, soul_player_host::SourceKind::Local { .. }))
                    .map(|x| x.path.clone())
                    .collect();
                let warm_roots = local_roots.clone();
                mark_sources_scanning(s, local_roots);
                // Warm start + streaming. FIRST, publish the persisted library index as partial
                // #0 so the restored library is browsable in ~tens of ms instead of staying an
                // empty skeleton until the whole rescan finishes: a restored root is WARM (it has
                // a persisted scan cache), and a warm root emits no streaming previews (its id
                // reconciliation needs the whole file set), so without this the library only
                // appears when the rescan completes. THEN the authoritative streaming rescan runs,
                // reconciling any changes in place. A first-ever launch has no cache, so the warm
                // publish is a no-op and the COLD scan streams folder-by-folder as before.
                scan_in_background_streaming(
                    s,
                    move |host, on_partial| {
                        warm_publish(host, &warm_roots, on_partial);
                        host.rescan_sources_streaming(on_partial)
                    },
                    apply_partial,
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
    // The dev-only hardware device manager's USB hotplug watch (debug builds, or
    // SOUL_AUDIO_PLAYER_DEVICE_MANAGER set): feeds connect/disconnect into State.devices.
    devices::start(app.handle());
    // Persist completed loudness analyses OFF the pump thread. The subscriber below runs on the
    // backend's pump thread (under the fan-out lock), and `record_loudness*` does a blocking file
    // append + flush. In `Full` analysis mode that lands DURING playback, so a slow or stalling disk
    // write there could stall the pump past the audio ring depth and glitch. Hand the write to a
    // dedicated thread via an unbounded channel so the subscriber stays non-blocking; the thread
    // drains + appends at its own pace.
    enum LoudWrite {
        Keyed(u64, TrackLoudness),
        Pathed(PathBuf, TrackLoudness),
    }
    let loud_tx = {
        let (tx, rx) = std::sync::mpsc::channel::<LoudWrite>();
        std::thread::spawn(move || {
            for w in rx {
                match w {
                    LoudWrite::Keyed(key, l) => config::record_loudness_v2(key, &l),
                    LoudWrite::Pathed(p, l) => config::record_loudness(&p, &l),
                }
            }
        });
        tx
    };
    host.subscribe(move |ev: Event| {
        // Persist a completed background analysis to the on-disk cache (best-effort, OFF the pump
        // thread via `loud_tx`) so it seeds the NEXT launch; the fold into playback is the backend's,
        // already in its in-memory cache. Keyed by the retag-stable audio key (`loudness.v2.tsv`) so
        // it survives a move/retag; a keyless track (`audio_key == 0`, ephemeral) falls back to path.
        if let Event::TrackLoudnessAnalyzed {
            path,
            loudness,
            audio_key,
        } = &ev
        {
            let _ = if *audio_key != 0 {
                loud_tx.send(LoudWrite::Keyed(*audio_key, *loudness))
            } else {
                loud_tx.send(LoudWrite::Pathed(path.clone(), *loudness))
            };
        }
        ah.update(move |s: &mut State, tx: &mut Tx| {
            let prev_track = s.now_playing_id;
            // Capture BEFORE `apply` overwrites it: the queue-end radio trigger
            // keys on the Playing -> Stopped transition (the backend has no
            // distinct queue-ended event), so it needs the outgoing state.
            let prev_playing = s.playing;
            s.apply(&ev);
            // `prev_track` is the now-playing id captured BEFORE `apply` cleared
            // it on a Stopped tick; it seeds the finished-context radio batch.
            s.maybe_start_radio(prev_playing, prev_track);
            feed_media_session(s); // publish now-playing changes to the OS session
            // Fast-moving numeric fields (progress, spectrum) must not animate, so each frequent
            // tick lands instantly. BUT a TRACK CHANGE must be allowed to animate: the Now Playing
            // cover crossfade and backdrop colour morph are driven by `now_playing_id`, and forcing
            // the whole transaction instant was snapping them (no transition). So keep instant only
            // while the track is unchanged.
            if s.now_playing_id == prev_track {
                tx.instant();
            } else {
                // Track changed: refresh the single-slot lyrics cache (kicks an
                // off-thread fetch + parse for the new track) and reset the centred
                // line so the new lyrics auto-centre from the top.
                s.lyrics_scroll_primed = false;
                s.lyrics_active = None;
                s.lyrics_autoscroll = true;
                s.lyrics_hovered = None;
                s.hovered_cover = None;
                s.media.clear_animated();
                s.lyrics
                    .sync_now_playing(s.now_playing_id, &s.host, s.app_handle.as_ref());
            }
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
    // Window + taskbar icon: the Soul Audio Player logo, set at runtime (the packaged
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
    // Backstop only: the on_quit hook already installed any staged update before
    // rune's fast exit, on every platform. This covers the rare path where the
    // run loop returns without a fast exit (apply_pending is idempotent: the
    // staged update is taken once, so this is a no-op after on_quit ran).
    uninstall::finish();
    update::apply_pending();
    app_location::finish_move();
    Ok(())
}

#[cfg(test)]
mod tests;
