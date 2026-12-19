//! Settings persistence: one structured `config.toml` in the user's config dir,
//! (de)serialised via serde, the best-practice shape (a single typed file in the
//! OS config dir) replacing the earlier scattered plain-text files, which this
//! migrates from on first run. App-level on purpose: it keeps `soul-player-host`
//! pure (no I/O, no config-path knowledge). Best-effort throughout: a missing or
//! unreadable config loads as defaults, and a failed save never breaks the UI.
//!
//! The per-setting `load_*`/`save_*` API is kept; each `save_*` does a
//! load-modify-write of the one file (it's tiny, and the UI is single-threaded).
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use soul_player_host::{
    Band, BandKind, DspChain, DspUnit, EqUnit, Identity, MAX_BANDS, MetaDest, Metadata, Profile,
    ProfileSet, ReplayGainMode, SCAN_CACHE_VERSION, ScanCache, ScanStatePersister, TrackLoudness,
    default_bands,
};
// The persisted profile/chain exchange format now lives in the shared `soul-audio-dsp`
// crate (re-exported through the host), so the DAP reads the identical shapes. This
// module keeps only the file I/O over them.
use soul_player_host::format::{BandCfg, DspUnitCfg, ProfileCfg, ProfileSetCfg};

use crate::views::sidebar::{DEFAULT_WIDTH, MAX_WIDTH, MIN_WIDTH};

/// A process-wide lock serialising tests that touch PROCESS-GLOBAL state, e.g.
/// `update::AUTO_INSTALL` or another static a test flips and asserts. Config
/// files need no lock: each test thread has its own config dir (see
/// [`soul_player_dir`]).
#[cfg(test)]
static PROCESS_GLOBALS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Serialize a test against every other test that touches process-global state
/// (see [`PROCESS_GLOBALS_TEST_LOCK`]): returns a guard to bind for the test's
/// duration (`let _g = config::use_test_config_dir();`). Poisoning is ignored
/// (one failing test must not cascade into the rest). The name predates the
/// per-thread config dirs; the dir itself needs no opt-in any more.
#[cfg(test)]
pub(crate) fn use_test_config_dir() -> std::sync::MutexGuard<'static, ()> {
    PROCESS_GLOBALS_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// A process-wide lock serialising every test whose assertions depend on the
/// GLOBAL i18n locale. `rust_i18n::set_locale` sets a single process-wide
/// locale, so a test that sweeps non-"en" locales (the per-locale layout
/// overflow tests) running concurrently with one asserting a specific
/// localised string (e.g. a "Streams from …" tooltip) lets the sweeper flip
/// the locale mid-frame of the asserting test, the i18n test flake. Any test
/// that sets a non-default locale OR asserts localised text must hold this.
#[cfg(test)]
static LOCALE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Isolate a test from the shared global locale: acquire the process-wide
/// [`LOCALE_TEST_LOCK`] and set `locale`, returning the guard. Bind it for the
/// test's duration (`let _locale = config::use_test_locale("en");`) so no
/// concurrent locale-sensitive test can observe or clobber the locale while it
/// renders and asserts. A sweeper may set further locales while holding the
/// guard. Dropping the guard (also while unwinding from a panic) resets the
/// locale to `en` before releasing the lock, so no test leaks its language.
/// Poisoning is ignored (one failing test must not cascade). Acquire this BEFORE
/// [`use_test_config_dir`] when a test needs both, so the two locks are always
/// taken in the same order (no deadlock).
#[cfg(test)]
pub(crate) fn use_test_locale(locale: &str) -> TestLocale {
    let lock = locale_test_lock();
    rust_i18n::set_locale(locale);
    TestLocale { _lock: lock }
}

/// The guard [`use_test_locale`] returns: holds [`LOCALE_TEST_LOCK`] and resets
/// the global locale to `en` on drop.
#[cfg(test)]
pub(crate) struct TestLocale {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for TestLocale {
    fn drop(&mut self) {
        // Runs before the `_lock` field drops, so the reset happens under the lock.
        rust_i18n::set_locale("en");
    }
}

/// Acquire [`LOCALE_TEST_LOCK`] without touching the locale (poisoning ignored),
/// for a test that only reads the global locale.
#[cfg(test)]
pub(crate) fn locale_test_lock() -> std::sync::MutexGuard<'static, ()> {
    LOCALE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A test thread's own config dir: created lazily on the first
/// [`soul_player_dir`] call and deleted when the thread exits.
#[cfg(test)]
struct ThreadConfigDir(PathBuf);

#[cfg(test)]
impl Drop for ThreadConfigDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
thread_local! {
    static THREAD_CONFIG_DIR: ThreadConfigDir = {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "soul-audio-player-test-{}-t{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        ThreadConfigDir(dir)
    };
}

/// The app's config directory. In production it is `<os-config>/soul-audio-player`.
///
/// In a **test build it is a throwaway temp dir of the calling THREAD** (never
/// the user's real config): libtest runs each test on its own thread, so every
/// test starts from an empty config dir and sees only its own writes, with no
/// opt-in and no lock. The dir is deleted when the thread exits. A thread a test
/// spawns gets its own dir too, so a test must not expect a spawned thread to
/// see its settings.
///
/// `pub(crate)`: the playlist store (`playlists::store`) and the cover store
/// (`covers`) live under it, so they get the same test/production split.
#[cfg(test)]
pub(crate) fn soul_player_dir() -> Option<PathBuf> {
    Some(THREAD_CONFIG_DIR.with(|d| d.0.clone()))
}

#[cfg(not(test))]
pub(crate) fn soul_player_dir() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("soul-audio-player"))
}

/// `<config>/soul-audio-player/config.toml`: the one settings file.
fn config_path() -> Option<PathBuf> {
    Some(soul_player_dir()?.join("config.toml"))
}

/// `<config>/soul-audio-player/history.bin`: the listening-history log.
pub(crate) fn history_path() -> Option<PathBuf> {
    Some(soul_player_dir()?.join("history.bin"))
}

/// The on-disk settings. `#[serde(default)]` fills any field a config written by
/// an older build omits, so new settings never break an existing file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    /// Watched music folders (stored as strings, `PathBuf` isn't TOML-native).
    sources: Vec<String>,
    /// Persisted remote-source server base URLs (no trailing slash), so a
    /// restart can reconnect them. The OAuth refresh token itself is never
    /// stored here, it lives in the OS keychain, keyed by the same URL (see
    /// `soul_player_host::remote::KeyringStore`). A config written before
    /// remote sources existed loads this as empty (struct-level
    /// `#[serde(default)]`).
    remotes: Vec<String>,
    /// Server URLs (a subset of `remotes`) the user has disabled. Absent in
    /// old configs → everything enabled, the same "store the *disabled*
    /// subset" convention `sources_disabled` uses for local folders, so a
    /// remote added before this field existed loads enabled.
    #[serde(default)]
    remotes_disabled: Vec<String>,
    /// Theme preference: `system` | `light` | `dark`. Legacy, kept only to
    /// migrate into `active_theme` on the first load after this upgrade.
    theme: String,
    /// Selected theme: `system` | `day` | `night` | a custom theme id. The
    /// source of truth for the palette; migrated from `theme` when absent.
    #[serde(default)]
    active_theme: String,
    /// Resizable sidebar width (clamped to the legal range on load).
    sidebar_width: f32,
    /// Whether the sidebar is collapsed to its rail.
    sidebar_collapsed: bool,
    /// Content-pane zoom factor (Ctrl +/-/0), 1.0 = 100%. Clamped on load.
    ui_zoom: f32,
    /// UI language preference: `system` | `en` | `de` | `es` | `zh` | `cs`.
    locale: String,
    /// Primary nav items the user has hidden (by id: `home`/`albums`/`artists`/
    /// `tracks`). Empty = all shown. Storing the *hidden* set means a new nav
    /// item added in a later build defaults to visible.
    nav_hidden: Vec<String>,
    /// Paths (a subset of `sources`) the user has disabled. Absent in old configs
    /// → everything enabled. Storing the *disabled* subset keeps migration free.
    sources_disabled: Vec<String>,
    /// Managed-library destination folder (empty = unset). The write-path
    /// organizer copies / moves added files here.
    managed_library_path: String,
    /// Managed-library template PRESET id (e.g. `"artist-album"`): the folder
    /// layout the organizer arranges files into. Stored as the preset id, not the
    /// raw template string, so a later build can tweak a preset's template freely.
    managed_library_template: String,
    /// Managed-library file strategy: `"copy"` (keep the source) or `"move"`.
    managed_library_strategy: String,
    /// The DSP chain: an ordered list of typed DSP units the signal flows through
    /// (EQ is the only kind today). A future "audio profile" can bundle this whole
    /// list. Empty + legacy EQ fields present → migrated to a single unit on load.
    /// Kept under the on-disk key `eq_units` so configs from before the typed-unit
    /// migration load unchanged.
    eq_units: Vec<DspUnitCfg>,
    /// Legacy single-EQ fields (pre-chain), kept for one-time migration into
    /// `eq_units`. New saves leave them at defaults.
    eq_enabled: bool,
    eq_preamp: f32,
    eq_bands: Vec<BandCfg>,
    /// Library "indexing speed": `auto` | `max` | `gentle`. Controls how much
    /// parallelism the scanner uses; `auto` follows live CPU load.
    indexing_mode: String,
    /// Background loudness analysis mode: `off` | `throttled` | `full`. Controls the
    /// scan-time Tier-2 loudness sweep that fills the library loudness/DR column.
    loudness_analysis: String,
    /// Saved audio profiles: each a named snapshot of the whole DSP chain. The
    /// *active* profile's chain is the live one (and is mirrored into `eq_units`
    /// above for backward-compat). Empty in configs written before profiles existed
    /// → migrated to one `"Default"` profile from `eq_units` on load.
    profiles: Vec<ProfileCfg>,
    /// Index of the active profile within `profiles` (clamped on load).
    active_profile: usize,
    /// Last window geometry, restored on the next launch. Absent on a fresh
    /// install → the window opens at its default placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window: Option<WindowGeometry>,
    /// Which date the UI treats as an album's "year" (display + discography
    /// sort): the original first-release date, or this particular release's
    /// own date. `#[serde(default)]` so a config written before this setting
    /// existed loads as `Original` (the field-level default below mirrors the
    /// struct-level one for clarity).
    #[serde(default)]
    album_year_source: AlbumYearSource,
    /// Whether the library track list shows the per-track loudness columns (DR +
    /// integrated LUFS). `#[serde(default = "default_true")]` so a config written
    /// before this setting loads as shown, the long-standing behaviour (a bare
    /// `#[serde(default)]` would wrongly default a missing bool to `false`).
    #[serde(default = "default_true")]
    show_loudness_columns: bool,
    /// Settings → Updates: check for updates at launch and on a schedule. Default
    /// on (`default_true`, so a config from before this setting keeps checking).
    #[serde(default = "default_true")]
    update_auto_check: bool,
    /// Settings → Updates: download a found update in the background and install
    /// it when the app is next quit. Opt-in (default off).
    #[serde(default)]
    update_auto_install: bool,
    /// macOS: the bundle path the user chose to keep the app at ("Keep Here" on
    /// the Move to Applications prompt), so that folder isn't asked about again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    move_prompt_kept: Option<String>,
    /// Settings → Keyboard: the user's rebound shortcuts, as `action-id -> canonical
    /// chord string` (see `crate::shortcuts`). Only CHANGED bindings are stored, so new
    /// defaults still take effect; a config from before rebinding loads this as empty.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    keybinds: HashMap<String, String>,
    /// Settings → Behavior: when the window is closed, keep Soul Audio Player running in
    /// the system tray (still playing) instead of quitting. Opt-in (default off), so a
    /// config from before this setting keeps the long-standing "close quits" behaviour.
    #[serde(default)]
    minimize_to_tray: bool,
    /// Whether the one-time "still running in the tray" hint has been shown. Set the
    /// first time the window hides to the tray so the hint never repeats. Default off.
    #[serde(default)]
    tray_hint_seen: bool,
    /// Settings -> Music Data: record what you listen to on this device. Opt-in
    /// (default off), so a config from before this setting keeps tracking off.
    #[serde(default)]
    history_enabled: bool,
    /// Settings -> Music Data: after the queue ends, autoplay a radio of similar
    /// tracks. Opt-in (default off), so an older config keeps it off.
    #[serde(default)]
    radio_autoplay: bool,
    /// Settings -> Music Data: also report plays of a remote source's tracks to
    /// that server (per-user history). Requires `history_enabled`. Opt-in.
    #[serde(default)]
    history_share_with_servers: bool,
    /// Settings -> Music Data: auto-prune token: `off` | `6m` | `1y` | `2y`.
    /// Default `off` (keep everything). Mapped by the settings view.
    #[serde(default = "default_history_retention")]
    history_retention: String,
    /// DEPRECATED (superseded by `artist_credit_view`): the old binary album-artists-only
    /// grouping flag. Still read so a pre-enum config migrates: `true` -> `Main`, `false`
    /// -> `AllCredits`. New writes set `artist_credit_view` and keep this in sync.
    #[serde(default)]
    album_artists_only: bool,
    /// Settings → Appearance: which artist credits the Artists list groups by (Roon-style
    /// Main / Performers / All-credits). `None` in a pre-enum config -> migrated from
    /// `album_artists_only` on load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    artist_credit_view: Option<ArtistCreditView>,
    /// Settings → Appearance (dev builds only): hide the dev-only Devices button in
    /// the sidebar. The device manager itself is gated by `crate::devices::enabled`;
    /// this just removes the button for developers who do not want it taking up room.
    /// Opt-in (default off = the button shows whenever the manager is enabled).
    #[serde(default)]
    hide_device_manager: bool,
    /// Settings -> Music Data: the Metadata Manager's default write destination for a
    /// FRESH review session: `"overlay"` | `"embed"` | `"both"`. Stored as a token rather
    /// than the host's `MetaDest` directly (`soul-player-host` carries no serde dependency
    /// for its own types); mapped at the `load_`/`save_metadata_default_dest` boundary.
    /// Default `"overlay"`, the safe, reversible choice.
    #[serde(default = "default_metadata_default_dest")]
    metadata_default_dest: String,
    /// Settings -> Music Data: keep a `.bak` of each original file when the Metadata
    /// Manager writes to the Embed/Both destination. Default on: the embed write is
    /// otherwise irreversible, so losing the backup must be an explicit opt-out, not a
    /// forgotten default.
    #[serde(default = "default_true")]
    metadata_embed_backup: bool,
}

/// serde field default for a bool that should default to `true` when absent from an
/// older config (plain `#[serde(default)]` gives `false`).
fn default_true() -> bool {
    true
}

/// serde field default for `history_retention`: `"off"` (keep everything) when
/// absent from an older config.
fn default_history_retention() -> String {
    "off".into()
}

/// serde field default for `metadata_default_dest`: `"overlay"` (the safe,
/// reversible destination) when absent from an older config.
fn default_metadata_default_dest() -> String {
    "overlay".into()
}

/// Settings → Appearance: which artist credits the Artists list groups by (Roon-style).
/// Persisted. Defaults to `AllCredits` (the long-standing "every performing credit"
/// behaviour, == the old `album_artists_only = false`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArtistCreditView {
    /// Album-artists only (the cleanest list).
    Main,
    /// Album-artists + featured + performers (performing credits; excludes
    /// composer/production). The default: it matches the long-standing "every
    /// performing credit is browsable" behaviour without flooding the grid with
    /// composers/producers.
    #[default]
    Performers,
    /// Every credited artist, including composers, producers, and remixers.
    AllCredits,
}

/// Which date an album's "year" is read from: the track's original
/// first-release date, or the specific release/reissue it was sourced from.
/// Persisted; defaults to `Original` (the long-standing, expected behaviour).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlbumYearSource {
    #[default]
    Original,
    Release,
}

/// A persisted window rectangle (outer position + content size) and maximized
/// state, so the app reopens where and how the user left it. Physical desktop
/// pixels, matching Rune's `WindowPlacement` / `WindowOptions`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    #[serde(default)]
    pub maximized: bool,
}

/// Decide the geometry to persist from the current window placement plus whatever
/// was saved before. Pure so it can be unit-tested without a live window.
///
/// - Minimized: return `None`, a minimized rect would poison the saved "normal"
///   geometry, and there's nothing useful to restore to.
/// - Maximized: keep the previously-saved *normal* rect (un-maximize returns
///   there) and only flip the `maximized` flag; if nothing was saved yet, fall
///   back to the current rect.
/// - Normal: store the current rect with `maximized = false`.
fn geometry_to_save(
    pos: (i32, i32),
    size: (u32, u32),
    maximized: bool,
    minimized: bool,
    prev: Option<WindowGeometry>,
) -> Option<WindowGeometry> {
    if minimized {
        return None;
    }
    let current = WindowGeometry {
        x: pos.0,
        y: pos.1,
        w: size.0,
        h: size.1,
        maximized: false,
    };
    if maximized {
        Some(WindowGeometry {
            maximized: true,
            ..prev.unwrap_or(current)
        })
    } else {
        Some(current)
    }
}

/// A connected display's bounds in physical desktop pixels (origins may be
/// negative on multi-monitor layouts). `primary` marks the fallback display used
/// when a restored window overlaps none.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayBounds {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub primary: bool,
}

/// Adjust a restored window rect so it stays visible on a currently-connected
/// display. Picks the display with the largest overlap and clamps the window
/// fully inside it; if the saved rect overlaps NONE (e.g. an external monitor was
/// unplugged, or the resolution shrank), it is centered on the primary display.
/// With no display info (enumeration failed / headless), the geometry is returned
/// unchanged, better to trust the saved position than to force-move the window.
fn clamp_to_displays(geom: WindowGeometry, displays: &[DisplayBounds]) -> WindowGeometry {
    if displays.is_empty() {
        return geom;
    }
    // The display the window mostly sits on; ties resolve to any max (all equal).
    let best = displays
        .iter()
        .max_by_key(|d| overlap_area(&geom, d))
        .expect("displays is non-empty");
    if overlap_area(&geom, best) > 0 {
        fit_into(geom, best)
    } else {
        // Overlaps nothing (unplugged monitor / resolution change) → recenter.
        let primary = displays.iter().find(|d| d.primary).unwrap_or(&displays[0]);
        center_on(geom, primary)
    }
}

/// Area (physical px²) the window rect and a display share; 0 if disjoint. Widened
/// to i64 so a 4K-scale rect can't overflow.
fn overlap_area(g: &WindowGeometry, d: &DisplayBounds) -> i64 {
    let (gx, gy) = (i64::from(g.x), i64::from(g.y));
    let (dx, dy) = (i64::from(d.x), i64::from(d.y));
    let ix = (gx + i64::from(g.w)).min(dx + i64::from(d.w)) - gx.max(dx);
    let iy = (gy + i64::from(g.h)).min(dy + i64::from(d.h)) - gy.max(dy);
    ix.max(0) * iy.max(0)
}

/// Shrink the window to the display if larger, then slide it fully inside.
fn fit_into(g: WindowGeometry, d: &DisplayBounds) -> WindowGeometry {
    let (w, h) = (g.w.min(d.w), g.h.min(d.h));
    WindowGeometry {
        x: g.x.clamp(d.x, d.x + (d.w - w) as i32),
        y: g.y.clamp(d.y, d.y + (d.h - h) as i32),
        w,
        h,
        maximized: g.maximized,
    }
}

/// Center the window on the display (shrinking to fit first).
fn center_on(g: WindowGeometry, d: &DisplayBounds) -> WindowGeometry {
    let (w, h) = (g.w.min(d.w), g.h.min(d.h));
    WindowGeometry {
        x: d.x + ((d.w - w) / 2) as i32,
        y: d.y + ((d.h - h) / 2) as i32,
        w,
        h,
        maximized: g.maximized,
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            remotes: Vec::new(),
            remotes_disabled: Vec::new(),
            theme: "system".into(),
            active_theme: String::new(),
            sidebar_width: DEFAULT_WIDTH,
            sidebar_collapsed: false,
            ui_zoom: 1.0,
            locale: "system".into(),
            nav_hidden: Vec::new(),
            sources_disabled: Vec::new(),
            managed_library_path: String::new(),
            managed_library_template: "artist-album".into(),
            managed_library_strategy: "copy".into(),
            eq_units: Vec::new(),
            eq_enabled: false,
            eq_preamp: 0.0,
            eq_bands: Vec::new(),
            indexing_mode: "auto".into(),
            loudness_analysis: "throttled".into(),
            profiles: Vec::new(),
            active_profile: 0,
            window: None,
            album_year_source: AlbumYearSource::Original,
            show_loudness_columns: true,
            update_auto_check: true,
            update_auto_install: false,
            move_prompt_kept: None,
            keybinds: HashMap::new(),
            minimize_to_tray: false,
            tray_hint_seen: false,
            history_enabled: false,
            radio_autoplay: false,
            history_share_with_servers: false,
            history_retention: "off".into(),
            album_artists_only: false,
            artist_credit_view: None,
            hide_device_manager: false,
            metadata_default_dest: "overlay".into(),
            metadata_embed_backup: true,
        }
    }
}

thread_local! {
    /// Parsed-[`Config`] cache for [`load`], keyed by the file's `(path, mtime, len)`. Module-
    /// scoped (not inside `load`) so [`save`] can invalidate it. Thread-local so the per-thread
    /// test config dirs stay isolated.
    static CONFIG_CACHE: std::cell::RefCell<Option<(PathBuf, std::time::SystemTime, u64, Config)>> =
        const { std::cell::RefCell::new(None) };
}

/// Load the config, memoized by the file's `(path, mtime, len)`. The cold-start path calls
/// `load()` ~15x for one unchanged file (every `load_*` getter parses the whole TOML), and each
/// `save_*` is a load-modify-write; parsing once per file version turns that startup burst into a
/// single parse + cheap `Config` clones. Any `save` writes atomically (temp + rename -> a new
/// mtime), so the next `load` re-parses on its own. Thread-local, so the per-thread test config
/// dirs ([`THREAD_CONFIG_DIR`]) each keep their own cache and never bleed across tests.
fn load() -> Config {
    // Only memoize when the file exists + stats cleanly; the missing-file first-run path
    // (migrate_legacy) is rare and cheap, so it stays uncached.
    if let Some(p) = config_path()
        && let Ok(meta) = std::fs::metadata(&p)
        && let Ok(mtime) = meta.modified()
    {
        let len = meta.len();
        if let Some(hit) = CONFIG_CACHE.with_borrow(|c| {
            c.as_ref()
                .filter(|(cp, cm, cl, _)| *cp == p && *cm == mtime && *cl == len)
                .map(|(_, _, _, cfg)| cfg.clone())
        }) {
            return hit;
        }
        let cfg = load_uncached();
        CONFIG_CACHE.with_borrow_mut(|c| *c = Some((p, mtime, len, cfg.clone())));
        return cfg;
    }
    load_uncached()
}

/// Parse the config from disk (no cache): defaults if missing/garbled, migrating the pre-TOML
/// plain-text files (`sources.txt`/`theme.txt`/`sidebar.txt`) on first run.
fn load_uncached() -> Config {
    let mut cfg = if let Some(p) = config_path()
        && let Ok(body) = std::fs::read_to_string(&p)
        && let Ok(cfg) = toml::from_str::<Config>(&body)
    {
        cfg
    } else {
        migrate_legacy().unwrap_or_default()
    };
    migrate_theme(&mut cfg);
    cfg
}

/// One-time migration: the old `theme` ("system"/"light"/"dark") becomes
/// `active_theme` ("system"/"day"/"night") when the new key is absent.
fn migrate_theme(cfg: &mut Config) {
    if cfg.active_theme.is_empty() {
        cfg.active_theme = match cfg.theme.as_str() {
            "light" => "day",
            "dark" => "night",
            _ => "system",
        }
        .to_string();
    }
}

/// Write `bytes` to `path` atomically: write a sibling temp file, then rename it
/// over `path`. `fs::rename` replaces the destination atomically on both Unix and
/// Windows (MoveFileEx + REPLACE_EXISTING), and the temp sits beside the target on
/// the same filesystem, so a crash mid-write can never truncate an existing file: a
/// reader sees the old complete file or the new one, never a half-written one. The
/// temp is removed on a rename failure. Shared by every config save below; a plain
/// `fs::write` would leave a truncated config.toml on a crash, dropping ALL settings
/// on the next load (the whole file is load-modify-written for each setting). The
/// caller ensures the parent dir exists.
fn atomic_write(path: &Path, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Write `bytes` to `path` **durably**: write a sibling temp file, `fsync` it, then
/// atomically rename it over the target and run the post-rename durability barrier
/// ([`fsync_target_and_parent`]). Stronger than [`atomic_write`], which only
/// guarantees a reader never sees a torn file: a crash right after the rename can
/// still drop the new contents, or the rename's directory entry, from the OS
/// write-back cache. This is for the one piece of state that must never be lost
/// once something depending on it has happened, the per-root library [`Identity`]:
/// a bake carrying freshly minted uids is published only after
/// [`persist_identity`](FileScanState::persist_identity) returns `Ok`. So **every**
/// durability step's error is propagated, including the barrier's: a failed barrier
/// fails the write, and the host then holds the bake rather than hand out uids whose
/// identity may not survive a crash (which would let the next scan re-mint and
/// reuse them in the SAME namespace, a true uid reuse, not the safe fresh-namespace
/// reset). On unix the barrier fsyncs the parent directory so the rename's directory
/// entry is durable; on Windows there is no portable directory fsync, so the
/// rename's durability rests on NTFS write ordering and the barrier re-fsyncs the
/// file. The temp is removed on any failure. The caller ensures the parent dir
/// exists.
pub fn durable_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    durable_write_barriered(path, bytes, fsync_target_and_parent)
}

/// [`durable_write`] with the post-rename durability barrier injected, so a test can
/// make the barrier fail and assert its error is propagated (never swallowed).
fn durable_write_barriered(
    path: &Path,
    bytes: &[u8],
    barrier: impl Fn(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // Write + fsync the whole contents to the temp file before renaming it into
    // place, so the rename can only ever expose complete, on-disk bytes.
    {
        let mut f = std::fs::File::create(&tmp)?;
        if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    // The rename's directory entry (and, belt-and-braces, the file) is not durable
    // until the barrier returns. Its error is PROPAGATED, not swallowed: a failed
    // barrier means the write may not survive a crash, so the caller must treat the
    // identity as unpersisted and hold the bake.
    barrier(path)
}

/// The post-rename durability barrier: re-fsync the renamed target, and on unix
/// fsync the parent directory so the rename's directory entry is durable. The file
/// is reopened with write access so `FlushFileBuffers` is permitted on Windows (a
/// read-only handle refuses it). Windows has no portable directory fsync, so the
/// rename's durability there rests on NTFS write ordering.
fn fsync_target_and_parent(path: &Path) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .sync_all()?;
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// Write the config as pretty TOML (best-effort).
fn save(cfg: &Config) {
    if let Some(p) = config_path() {
        save_to(&p, cfg);
    }
    // Invalidate the parse cache so the next `load` re-reads the just-written file. Robust even
    // if a same-second, same-length rewrite would not change the `(mtime, len)` key.
    CONFIG_CACHE.with_borrow_mut(|c| *c = None);
}

/// Write `cfg` as pretty TOML to `path` (best-effort), atomically: into a
/// temp file beside it, then renamed over it, so a crash or a concurrent read
/// never sees a truncated config (a torn file would load as defaults and the
/// next save would persist them, losing every setting). If the rename fails
/// (on Windows a scanner or another instance may hold the file open), it
/// falls back to writing `path` in place, so a save is never silently lost.
fn save_to(path: &Path, cfg: &Config) {
    save_to_with(path, cfg, |from, to| std::fs::rename(from, to));
}

/// [`save_to`] with the rename step injected, so a test can make it fail.
fn save_to_with(
    path: &Path,
    cfg: &Config,
    rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let Ok(body) = toml::to_string_pretty(cfg) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(
        ".{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let tmp = PathBuf::from(tmp);
    let atomic = std::fs::write(&tmp, &body).and_then(|()| rename(&tmp, path));
    if let Err(err) = atomic {
        // Never lose the save: write in place instead (not atomic, but the
        // settings land), and drop the temp file.
        let _ = std::fs::remove_file(&tmp);
        tracing::warn!(error = %err, "atomic config save failed; writing config.toml in place");
        if let Err(err) = std::fs::write(path, &body) {
            tracing::warn!(error = %err, "could not save config.toml");
        }
    }
}

/// Build a `Config` from the legacy plain-text files if any are present, and
/// persist it as `config.toml` so the migration happens exactly once.
fn migrate_legacy() -> Option<Config> {
    let dir = soul_player_dir()?;
    let mut cfg = Config::default();
    let mut found = false;
    if let Ok(s) = std::fs::read_to_string(dir.join("sources.txt")) {
        cfg.sources = s
            .lines()
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect();
        found = true;
    }
    if let Ok(s) = std::fs::read_to_string(dir.join("theme.txt")) {
        cfg.theme = s.trim().to_string();
        found = true;
    }
    if let Ok(s) = std::fs::read_to_string(dir.join("sidebar.txt")) {
        let mut lines = s.lines();
        if let Some(w) = lines.next().and_then(|l| l.trim().parse::<f32>().ok()) {
            cfg.sidebar_width = w.clamp(MIN_WIDTH, MAX_WIDTH);
        }
        cfg.sidebar_collapsed = lines.next().is_some_and(|l| l.trim() == "collapsed");
        found = true;
    }
    found.then(|| {
        save(&cfg);
        cfg
    })
}

// --- per-setting API (each save_* load-modify-writes the one file) ---

/// The saved watched folders (empty if none). Superseded by
/// [`load_sources_with_enabled`]; retained for back-compat (and the config tests).
#[allow(dead_code)]
pub fn load_sources() -> Vec<PathBuf> {
    load().sources.into_iter().map(PathBuf::from).collect()
}

/// Persist the watched folders. Only UTF-8-representable paths are saved, the
/// rare non-UTF-8 path is skipped rather than corrupting the file. This plain
/// source-list save carries no per-source enabled info, so it clears any stored
/// disabled subset (everything becomes enabled) rather than stranding a stale
/// flag; `save_sources_enabled` is the enabled-aware counterpart. Retained for
/// back-compat (and exercised by the config tests).
#[allow(dead_code)]
pub fn save_sources(folders: &[PathBuf]) {
    let mut cfg = load();
    cfg.sources = folders
        .iter()
        .filter_map(|p| p.to_str().map(String::from))
        .collect();
    cfg.sources_disabled.clear();
    save(&cfg);
}

/// The saved sources paired with their enabled flag. A path absent from
/// `sources_disabled` (which includes every path in an old config written before
/// the field existed) loads as enabled.
///
/// Remote server URLs are ignored: `sources` is the LOCAL watched-folder list, but
/// an earlier bug persisted a remote's URL here too (its `SourceStatus.path` is the
/// URL). Such an entry, restored as a local "folder", would never be a directory and
/// would show as an offline, 0-track duplicate of the remote. Skipping anything that
/// carries a URL scheme (`://`, which a filesystem path never does) heals an already-
/// corrupted config on the next launch; remotes still reconnect from `config.remotes`.
pub fn load_sources_with_enabled() -> Vec<(PathBuf, bool)> {
    let cfg = load();
    let disabled: std::collections::HashSet<&str> =
        cfg.sources_disabled.iter().map(String::as_str).collect();
    cfg.sources
        .iter()
        .filter(|s| !s.contains("://"))
        .map(|s| (PathBuf::from(s), !disabled.contains(s.as_str())))
        .collect()
}

/// Persist the sources together with their enabled flags: the full set goes to
/// `sources`, and the disabled subset to `sources_disabled`. Only UTF-8 paths are
/// saved (a non-UTF-8 path is skipped rather than corrupting the file).
pub fn save_sources_enabled(entries: &[(PathBuf, bool)]) {
    let mut cfg = load();
    cfg.sources = entries
        .iter()
        .filter_map(|(p, _)| p.to_str().map(String::from))
        .collect();
    cfg.sources_disabled = entries
        .iter()
        .filter(|(_, en)| !en)
        .filter_map(|(p, _)| p.to_str().map(String::from))
        .collect();
    save(&cfg);
}

/// The saved remote-source server URLs (empty if none), in the order they
/// were added. Reload these at startup and reconnect each one (silently,
/// via the stored keychain refresh token) so remote sources survive a
/// restart, see `soul_player_host::PlayerHandle::reconnect_remote_source`.
pub fn load_remotes() -> Vec<String> {
    load().remotes
}

/// Persist `url` as an added remote source (load-modify-write): appended
/// only if not already present, so re-adding (or a startup reconnect that
/// re-saves) dedupes rather than growing the list. The refresh token itself
/// is never written here, only the OS keychain holds it.
pub fn save_remote(url: &str) {
    let mut cfg = load();
    if !cfg.remotes.iter().any(|u| u == url) {
        cfg.remotes.push(url.to_string());
    }
    save(&cfg);
}

/// Drop `url` from the persisted remote sources (load-modify-write); a no-op
/// if it wasn't there. Paired with
/// [`PlayerHandle::remove_remote_source`](soul_player_host::PlayerHandle::remove_remote_source)
/// and deleting its OS keychain refresh token so a removed remote leaves
/// nothing behind, see the Settings → Sources Disconnect control
/// (`disconnect_remote_source`, Inc 6).
pub fn remove_remote(url: &str) {
    let mut cfg = load();
    cfg.remotes.retain(|u| u != url);
    // Drop any stored enabled/disabled flag too, so a later re-add of this
    // same url starts fresh (enabled) rather than inheriting a stale toggle,
    // mirrors `PlayerHandle::remove_remote_source` clearing its own
    // `Inner::remote_enabled` entry on the host side.
    cfg.remotes_disabled.retain(|u| u != url);
    save(&cfg);
}

/// Server URLs (a subset of `remotes`) the user has disabled, the remote
/// counterpart of [`load_sources_with_enabled`]'s disabled half, kept as its
/// own flat list (rather than paired with `remotes`) since `remotes` is
/// otherwise mutated one url at a time ([`save_remote`]/[`remove_remote`]).
/// Checked once at startup (`reconnect_remotes_on_startup`) to re-apply each
/// remote's enabled flag on the freshly reconnected host, a fresh launch's
/// `PlayerHandle` starts every remote enabled until told otherwise.
pub fn load_remotes_disabled() -> Vec<String> {
    load().remotes_disabled
}

/// Persist `url`'s enabled flag (load-modify-write), named to match
/// [`soul_player_host::PlayerHandle::set_remote_enabled`] on the host side:
/// added to the disabled set when `enabled` is `false`, dropped when `true`.
/// Independent of `remotes` (applies even to a url not yet in that list), so
/// toggling never races a concurrent add/remove of the url itself.
pub fn set_remote_enabled(url: &str, enabled: bool) {
    let mut cfg = load();
    if enabled {
        cfg.remotes_disabled.retain(|u| u != url);
    } else if !cfg.remotes_disabled.iter().any(|u| u == url) {
        cfg.remotes_disabled.push(url.to_string());
    }
    save(&cfg);
}

/// The saved theme id ("system"/"day"/"night"/a custom id).
pub fn load_active_theme() -> String {
    load().active_theme
}

/// Persist the selected theme id.
pub fn save_active_theme(id: &str) {
    let mut cfg = load();
    cfg.active_theme = id.to_string();
    save(&cfg);
}

/// `<config>/soul-audio-player/themes`: one JSON file per custom theme.
pub fn themes_dir() -> Option<PathBuf> {
    Some(soul_player_dir()?.join("themes"))
}

/// Every valid custom theme on disk, sorted by name. A file that fails to parse
/// or validate is skipped with a warning, never fatal.
pub fn load_custom_themes() -> Vec<crate::theme::ThemeSpec> {
    let Some(dir) = themes_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let parsed = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<crate::theme::ThemeSpec>(&t).ok());
        match parsed {
            Some(spec) if crate::theme::validate_spec(&spec).errors.is_empty() => out.push(spec),
            _ => tracing::warn!(path = %path.display(), "skipping invalid theme file"),
        }
    }
    out.sort_by_key(|t| t.name.to_lowercase());
    out
}

/// Write a custom theme to `themes/<id>.json` (pretty-printed).
pub fn save_custom_theme(spec: &crate::theme::ThemeSpec) -> std::io::Result<()> {
    let dir = themes_dir().ok_or_else(|| std::io::Error::other("no config dir"))?;
    std::fs::create_dir_all(&dir)?;
    let json = serde_json::to_string_pretty(spec).map_err(std::io::Error::other)?;
    atomic_write(&dir.join(format!("{}.json", spec.id)), json)
}

/// Remove a custom theme's file. A missing file is not an error.
pub fn delete_custom_theme(id: &str) {
    if let Some(dir) = themes_dir() {
        let _ = std::fs::remove_file(dir.join(format!("{id}.json")));
    }
}

/// The saved album-year source (which date the UI shows/sorts by). Default Original.
pub fn load_album_year() -> AlbumYearSource {
    load().album_year_source
}

/// Persist the album-year source.
pub fn save_album_year(src: AlbumYearSource) {
    let mut cfg = load();
    cfg.album_year_source = src;
    save(&cfg);
}

/// Whether the track list shows the per-track loudness columns (DR + LUFS). Default `true`.
pub fn load_show_loudness_columns() -> bool {
    load().show_loudness_columns
}

/// Persist the loudness-columns visibility preference.
pub fn save_show_loudness_columns(show: bool) {
    let mut cfg = load();
    cfg.show_loudness_columns = show;
    save(&cfg);
}

/// Settings → Appearance: which artist credits the Artists list groups by. Migrates a
/// pre-enum config: a missing `artist_credit_view` maps from the old `album_artists_only`
/// flag (`true` -> `Main`, `false` -> `AllCredits`, the prior default).
pub fn load_artist_credit_view() -> ArtistCreditView {
    let cfg = load();
    cfg.artist_credit_view.unwrap_or(if cfg.album_artists_only {
        ArtistCreditView::Main
    } else {
        ArtistCreditView::Performers
    })
}

/// Persist the artist-credit grouping view. Also keeps the deprecated
/// `album_artists_only` bool in sync (`Main` -> `true`, else `false`) so an older build
/// reading the same config still behaves sensibly.
pub fn save_artist_credit_view(view: ArtistCreditView) {
    let mut cfg = load();
    cfg.artist_credit_view = Some(view);
    cfg.album_artists_only = view == ArtistCreditView::Main;
    save(&cfg);
}

/// Settings → Behavior: keep running in the tray when the window is closed. Default `false`.
pub fn load_minimize_to_tray() -> bool {
    load().minimize_to_tray
}

/// Persist the minimize-to-tray preference.
pub fn save_minimize_to_tray(on: bool) {
    let mut cfg = load();
    cfg.minimize_to_tray = on;
    save(&cfg);
}

/// Whether the one-time "still running in the tray" hint has already been shown.
pub fn load_tray_hint_seen() -> bool {
    load().tray_hint_seen
}

/// Persist that the tray hint has been shown, so it never repeats.
pub fn save_tray_hint_seen(seen: bool) {
    let mut cfg = load();
    cfg.tray_hint_seen = seen;
    save(&cfg);
}

/// Settings -> Music Data: record listening history on this device. Default `false`.
// wired in Task 6/8
#[allow(dead_code)]
pub fn load_history_enabled() -> bool {
    load().history_enabled
}

/// Persist the history-enabled preference.
// wired in Task 6/8
#[allow(dead_code)]
pub fn save_history_enabled(on: bool) {
    let mut c = load();
    c.history_enabled = on;
    save(&c);
}

/// Settings → Appearance (dev builds): whether the dev-only Devices button is hidden
/// from the sidebar. Default `false` (shown whenever `crate::devices::enabled`).
pub fn load_hide_device_manager() -> bool {
    load().hide_device_manager
}

/// Persist the hide-Devices-button preference.
pub fn save_hide_device_manager(on: bool) {
    let mut c = load();
    c.hide_device_manager = on;
    save(&c);
}

/// Settings -> Music Data: after the queue ends, autoplay a radio of similar
/// tracks. Default `false`.
pub fn load_radio_autoplay() -> bool {
    load().radio_autoplay
}

/// Persist the radio-autoplay preference.
pub fn save_radio_autoplay(on: bool) {
    let mut c = load();
    c.radio_autoplay = on;
    save(&c);
}

/// Map a [`MetaDest`] to its persisted token; see `metadata_default_dest`'s
/// doc for why this crosses the boundary as a string.
fn meta_dest_to_token(dest: MetaDest) -> &'static str {
    match dest {
        MetaDest::Overlay => "overlay",
        MetaDest::Embed => "embed",
        MetaDest::Both => "both",
    }
}

/// The inverse of [`meta_dest_to_token`]; an unrecognized (or pre-feature)
/// token loads as `Overlay`, the safe default.
fn meta_dest_from_token(token: &str) -> MetaDest {
    match token {
        "embed" => MetaDest::Embed,
        "both" => MetaDest::Both,
        _ => MetaDest::Overlay,
    }
}

/// Settings -> Music Data: the Metadata Manager's default write destination for a
/// fresh review session. Default `Overlay`.
pub fn load_metadata_default_dest() -> MetaDest {
    meta_dest_from_token(&load().metadata_default_dest)
}

/// Persist the Metadata Manager's default write destination.
pub fn save_metadata_default_dest(dest: MetaDest) {
    let mut cfg = load();
    cfg.metadata_default_dest = meta_dest_to_token(dest).to_string();
    save(&cfg);
}

/// Settings -> Music Data: keep a `.bak` when the Metadata Manager embeds edits into a
/// file. Default `true`.
pub fn load_metadata_embed_backup() -> bool {
    load().metadata_embed_backup
}

/// Persist the embed-backup preference.
pub fn save_metadata_embed_backup(on: bool) {
    let mut cfg = load();
    cfg.metadata_embed_backup = on;
    save(&cfg);
}

/// Settings -> Music Data: report remote-source plays to their server. Default `false`.
// wired in Task 6/8
#[allow(dead_code)]
pub fn load_history_share_servers() -> bool {
    load().history_share_with_servers
}

/// Persist the share-with-servers preference.
// wired in Task 6/8
#[allow(dead_code)]
pub fn save_history_share_servers(on: bool) {
    let mut c = load();
    c.history_share_with_servers = on;
    save(&c);
}

/// Settings -> Music Data: retention token (`off` | `6m` | `1y` | `2y`). Default `off`.
// wired in Task 6/8
#[allow(dead_code)]
pub fn load_history_retention() -> String {
    load().history_retention
}

/// Persist the retention token.
// wired in Task 6/8
#[allow(dead_code)]
pub fn save_history_retention(token: &str) {
    let mut c = load();
    c.history_retention = token.to_string();
    save(&c);
}

/// Settings → Updates: (check automatically, install automatically on quit).
/// Defaults `(true, false)`.
pub fn load_update_prefs() -> (bool, bool) {
    let cfg = load();
    (cfg.update_auto_check, cfg.update_auto_install)
}

/// Persist the "check for updates automatically" switch.
pub fn save_update_auto_check(on: bool) {
    let mut cfg = load();
    cfg.update_auto_check = on;
    save(&cfg);
}

/// Persist the "install updates automatically" switch.
pub fn save_update_auto_install(on: bool) {
    let mut cfg = load();
    cfg.update_auto_install = on;
    save(&cfg);
}

/// macOS: the bundle path the user kept the app at (see `app_location`).
pub fn load_move_prompt_kept() -> Option<String> {
    load().move_prompt_kept
}

/// Remember "Keep Here" for this bundle path.
pub fn save_move_prompt_kept(bundle: &str) {
    let mut cfg = load();
    cfg.move_prompt_kept = Some(bundle.to_string());
    save(&cfg);
}

/// The persisted library indexing-speed token (`auto` | `max` | `gentle`);
/// defaults to `auto`. Map it through [`soul_player_host::IndexingMode::from_config`].
pub fn load_indexing_mode() -> String {
    load().indexing_mode
}

/// Persist the library indexing-speed token (from
/// [`soul_player_host::IndexingMode::as_config`]).
pub fn save_indexing_mode(mode: &str) {
    let mut cfg = load();
    cfg.indexing_mode = mode.to_string();
    save(&cfg);
}

/// The persisted background-loudness-analysis token (`off` | `throttled` | `full`);
/// defaults to `throttled`. Map it through
/// [`soul_player_host::LoudnessAnalysisMode::from_config`].
pub fn load_loudness_analysis() -> String {
    load().loudness_analysis
}

/// Persist the background-loudness-analysis token (from
/// [`soul_player_host::LoudnessAnalysisMode::as_config`]).
pub fn save_loudness_analysis(mode: &str) {
    let mut cfg = load();
    cfg.loudness_analysis = mode.to_string();
    save(&cfg);
}

/// The saved window geometry to restore on launch, or `None` on a fresh install.
pub fn load_window_geometry() -> Option<WindowGeometry> {
    load().window
}

/// Enumerate connected displays in physical-pixel desktop coordinates, for the
/// off-screen clamp. Stateless (`DisplayInfo::all()`: no winit event loop). Empty
/// on failure (the clamp then trusts the saved geometry) and in tests (hardware is
/// never touched; [`clamp_to_displays`] is unit-tested directly).
#[cfg(not(test))]
fn displays() -> Vec<DisplayBounds> {
    display_info::DisplayInfo::all()
        .unwrap_or_default()
        .into_iter()
        .map(|d| DisplayBounds {
            x: d.x,
            y: d.y,
            w: d.width,
            h: d.height,
            primary: d.is_primary,
        })
        .collect()
}

#[cfg(test)]
fn displays() -> Vec<DisplayBounds> {
    Vec::new()
}

/// The window geometry to restore on launch: the saved rect, clamped so it's
/// visible on a currently-connected display (recovering from an unplugged monitor
/// or a resolution change). `None` on a fresh install.
pub fn restore_window_geometry() -> Option<WindowGeometry> {
    Some(clamp_to_displays(load_window_geometry()?, &displays()))
}

/// Persist the window geometry derived from the current placement: pass the outer
/// position, content size, and maximized/minimized flags (e.g. from Rune's
/// `WindowPlacement`). A minimized window is skipped so it never overwrites the
/// stored normal rect.
pub fn save_window_geometry(pos: (i32, i32), size: (u32, u32), maximized: bool, minimized: bool) {
    let mut cfg = load();
    if let Some(g) = geometry_to_save(pos, size, maximized, minimized, cfg.window) {
        cfg.window = Some(g);
        save(&cfg);
    }
}

/// Restore the sidebar geometry `(width, collapsed)`; width is clamped to the
/// legal range (defensive against a hand-edited file).
pub fn load_sidebar() -> (f32, bool) {
    let cfg = load();
    (
        cfg.sidebar_width.clamp(MIN_WIDTH, MAX_WIDTH),
        cfg.sidebar_collapsed,
    )
}

/// Persist the sidebar geometry.
pub fn save_sidebar(width: f32, collapsed: bool) {
    let mut cfg = load();
    cfg.sidebar_width = width;
    cfg.sidebar_collapsed = collapsed;
    save(&cfg);
}

/// The persisted content-pane zoom (1.0 if unset). The caller sanitizes/clamps it.
pub fn load_ui_zoom() -> f32 {
    load().ui_zoom
}

/// Persist the content-pane zoom factor.
pub fn save_ui_zoom(zoom: f32) {
    let mut cfg = load();
    cfg.ui_zoom = zoom;
    save(&cfg);
}

/// The nav items the user has hidden (empty = all visible).
pub fn load_nav_hidden() -> Vec<String> {
    load().nav_hidden
}

/// Persist the hidden nav items.
pub fn save_nav_hidden(hidden: &[String]) {
    let mut cfg = load();
    cfg.nav_hidden = hidden.to_vec();
    save(&cfg);
}

/// The user's rebound keyboard shortcuts (`action-id -> chord string`); empty = all default.
pub fn load_keybinds() -> HashMap<String, String> {
    load().keybinds
}

/// Persist the rebound keyboard shortcuts (only the non-default overrides).
pub fn save_keybinds(keybinds: &HashMap<String, String>) {
    let mut cfg = load();
    cfg.keybinds = keybinds.clone();
    save(&cfg);
}

/// The saved locale preference ("system"/"en"/"de"/"es"/"zh"/"cs").
pub fn load_locale() -> String {
    load().locale
}

/// Persist the locale preference.
pub fn save_locale(locale: &str) {
    let mut cfg = load();
    cfg.locale = locale.to_string();
    save(&cfg);
}

// --- managed-library (write-path organizer) preference ---

/// Extract the managed-library tuple `(destination, template-preset-id, strategy)`
/// from a `Config`, an empty stored path maps to `None` (unset). The read core of
/// [`load_managed_library`], split out so the roundtrip test can exercise it on an
/// in-memory `Config` without touching any config file.
fn managed_from(cfg: &Config) -> (Option<PathBuf>, String, String) {
    let dest = if cfg.managed_library_path.is_empty() {
        None
    } else {
        Some(PathBuf::from(&cfg.managed_library_path))
    };
    (
        dest,
        cfg.managed_library_template.clone(),
        cfg.managed_library_strategy.clone(),
    )
}

/// Apply a managed-library choice onto a `Config` (a `None` or non-UTF-8 dest
/// stores an empty path = unset, rather than corrupting the file). The write core
/// of [`save_managed_library`].
fn apply_managed(cfg: &mut Config, dest: Option<&Path>, template_id: &str, strategy: &str) {
    cfg.managed_library_path = dest.and_then(|p| p.to_str()).map_or_default(String::from);
    cfg.managed_library_template = template_id.to_string();
    cfg.managed_library_strategy = strategy.to_string();
}

/// The managed-library config: `(destination, template-preset-id, strategy)`. An
/// empty stored path is `None` (unset); the template id and strategy fall back to
/// `"artist-album"` / `"copy"` in a config written before the feature existed.
pub fn load_managed_library() -> (Option<PathBuf>, String, String) {
    managed_from(&load())
}

/// Persist the managed-library config. `None` (or a non-UTF-8 path) stores an
/// empty destination (= unset) rather than corrupting the file.
pub fn save_managed_library(dest: Option<&Path>, template_id: &str, strategy: &str) {
    let mut cfg = load();
    apply_managed(&mut cfg, dest, template_id, strategy);
    save(&cfg);
}

// --- output device preference ---
// (Kept as its own `output_device.txt` rather than folded into `config.toml`;
// a follow-up can migrate it, but the behaviour is unchanged.)

/// `<config>/soul-audio-player/output_device.txt`: the persisted output-device choice.
/// A blank / missing file means "system default".
pub fn output_device_path() -> Option<PathBuf> {
    Some(soul_player_dir()?.join("output_device.txt"))
}

/// The saved output-device name, or `None` for the system default (also `None` if
/// the file is missing / unreadable / blank).
pub fn load_output_device() -> Option<String> {
    output_device_path().and_then(|p| load_device_from(&p))
}

/// Persist the chosen output device (best-effort, a failed write never breaks the
/// UI). `None` (or a name that trims to empty) writes an empty file, meaning
/// "system default", the file is emptied rather than deleted so the choice stays
/// explicit (and doesn't error when it is already absent).
pub fn save_output_device(name: Option<&str>) {
    if let Some(p) = output_device_path() {
        let _ = save_device_to(&p, name);
    }
}

/// Read a single trimmed device name from `path` (the testable core); blank or
/// missing = `None` (the system default).
fn load_device_from(path: &Path) -> Option<String> {
    let s = std::fs::read_to_string(path).ok()?;
    let s = s.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// Write `name` to `path`, creating the parent dir; `None` or a blank name writes
/// an empty file (= system default). The testable core of `save_output_device`.
fn save_device_to(path: &Path, name: Option<&str>) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let body = name.map(str::trim).filter(|n| !n.is_empty()).unwrap_or("");
    atomic_write(path, body)
}

// --- exclusive (bit-perfect) output preference ---
// A sibling of `output_device.txt`: both describe how the output device is opened.

/// `<config>/soul-audio-player/output_exclusive.txt`: the persisted exclusive-output
/// (bit-perfect) choice. `"1"` = exclusive requested; blank / missing / anything
/// else = shared (the default).
pub fn output_exclusive_path() -> Option<PathBuf> {
    Some(soul_player_dir()?.join("output_exclusive.txt"))
}

/// Whether exclusive output is requested (default `false` if missing / unreadable).
pub fn load_output_exclusive() -> bool {
    output_exclusive_path().is_some_and(|p| load_exclusive_from(&p))
}

/// Persist the exclusive-output choice (best-effort, a failed write never breaks
/// the UI).
pub fn save_output_exclusive(on: bool) {
    if let Some(p) = output_exclusive_path() {
        let _ = save_exclusive_to(&p, on);
    }
}

/// Read the exclusive flag from `path` (the testable core): a trimmed `"1"` is on,
/// anything else / missing is off.
fn load_exclusive_from(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|s| s.trim() == "1")
}

/// Write the exclusive flag to `path`, creating the parent dir. The testable core
/// of `save_output_exclusive`.
fn save_exclusive_to(path: &Path, on: bool) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    atomic_write(path, if on { "1" } else { "" })
}

/// `<config>/soul-audio-player/output_exclusive_strict.txt`: the persisted **strict**
/// (exclusive-or-stop) choice. `"1"` = strict; blank / missing = off (fall back to
/// shared). Only meaningful together with `output_exclusive`.
pub fn output_exclusive_strict_path() -> Option<PathBuf> {
    Some(soul_player_dir()?.join("output_exclusive_strict.txt"))
}

/// Whether strict exclusive is requested (default `false`). Reuses the same `"1"`
/// semantics as [`load_output_exclusive`].
pub fn load_output_exclusive_strict() -> bool {
    output_exclusive_strict_path().is_some_and(|p| load_exclusive_from(&p))
}

/// Persist the strict-exclusive choice (best-effort).
pub fn save_output_exclusive_strict(on: bool) {
    if let Some(p) = output_exclusive_strict_path() {
        let _ = save_exclusive_to(&p, on);
    }
}

// --- follow-default output preference ---
// Whether playback moves to the OS default output device when it changes (shared
// mode only; a pinned exclusive device is never retargeted). See
// `soul_player_host::PlayerHandle::set_follow_default`.

/// `<config>/soul-audio-player/output_follow_default.txt`: the persisted follow-default
/// choice. `"1"` = follow; blank / missing / anything else = off (the default).
pub fn output_follow_default_path() -> Option<PathBuf> {
    Some(soul_player_dir()?.join("output_follow_default.txt"))
}

/// Whether follow-default is requested (default `false` if missing / unreadable).
/// Reuses the same `"1"` semantics as [`load_output_exclusive`].
pub fn load_output_follow_default() -> bool {
    output_follow_default_path().is_some_and(|p| load_exclusive_from(&p))
}

/// Persist the follow-default choice (best-effort, a failed write never breaks
/// the UI).
pub fn save_output_follow_default(on: bool) {
    if let Some(p) = output_follow_default_path() {
        let _ = save_exclusive_to(&p, on);
    }
}

// --- ReplayGain preference ---

/// `<config>/soul-audio-player/replaygain.txt`: the persisted ReplayGain choice, a
/// single line with the mode token (`off` or `auto`). A legacy file may carry a
/// second preamp line and a `track`/`album` mode from before the single On/Off
/// toggle; both are migrated on read (the preamp is dropped, on-modes become
/// `auto`). A missing / unreadable file falls back to `Off`.
pub fn replaygain_path() -> Option<PathBuf> {
    Some(soul_player_dir()?.join("replaygain.txt"))
}

/// The saved `(mode, preamp_db)`, defaulting to `(Off, 0.0)`.
pub fn load_replaygain() -> (ReplayGainMode, f32) {
    replaygain_path().map_or((ReplayGainMode::Off, 0.0), |p| load_rg_from(&p))
}

/// Persist the ReplayGain choice (best-effort, a failed write never breaks the UI).
pub fn save_replaygain(mode: ReplayGainMode, preamp_db: f32) {
    if let Some(p) = replaygain_path() {
        let _ = save_rg_to(&p, mode, preamp_db);
    }
}

/// The saved DSP chain (ordered, typed DSP units), defaulting to a single off/flat
/// EQ unit. Unknown-kind entries (a config from a newer build) are skipped. Migrates
/// the pre-chain single-EQ fields into one EQ unit when `eq_units` is absent.
pub fn load_dsp_chain() -> Vec<DspUnit> {
    let cfg = load();
    if !cfg.eq_units.is_empty() {
        return cfg
            .eq_units
            .iter()
            .filter_map(DspUnitCfg::to_unit)
            .collect();
    }
    // Migrate a legacy single EQ, or fall back to one default (off) unit.
    let fallback = Band {
        kind: BandKind::Peaking,
        freq: 1000.0,
        gain_db: 0.0,
        q: 1.0,
        enabled: true,
    };
    let bands: Vec<Band> = if cfg.eq_bands.is_empty() {
        default_bands().to_vec()
    } else {
        cfg.eq_bands
            .iter()
            .take(MAX_BANDS)
            .map(|b| b.to_band(&fallback))
            .collect()
    };
    vec![DspUnit::Eq(EqUnit {
        bands,
        preamp_db: cfg.eq_preamp,
        enabled: cfg.eq_enabled,
        auto_headroom: true,
        name: None,
    })]
}

/// Persist just the legacy `eq_units` chain (load-modify-write). Superseded in
/// production by [`save_profiles`] (which mirrors the active chain into `eq_units`);
/// kept as a test helper for the legacy-chain migration path that [`load_dsp_chain`]
/// still reads.
#[cfg(test)]
pub fn save_dsp_chain(units: &[DspUnit]) {
    let mut cfg = load();
    cfg.eq_units = units.iter().map(DspUnitCfg::from).collect();
    save(&cfg);
}

/// The saved audio profiles as a [`ProfileSet`]. Always has **at least one** profile:
/// a config written before profiles existed (no `profiles`, just `eq_units`) migrates
/// to a single `"Default"` profile from the existing chain. The active index is clamped.
pub fn load_profiles() -> ProfileSet {
    let cfg = load();
    if !cfg.profiles.is_empty() {
        return ProfileSet::new(
            cfg.profiles.iter().map(ProfileCfg::to_profile).collect(),
            cfg.active_profile,
        );
    }
    // Migrate: one "Default" profile from the legacy chain (handles `eq_units` + the
    // pre-chain single-EQ fields, and falls back to one default unit).
    ProfileSet::single(Profile::new("Default", DspChain::new(load_dsp_chain())))
}

/// Serialize a profile to the portable JSON used by exported `.json` files (and read by
/// the future DAP): `{ "name": ..., "chain": [ <tagged DspUnitCfg> ] }`.
pub fn profile_to_json(p: &Profile) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(&ProfileCfg::from_profile(p))
}

/// Parse a profile from the portable JSON. Unknown-kind units are skipped (so a file
/// from a newer build still imports what this build understands).
pub fn profile_from_json(text: &str) -> Result<Profile, serde_json::Error> {
    Ok(serde_json::from_str::<ProfileCfg>(text)?.to_profile())
}

/// Serialize a whole [`ProfileSet`] (every profile + the active index) to the portable
/// JSON exchange format the DAP reads. Used by the device import to write the player's
/// EQ/DSP profiles onto the device so it reproduces the same sound.
pub fn profiles_to_json(set: &ProfileSet) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(&ProfileSetCfg::from_set(set))
}

/// Persist the audio profiles + active index. Also mirrors the active profile's chain
/// into the legacy `eq_units` key, so a rollback to a pre-profiles build still loads
/// the right live chain.
pub fn save_profiles(set: &ProfileSet) {
    let mut cfg = load();
    cfg.profiles = set
        .profiles()
        .iter()
        .map(ProfileCfg::from_profile)
        .collect();
    cfg.active_profile = set.active_index();
    cfg.eq_units = set
        .active_chain()
        .map_or_default(|c| c.units.iter().map(DspUnitCfg::from).collect());
    save(&cfg);
}

/// Map a persisted mode token to the enum. "off" is Off; any on-token ("auto"/"on",
/// or a LEGACY "track"/"album" from before the single On/Off toggle) migrates to the
/// one on-mode [`Auto`](ReplayGainMode::Auto); anything unknown is Off.
fn mode_from_str(s: &str) -> ReplayGainMode {
    match s.trim() {
        "track" | "album" | "auto" | "on" => ReplayGainMode::Auto,
        _ => ReplayGainMode::Off,
    }
}

/// The on-disk token for a mode (the inverse of [`mode_from_str`]). The current UI
/// only ever persists `off` or `auto`; `track`/`album` are retained so a value that
/// somehow predates the toggle still serializes.
fn mode_as_str(mode: ReplayGainMode) -> &'static str {
    match mode {
        ReplayGainMode::Off => "off",
        ReplayGainMode::Auto => "auto",
        ReplayGainMode::Track => "track",
        ReplayGainMode::Album => "album",
    }
}

/// Read the persisted mode from `path` (the testable core): line 1 is the mode token.
/// A legacy second line (a preamp dB) is ignored: the preamp control was removed and
/// normalization is now a single on/off choice. Missing/unreadable → Off. The `f32`
/// in the tuple is kept for call-site compatibility and is always `0.0`.
fn load_rg_from(path: &Path) -> (ReplayGainMode, f32) {
    match std::fs::read_to_string(path) {
        Ok(s) => (
            s.lines().next().map_or(ReplayGainMode::Off, mode_from_str),
            0.0,
        ),
        Err(_) => (ReplayGainMode::Off, 0.0),
    }
}

/// Write the ReplayGain mode to `path` (one line), creating the parent dir. The
/// preamp is no longer persisted (the control was removed); `_preamp_db` is kept for
/// call-site compatibility and ignored. The testable core of [`save_replaygain`].
fn save_rg_to(path: &Path, mode: ReplayGainMode, _preamp_db: f32) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    atomic_write(path, format!("{}\n", mode_as_str(mode)))
}

// --- hybrid-ReplayGain loudness cache ---

/// `<config>/soul-audio-player/loudness_cache.txt`: the persisted loudness & dynamic-
/// range metrics for tracks the backend background-analyzed. One line per entry:
/// `"<integrated>\t<lra>\t<true_peak>\t<plr>\t<dr>\t<mtime_secs>\t<size>\t<path>"`.
/// The mtime+size are a cheap freshness stamp: an entry whose file no longer
/// matches (edited / replaced / moved) is dropped on load. The 8-field layout also
/// makes an older 4-field (gain-only) cache parse as empty, migration-free.
pub fn loudness_cache_path() -> Option<PathBuf> {
    Some(soul_player_dir()?.join("loudness_cache.txt"))
}

/// The saved, still-valid `(path, metrics)` entries (empty if the file is missing
/// / unreadable). Each is validated against the file's CURRENT mtime+size; stale
/// or vanished files are skipped.
pub fn load_loudness_cache() -> Vec<(PathBuf, TrackLoudness)> {
    loudness_cache_path().map_or_default(|p| load_loudness_from(&p))
}

/// Record a freshly-computed metric set for `audio_path` (best-effort, a failed
/// write never breaks the UI). Upserts by path (the new stamp wins) and rewrites
/// the file, so the cache dedups rather than growing without bound.
pub fn record_loudness(audio_path: &Path, loudness: &TrackLoudness) {
    if let Some(p) = loudness_cache_path() {
        let _ = record_loudness_to(&p, audio_path, loudness);
    }
}

/// A file's `(mtime_secs, size)` freshness stamp, or `None` if it can't be stat'd.
fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    let m = std::fs::metadata(path).ok()?;
    let mtime = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some((mtime, m.len()))
}

/// Parse one 8-field legacy `loudness_cache.txt` line into `(metrics, mtime, size,
/// path)`, or `None` if it is malformed (an older 4-field gain-only line parses as
/// `None`). The path (the last field) may itself contain tabs.
fn parse_legacy_loudness_line(line: &str) -> Option<(TrackLoudness, u64, u64, String)> {
    let mut it = line.splitn(8, '\t');
    let integrated_lufs = it.next()?.parse::<f32>().ok()?;
    let lra = it.next()?.parse::<f32>().ok()?;
    let true_peak_dbtp = it.next()?.parse::<f32>().ok()?;
    let plr = it.next()?.parse::<f32>().ok()?;
    let dr = it.next()?.parse::<f32>().ok()?;
    let mtime = it.next()?.parse::<u64>().ok()?;
    let size = it.next()?.parse::<u64>().ok()?;
    let path = it.next()?.to_string();
    Some((
        TrackLoudness {
            integrated_lufs,
            lra,
            true_peak_dbtp,
            plr,
            dr,
        },
        mtime,
        size,
        path,
    ))
}

/// Read + validate the cache from `path` (the testable core). A line parses as the
/// 8 tab-separated fields above, and is kept only when the file still matches the
/// recorded mtime+size.
fn load_loudness_from(path: &Path) -> Vec<(PathBuf, TrackLoudness)> {
    let Ok(body) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in body.lines() {
        let Some((metrics, mtime, size, p)) = parse_legacy_loudness_line(line) else {
            continue;
        };
        let audio = PathBuf::from(p);
        if file_stamp(&audio) == Some((mtime, size)) {
            out.push((audio, metrics));
        }
    }
    out
}

/// Upsert `(audio_path, metrics)` into the cache at `cache_path` and rewrite it
/// (the testable core of [`record_loudness`]). Skips a non-UTF-8 or un-stat-able
/// audio path (nothing to validate against later). Existing entries are reloaded
/// WITHOUT revalidation so a momentarily-offline file isn't purged by a write for
/// a different track.
fn record_loudness_to(
    cache_path: &Path,
    audio_path: &Path,
    loudness: &TrackLoudness,
) -> std::io::Result<()> {
    let Some((mtime, size)) = file_stamp(audio_path) else {
        return Ok(()); // can't stamp it → nothing worth persisting
    };
    let Some(path_str) = audio_path.to_str() else {
        return Ok(()); // non-UTF-8 path → skip rather than corrupt the file
    };
    if let Some(dir) = cache_path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Reload existing lines verbatim (key = the last/path field) so the upsert
    // dedups; old 4-field lines have no 8th field and are dropped on rewrite.
    let mut lines: Vec<(String, String)> = Vec::new(); // (path_key, full_line)
    if let Ok(body) = std::fs::read_to_string(cache_path) {
        for line in body.lines() {
            if line.is_empty() {
                continue;
            }
            if let Some(key) = line.splitn(8, '\t').nth(7) {
                lines.push((key.to_string(), line.to_string()));
            }
        }
    }
    let TrackLoudness {
        integrated_lufs,
        lra,
        true_peak_dbtp,
        plr,
        dr,
    } = *loudness;
    let fresh = format!(
        "{integrated_lufs}\t{lra}\t{true_peak_dbtp}\t{plr}\t{dr}\t{mtime}\t{size}\t{path_str}"
    );
    let mut replaced = false;
    for entry in &mut lines {
        if entry.0 == path_str {
            entry.1 = fresh.clone();
            replaced = true;
        }
    }
    if !replaced {
        lines.push((path_str.to_string(), fresh));
    }
    let body = lines
        .iter()
        .map(|(_, l)| l.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    atomic_write(cache_path, body)
}

// --- v2 loudness cache, keyed by the retag-stable audio content key ---
//
// `loudness.v2.tsv` keys metrics on `Catalog::audio_key` (the content-derived u64),
// so a measured loudness survives a file move/rename and a metadata-only retag: the
// key is the same as long as the audio payload is. The key itself is the freshness
// stamp (a changed payload has a different key), so unlike the path-keyed
// `loudness_cache.txt` above there is no mtime/size to validate. A track with no
// content key (`audio_key == 0`, e.g. an ephemeral library) keeps using the
// path-keyed side cache. The legacy cache is migrated in losslessly after a scan
// (see [`migrate_legacy_loudness`]).

/// `<config>/soul-audio-player/loudness.v2.tsv`. One line per entry:
/// `"<audio key:016x>\t<integrated>\t<lra>\t<true_peak>\t<plr>\t<dr>"`.
pub fn loudness_v2_path() -> Option<PathBuf> {
    Some(soul_player_dir()?.join("loudness.v2.tsv"))
}

/// The saved `(audio_key, metrics)` entries (empty if the file is missing /
/// unreadable). No per-file validation: the key is content-derived, so an entry
/// stays valid as long as some track still carries that audio key.
pub fn load_loudness_v2() -> Vec<(u64, TrackLoudness)> {
    loudness_v2_path().map_or_default(|p| load_loudness_v2_from(&p))
}

/// Record a freshly-computed metric set under its `audio_key` (best-effort; a failed
/// write never breaks the UI). Upserts by key and rewrites the file, so the cache
/// dedups rather than growing without bound.
pub fn record_loudness_v2(audio_key: u64, loudness: &TrackLoudness) {
    if let Some(p) = loudness_v2_path() {
        let _ = record_loudness_v2_to(&p, audio_key, loudness);
    }
}

/// Format one v2 line (no trailing newline).
fn loudness_v2_line(audio_key: u64, loudness: &TrackLoudness) -> String {
    let TrackLoudness {
        integrated_lufs,
        lra,
        true_peak_dbtp,
        plr,
        dr,
    } = *loudness;
    format!("{audio_key:016x}\t{integrated_lufs}\t{lra}\t{true_peak_dbtp}\t{plr}\t{dr}")
}

/// Parse one `"<hex>\t<int>\t<lra>\t<tp>\t<plr>\t<dr>"` line, or `None` if malformed.
fn parse_loudness_v2_line(line: &str) -> Option<(u64, TrackLoudness)> {
    let mut it = line.split('\t');
    let audio_key = u64::from_str_radix(it.next()?.trim(), 16).ok()?;
    let integrated_lufs = it.next()?.parse::<f32>().ok()?;
    let lra = it.next()?.parse::<f32>().ok()?;
    let true_peak_dbtp = it.next()?.parse::<f32>().ok()?;
    let plr = it.next()?.parse::<f32>().ok()?;
    let dr = it.next()?.parse::<f32>().ok()?;
    Some((
        audio_key,
        TrackLoudness {
            integrated_lufs,
            lra,
            true_peak_dbtp,
            plr,
            dr,
        },
    ))
}

/// Read the v2 cache from `path` (the testable core), deduped by audio key keeping the
/// LAST line per key. The file is an append-only log (see [`record_loudness_v2_to`]), so a
/// re-recorded key appears more than once and the newest write - the last - wins. Malformed
/// lines are skipped. First-seen order is preserved; the value is the last recorded.
fn load_loudness_v2_from(path: &Path) -> Vec<(u64, TrackLoudness)> {
    let Ok(body) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut at: HashMap<u64, usize> = HashMap::new();
    let mut out: Vec<(u64, TrackLoudness)> = Vec::new();
    for (key, metrics) in body.lines().filter_map(parse_loudness_v2_line) {
        if let Some(&i) = at.get(&key) {
            out[i].1 = metrics;
        } else {
            at.insert(key, out.len());
            out.push((key, metrics));
        }
    }
    out
}

/// Record `(audio_key, metrics)` by APPENDING one line (the testable core of
/// [`record_loudness_v2`]). This runs on the audio pump thread via the analysis-done
/// callback, so it must be O(1): the previous upsert re-read and rewrote the whole file
/// per track (O(n), O(n^2) across a library loudness sweep). An append grows the log by one
/// line; [`load_loudness_v2_from`] dedups by key keeping the last, so a re-analysis still
/// reads as a single, newest entry. Each analyzed key is written once in normal use (the
/// backend caches it), so the log stays ~= the unique-track count. A corrupt pre-existing
/// line is never touched (so it is preserved) and simply skipped on load.
fn record_loudness_v2_to(
    path: &Path,
    audio_key: u64,
    loudness: &TrackLoudness,
) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // The format joins lines with '\n' and leaves NO trailing newline, so separate the new
    // line with a LEADING '\n' whenever the file is already non-empty. This is correct for a
    // legacy file the old upsert left without a trailing newline, and keeps the first line
    // flush to the start (no leading blank line). A cheap length stat, not a full read.
    let non_empty = std::fs::metadata(path).is_ok_and(|m| m.len() > 0);
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    if non_empty {
        f.write_all(b"\n")?;
    }
    f.write_all(loudness_v2_line(audio_key, loudness).as_bytes())?;
    f.flush()
}

/// Migrate the legacy path-keyed `loudness_cache.txt` into the audio-key
/// `loudness.v2.tsv`, losslessly. Call after each successful scan with the current
/// library's live `(path, audio_key)` pairs. See
/// [`migrate_legacy_loudness_between`] for the rules.
pub fn migrate_legacy_loudness(live: &[(PathBuf, u64)]) {
    let (Some(legacy), Some(v2)) = (loudness_cache_path(), loudness_v2_path()) else {
        return;
    };
    let _ = migrate_legacy_loudness_between(&legacy, &v2, live);
}

/// The testable core of [`migrate_legacy_loudness`] over explicit paths. A legacy
/// line whose path is a **live** track (in `live`) AND whose recorded mtime+size
/// still match the file on disk is converted to that track's audio key and written
/// to v2 (unless v2 already holds that key: the existing v2 entry wins, keeping a
/// repeat run a no-op); a converted line and a **provably-stale** one (the file is
/// present but its stamp differs) are dropped; every other line (an absent/offline
/// file, or a present file that is not a live track) is kept. The legacy file is
/// rewritten with the kept lines only when something changed, and deleted once
/// empty.
fn migrate_legacy_loudness_between(
    legacy: &Path,
    v2: &Path,
    live: &[(PathBuf, u64)],
) -> std::io::Result<()> {
    let Ok(body) = std::fs::read_to_string(legacy) else {
        return Ok(()); // no legacy file → nothing to migrate
    };
    let live_keys: HashMap<&Path, u64> = live.iter().map(|(p, k)| (p.as_path(), *k)).collect();
    let mut v2_entries = load_loudness_v2_from(v2);
    let mut v2_keys: std::collections::HashSet<u64> = v2_entries.iter().map(|(k, _)| *k).collect();

    let mut kept: Vec<&str> = Vec::new();
    let mut new_v2: Vec<(u64, TrackLoudness)> = Vec::new();
    let mut legacy_changed = false;
    for line in body.lines() {
        if line.is_empty() {
            continue;
        }
        let Some((metrics, mtime, size, path)) = parse_legacy_loudness_line(line) else {
            // An unrecognized line carries no convertible data, but it is never silently
            // dropped: keep it verbatim in the backup (lossless migration).
            kept.push(line);
            continue;
        };
        let path = PathBuf::from(path);
        let live_key = live_keys.get(path.as_path()).copied();
        let stamp = file_stamp(&path);
        match (live_key, stamp) {
            (Some(key), Some(st)) if st == (mtime, size) => {
                // Live + fresh: convert (existing v2 key wins) and drop the legacy line.
                if v2_keys.insert(key) {
                    new_v2.push((key, metrics));
                }
                legacy_changed = true;
            }
            (_, Some(st)) if st != (mtime, size) => {
                // Present but the audio payload changed since → provably stale → drop.
                legacy_changed = true;
            }
            _ => kept.push(line), // absent/offline, or present-but-not-a-live-track → keep
        }
    }
    if !new_v2.is_empty() {
        v2_entries.extend(new_v2);
        let out = v2_entries
            .iter()
            .map(|(k, m)| loudness_v2_line(*k, m))
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(dir) = v2.parent() {
            std::fs::create_dir_all(dir)?;
        }
        atomic_write(v2, out)?;
    }
    if !legacy_changed {
        return Ok(()); // leave the legacy file byte-identical (idempotent)
    }
    if kept.is_empty() {
        let _ = std::fs::remove_file(legacy);
    } else {
        atomic_write(legacy, kept.join("\n"))?;
    }
    Ok(())
}

// --- per-root durable scan state (v9: identity + metadata side files) ---
//
// Layout under `<config>/soul-audio-player/scan/`:
//   roots.toml                      { "<root path>" = { key, source_uid } }
//   <key>.identity                  `Identity::encode()` bytes (durable: fsync'd)
//   <key>.metadata                  postcard `{ version, Metadata }` (best-effort)
//   retired/<key>.identity          a de-configured root's identity, kept for re-add
//   <key>.identity.corrupt-<ts>     a quarantined, undecodable identity
//
// The two halves are persisted and versioned separately (`IDENTITY_VERSION` vs
// `SCAN_CACHE_VERSION`): the identity is the one piece of state that must never be
// lost or misread (user data hangs off its uids), so it is written durably and
// *before* the bake that mints its uids is published; the metadata is
// re-extractable, so a version mismatch or a lost write just costs a re-read.

/// FNV-1a over bytes (the 64-bit variant), the stable hash behind a per-root file
/// `key` and the skip-if-unchanged identity check. Matches the reference vectors.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// A root's canonical string form for hashing: components joined with `/`, ASCII
/// case-folded on Windows (whose filesystem is case-insensitive, matching the
/// host's `same_root`), so `E:/Lib` and `e:/lib` resolve to the same `key`.
fn normalized_root(root: &Path) -> String {
    let mut s = String::new();
    for (i, c) in root.components().enumerate() {
        if i > 0 {
            s.push('/');
        }
        let part = c.as_os_str().to_string_lossy();
        if cfg!(windows) {
            s.push_str(&part.to_ascii_lowercase());
        } else {
            s.push_str(&part);
        }
    }
    s
}

/// The per-root file stem: a 16-hex FNV-1a of the [`normalized_root`], short and
/// filesystem-safe (a raw path is not a legal file name). Deterministic across
/// launches, so re-persisting a root overwrites its own side files.
fn root_key(root: &Path) -> String {
    format!("{:016x}", fnv1a64(normalized_root(root).as_bytes()))
}

/// One `roots.toml` entry: the per-root file `key` plus the library `source_uid`
/// (stored as 16-hex because a random `u64` exceeds TOML's i64 integer range).
#[derive(Serialize, Deserialize, Clone)]
struct RootEntry {
    key: String,
    source_uid: String,
}

/// The on-disk metadata side file: the re-extractable [`Metadata`] half plus the
/// [`SCAN_CACHE_VERSION`] it was written with. A load whose stored version differs
/// discards just the metadata (a re-read), never the identity.
#[derive(Serialize, Deserialize)]
struct PersistedMetadata {
    version: u32,
    metadata: Metadata,
}

/// The directory the WARM-START library-index cache lives in, co-located with the
/// scan-state sidecars the host's persister writes: `<config>/soul-audio-player/scan/`.
fn warm_index_dir() -> Option<PathBuf> {
    Some(soul_player_dir()?.join("scan"))
}

/// `<config>/soul-audio-player/scan/<root-key>.libindex`: one local root's baked
/// `.soulidx` bytes, keyed by [`root_key`] like the identity/metadata sidecars.
fn warm_index_path(root: &Path) -> Option<PathBuf> {
    Some(warm_index_dir()?.join(format!("{}.libindex", root_key(root))))
}

/// Persist each local root's baked `.soulidx` index bytes as a WARM-START cache, so the
/// next launch can publish the library before its authoritative rescan runs (see
/// `soul_player_host::PlayerHandle::publish_index_bytes`). Best-effort: a failed write just
/// means a cold-ish next launch. The bytes already exist in the host's store (no recompute),
/// this only mirrors them to disk under our own config dir (never beside the music).
pub fn persist_library_index(entries: &[(PathBuf, Vec<u8>)]) {
    let Some(dir) = warm_index_dir() else {
        return;
    };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    for (root, bytes) in entries {
        if let Some(path) = warm_index_path(root) {
            let _ = atomic_write(&path, bytes);
        }
    }
}

/// Load the persisted warm-start index bytes for `roots` that have a cache, as `(root,
/// bytes)` pairs ready for `publish_index_bytes`. A root with no cache (a first-ever launch,
/// or one cleared by a `.soulidx` format bump) is simply absent from the result.
#[must_use]
pub fn load_library_index(roots: &[PathBuf]) -> Vec<(PathBuf, Vec<u8>)> {
    roots
        .iter()
        .filter_map(|root| {
            let path = warm_index_path(root)?;
            let bytes = std::fs::read(&path).ok()?;
            Some((root.clone(), bytes))
        })
        .collect()
}

/// The app's filesystem-backed [`ScanStatePersister`]: writes each library root's
/// durable [`Identity`] and disposable [`Metadata`] under `<config>/soul-audio-player/scan/`.
/// Injected into the host so the host itself stays free of config-path knowledge.
pub struct FileScanState {
    /// The `<config>/soul-audio-player` dir (contains `scan/`). In production this is
    /// [`soul_player_dir`]; [`at`](Self::at) roots it under a test config dir.
    base: PathBuf,
    /// The FNV-1a of the last identity bytes persisted per root, so an unchanged
    /// identity is not rewritten on every scan (kept in memory; a fresh process
    /// re-persists once).
    persisted: std::sync::Mutex<HashMap<PathBuf, u64>>,
    /// Serializes the `roots.toml` read-modify-write so two concurrent rescans
    /// (which the host already allows) can never lost-update, clobbering a healthy
    /// root's entry and losing its warm state + `(source_uid, uid)` refs to a pure
    /// race.
    roots_lock: std::sync::Mutex<()>,
}

impl FileScanState {
    /// Production: rooted at the real `<config>/soul-audio-player` dir (`None` if the OS
    /// config dir cannot be resolved).
    #[must_use]
    pub fn new() -> Option<Self> {
        Some(Self::in_dir(soul_player_dir()?))
    }

    /// Test / explicit root: `config_root` is the parent of `soul-audio-player/` (the OS
    /// config dir), mirroring [`load_scan_state_at`].
    #[cfg(test)]
    #[must_use]
    pub fn at(config_root: &Path) -> Self {
        Self::in_dir(config_root.join("soul-audio-player"))
    }

    fn in_dir(base: PathBuf) -> Self {
        Self {
            base,
            persisted: std::sync::Mutex::new(HashMap::new()),
            roots_lock: std::sync::Mutex::new(()),
        }
    }

    fn scan_dir(&self) -> PathBuf {
        self.base.join("scan")
    }
    fn retired_dir(&self) -> PathBuf {
        self.scan_dir().join("retired")
    }
    fn roots_toml(&self) -> PathBuf {
        self.scan_dir().join("roots.toml")
    }
    fn identity_path(&self, key: &str) -> PathBuf {
        self.scan_dir().join(format!("{key}.identity"))
    }
    fn metadata_path(&self, key: &str) -> PathBuf {
        self.scan_dir().join(format!("{key}.metadata"))
    }

    /// Record (or refresh) `root`'s `roots.toml` entry, best-effort. The whole
    /// read-modify-write is serialized by [`roots_lock`](Self::roots_lock) so a
    /// concurrent rescan's update is never lost.
    fn upsert_root(&self, root: &Path, key: &str, source_uid: u64) {
        let _guard = self.roots_lock.lock().expect("roots lock");
        let mut map = read_roots(&self.roots_toml());
        map.insert(
            root.to_string_lossy().into_owned(),
            RootEntry {
                key: key.to_owned(),
                source_uid: format!("{source_uid:016x}"),
            },
        );
        write_roots(&self.roots_toml(), &map);
    }

    /// Drop `root`'s `roots.toml` entry (de-configured / retired), best-effort. The
    /// read-modify-write is serialized by [`roots_lock`](Self::roots_lock) (same
    /// reason as [`upsert_root`](Self::upsert_root)).
    fn remove_root(&self, root: &Path) {
        let _guard = self.roots_lock.lock().expect("roots lock");
        let path = self.roots_toml();
        let mut map = read_roots(&path);
        if map.remove(&root.to_string_lossy().into_owned()).is_some() {
            write_roots(&path, &map);
        }
    }
}

/// Read `roots.toml` into its root-path -> entry map (empty if missing / malformed).
fn read_roots(path: &Path) -> std::collections::BTreeMap<String, RootEntry> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

/// Write the `roots.toml` map (best-effort, atomic), creating `scan/` as needed.
fn write_roots(path: &Path, map: &std::collections::BTreeMap<String, RootEntry>) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(body) = toml::to_string(map) {
        let _ = atomic_write(path, body);
    }
}

/// Decode an identity file, or quarantine it and return `None`. A file that does
/// not decode (corrupt, or written by a newer build) is **never** patched from
/// other state: it is renamed aside (`<name>.corrupt-<unix-seconds>`, kept for
/// diagnosis / a future build) and the root is treated as gone (a cold scan that
/// mints a fresh namespace), so stale bytes can never be read as live uids.
fn decode_identity_or_quarantine(path: &Path) -> Option<Identity> {
    let bytes = std::fs::read(path).ok()?;
    match Identity::decode(&bytes) {
        Ok(id) => Some(id),
        Err(e) => {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let mut dest = path.as_os_str().to_owned();
            dest.push(format!(".corrupt-{ts}"));
            let _ = std::fs::rename(path, PathBuf::from(dest));
            tracing::warn!(
                ?path,
                "library identity could not be decoded ({e}); quarantined"
            );
            None
        }
    }
}

/// Load a root's metadata side file, version-checked. A missing / unreadable /
/// malformed file, or one written with a different [`SCAN_CACHE_VERSION`], yields
/// [`Metadata::default`] (a re-read), never an error: the metadata is disposable.
fn load_metadata(path: &Path) -> Metadata {
    let Ok(bytes) = std::fs::read(path) else {
        return Metadata::default();
    };
    match postcard::from_bytes::<PersistedMetadata>(&bytes) {
        Ok(p) if p.version == SCAN_CACHE_VERSION => p.metadata,
        _ => Metadata::default(),
    }
}

/// The persisted per-root scan state (production): one [`ScanCache`] per root with
/// a durable identity. Seed the host with this at startup, **before** restoring the
/// sources, so the first scan is a warm diff. A root whose identity is missing /
/// corrupt is absent (a cold scan that mints a fresh namespace).
#[must_use]
pub fn load_scan_state() -> HashMap<PathBuf, ScanCache> {
    soul_player_dir().map_or_default(|sp| load_scan_state_in(&sp))
}

/// [`load_scan_state`] rooted under an explicit `config_root` (the parent of
/// `soul-audio-player/`), for tests.
#[cfg(test)]
#[must_use]
pub fn load_scan_state_at(config_root: &Path) -> HashMap<PathBuf, ScanCache> {
    load_scan_state_in(&config_root.join("soul-audio-player"))
}

/// The scan-state loader over the `<config>/soul-audio-player` dir `sp`.
fn load_scan_state_in(sp: &Path) -> HashMap<PathBuf, ScanCache> {
    // First v9 launch: a pre-v9 single-blob `scan_caches.bin` (any version) carried
    // no durable identity, so it cannot be migrated, read it as a cold start. Rename
    // it aside (never delete, never decode) so nothing is silently lost, then clean
    // the backup up once every recorded root has a persisted identity (below).
    let blob = sp.join("scan_caches.bin");
    let backup = sp.join("scan_caches.v4.bak");
    if blob.exists() {
        let _ = std::fs::rename(&blob, &backup);
    }

    let scan = sp.join("scan");
    let roots = read_roots(&scan.join("roots.toml"));
    let mut out = HashMap::new();
    let mut all_present = !roots.is_empty();
    for (root, entry) in &roots {
        match decode_identity_or_quarantine(&scan.join(format!("{}.identity", entry.key))) {
            Some(identity) => {
                let metadata = load_metadata(&scan.join(format!("{}.metadata", entry.key)));
                out.insert(
                    PathBuf::from(root),
                    ScanCache::from_parts(identity, metadata),
                );
            }
            None => all_present = false,
        }
    }
    // The v4 backup is kept until every recorded root has a durable identity; once
    // they all do, the pre-v9 cache is provably redundant, so drop it.
    if backup.exists() && all_present {
        let _ = std::fs::remove_file(&backup);
    }
    out
}

impl ScanStatePersister for FileScanState {
    fn persist_identity(&self, root: &Path, identity: &Identity) -> std::io::Result<()> {
        let encoded = identity.encode();
        let hash = fnv1a64(&encoded);
        // Skip the write when this identity is byte-for-byte what we last persisted
        // for this root (the encoding is deterministic): an unchanged library must
        // not rewrite (and re-fsync) its identity on every rescan.
        if self
            .persisted
            .lock()
            .expect("persisted mutex")
            .get(root)
            .copied()
            == Some(hash)
        {
            return Ok(());
        }
        let key = root_key(root);
        let path = self.identity_path(&key);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        durable_write(&path, &encoded)?;
        self.upsert_root(root, &key, identity.source_uid());
        self.persisted
            .lock()
            .expect("persisted mutex")
            .insert(root.to_path_buf(), hash);
        Ok(())
    }

    fn persist_metadata(&self, root: &Path, metadata: &Metadata) {
        let key = root_key(root);
        let path = self.metadata_path(&key);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let payload = PersistedMetadata {
            version: SCAN_CACHE_VERSION,
            metadata: metadata.clone(),
        };
        if let Ok(bytes) = postcard::to_allocvec(&payload) {
            let _ = atomic_write(&path, bytes);
        }
    }

    fn retire(&self, root: &Path) {
        let key = root_key(root);
        let retired = self.retired_dir();
        let _ = std::fs::create_dir_all(&retired);
        // Keep the identity (so a re-add resumes the same uids), drop the disposable
        // metadata, and forget the root so a re-persist after a restore writes.
        let _ = std::fs::rename(
            self.identity_path(&key),
            retired.join(format!("{key}.identity")),
        );
        let _ = std::fs::remove_file(self.metadata_path(&key));
        self.remove_root(root);
        self.persisted.lock().expect("persisted mutex").remove(root);
    }

    fn load_prior(&self, root: &Path) -> Option<ScanCache> {
        let key = root_key(root);
        let live = self.identity_path(&key);
        let retired = self.retired_dir().join(format!("{key}.identity"));
        // Restore a retired identity on re-add: move it back into `scan/`.
        if !live.exists() && retired.exists() {
            if let Some(dir) = live.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::rename(&retired, &live);
        }
        let identity = decode_identity_or_quarantine(&live)?;
        // A restored root re-appears in `roots.toml` so a plain load finds it too.
        self.upsert_root(root, &key, identity.source_uid());
        let metadata = load_metadata(&self.metadata_path(&key));
        Some(ScanCache::from_parts(identity, metadata))
    }

    fn recorded_source_uid(&self, root: &Path) -> Option<u64> {
        // The `source_uid` last written to `roots.toml` for this root (16-hex, as
        // `upsert_root` stores it). The host compares it against the scan's fresh
        // uid to spot an identity reset: a quarantined / lost identity leaves the
        // `roots.toml` entry in place (only the `.identity` file is renamed aside),
        // so the stale uid is still here while a cold scan mints a new one.
        let entry = read_roots(&self.roots_toml()).remove(&root.to_string_lossy().into_owned())?;
        u64::from_str_radix(&entry.source_uid, 16).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config write goes through a temp file + rename: it round-trips, OVERWRITES
    /// an existing file (the rename-over-target that must work on Windows too), and
    /// leaves no stray `.tmp`. The crash atomicity itself needs crash injection to
    /// exercise; this locks the temp-then-rename contract so a future edit can't
    /// quietly regress to a truncating in-place `fs::write`.
    #[test]
    fn atomic_write_overwrites_and_leaves_no_temp() {
        let dir = std::env::temp_dir().join(format!("soul_rune_atomic_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        atomic_write(&path, "first").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");

        atomic_write(&path, "second, longer content").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "second, longer content"
        );

        let mut tmp = path.into_os_string();
        tmp.push(".tmp");
        assert!(
            !PathBuf::from(tmp).exists(),
            "the temp file is renamed away, not left behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Each test thread resolves its own config dir by default (no opt-in, no
    /// lock), so a setting one test persists never shows up in another test.
    #[test]
    fn each_test_thread_gets_its_own_config_dir() {
        save_indexing_mode("gentle");
        assert_eq!(load_indexing_mode(), "gentle");
        let here = soul_player_dir();
        let (there, mode) = std::thread::spawn(|| (soul_player_dir(), load_indexing_mode()))
            .join()
            .unwrap();
        assert_ne!(here, there, "another thread resolves another dir");
        assert_eq!(mode, "auto", "and sees only defaults there");
    }

    /// The legacy `theme` key ("light"/"dark"/"system") migrates to
    /// `active_theme` ("day"/"night"/"system") when the new key is absent.
    #[test]
    fn legacy_theme_migrates_to_active_theme() {
        let cfg = Config {
            theme: "dark".into(),
            active_theme: String::new(),
            ..Default::default()
        };
        save(&cfg);
        assert_eq!(load().active_theme, "night");

        let cfg = Config {
            theme: "light".into(),
            active_theme: String::new(),
            ..Default::default()
        };
        save(&cfg);
        assert_eq!(load().active_theme, "day");
    }

    #[test]
    fn active_theme_round_trips() {
        save_active_theme("midnight-ocean");
        assert_eq!(load_active_theme(), "midnight-ocean");
    }

    #[test]
    fn custom_themes_round_trip_on_disk() {
        assert!(load_custom_themes().is_empty(), "starts empty");
        let spec = crate::theme::test_spec("ocean", "Ocean", true);
        save_custom_theme(&spec).unwrap();
        let loaded = load_custom_themes();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "ocean");
        assert_eq!(loaded[0].name, "Ocean");
        delete_custom_theme("ocean");
        assert!(load_custom_themes().is_empty(), "deleted");
    }

    #[test]
    fn load_skips_an_invalid_theme_file() {
        let dir = themes_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("broken.json"), "{ not valid theme }").unwrap();
        let good = crate::theme::test_spec("good", "Good", false);
        save_custom_theme(&good).unwrap();
        let loaded = load_custom_themes();
        assert_eq!(
            loaded.len(),
            1,
            "the broken file is skipped, the good one loads"
        );
        assert_eq!(loaded[0].id, "good");
    }

    /// When the atomic rename fails (on Windows a scanner or a second instance
    /// can hold `config.toml` open), the save falls back to writing the file in
    /// place: never silently lost, and no stray temp file is left behind.
    #[test]
    fn a_failed_rename_falls_back_to_a_direct_write() {
        let dir = soul_player_dir().unwrap().join("rename-fails");
        let path = dir.join("config.toml");
        save_to(&path, &Config::default());
        let cfg = Config {
            indexing_mode: "gentle".to_string(),
            ..Config::default()
        };
        save_to_with(&path, &cfg, |_, _| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "held open",
            ))
        });
        let back: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back.indexing_mode, "gentle", "the save landed anyway");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .filter(|n| n != "config.toml")
            .collect();
        assert!(leftovers.is_empty(), "no stray temp file: {leftovers:?}");
    }

    /// `save_to` replaces the file atomically: a reader racing a stream of saves
    /// reads either the old or the new complete config, never a truncated one.
    #[test]
    fn a_concurrent_reader_never_sees_a_torn_config() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "soul-audio-player-atomic-save-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("config.toml");
        let cfg = Config {
            nav_hidden: (0..2000).map(|i| format!("entry-{i}")).collect(),
            ..Config::default()
        };
        save_to(&path, &cfg);
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let writer = {
            let (path, cfg, done) = (path.clone(), cfg.clone(), done.clone());
            std::thread::spawn(move || {
                for _ in 0..200 {
                    save_to(&path, &cfg);
                }
                done.store(true, Ordering::Release);
            })
        };
        let mut torn = 0usize;
        while !done.load(Ordering::Acquire) {
            if let Ok(body) = std::fs::read_to_string(&path) {
                let complete = toml::from_str::<Config>(&body)
                    .is_ok_and(|back| back.nav_hidden.len() == cfg.nav_hidden.len());
                if !complete {
                    torn += 1;
                }
            }
        }
        writer.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(torn, 0, "a reader saw a partially written config");
    }

    #[test]
    fn config_toml_roundtrips() {
        let cfg = Config {
            sources: vec!["/music/a".into(), "/music/b".into()],
            remotes: vec!["http://server-a".into(), "http://server-b".into()],
            remotes_disabled: vec!["http://server-b".into()],
            theme: "dark".into(),
            active_theme: "night".into(),
            sidebar_width: 300.0,
            sidebar_collapsed: true,
            ui_zoom: 1.3,
            locale: "de".into(),
            nav_hidden: vec!["home".into()],
            sources_disabled: Vec::new(),
            managed_library_path: "/music/managed".into(),
            managed_library_template: "flat".into(),
            managed_library_strategy: "move".into(),
            eq_units: vec![DspUnitCfg {
                kind: "eq".into(),
                name: Some("my-name".into()),
                enabled: true,
                auto_headroom: true,
                preamp: -2.0,
                bands: vec![BandCfg {
                    kind: "low_shelf".into(),
                    freq: 90.0,
                    gain: 4.5,
                    q: 0.7,
                    enabled: true,
                }],
            }],
            eq_enabled: true,
            eq_preamp: -3.0,
            eq_bands: vec![BandCfg {
                kind: "low_shelf".into(),
                freq: 90.0,
                gain: 4.5,
                q: 0.7,
                enabled: true,
            }],
            indexing_mode: "gentle".into(),
            loudness_analysis: "full".into(),
            profiles: vec![ProfileCfg {
                name: "Studio".into(),
                chain: vec![DspUnitCfg {
                    kind: "eq".into(),
                    name: None,
                    enabled: true,
                    auto_headroom: true,
                    preamp: 1.0,
                    bands: Vec::new(),
                }],
                limiter: Default::default(),
            }],
            active_profile: 0,
            window: Some(WindowGeometry {
                x: 100,
                y: 80,
                w: 1280,
                h: 800,
                maximized: true,
            }),
            album_year_source: AlbumYearSource::Release,
            show_loudness_columns: false,
            update_auto_check: false,
            update_auto_install: true,
            move_prompt_kept: Some("/Users/me/Downloads/Soul Audio Player.app".into()),
            keybinds: HashMap::from([("play-pause".to_string(), "space".to_string())]),
            minimize_to_tray: true,
            tray_hint_seen: true,
            history_enabled: true,
            radio_autoplay: true,
            history_share_with_servers: true,
            history_retention: "1y".into(),
            album_artists_only: true,
            artist_credit_view: Some(ArtistCreditView::Performers),
            hide_device_manager: true,
            metadata_default_dest: "embed".into(),
            metadata_embed_backup: false,
        };
        let body = toml::to_string_pretty(&cfg).unwrap();
        let back: Config = toml::from_str(&body).unwrap();
        assert_eq!(back.keybinds, cfg.keybinds, "keybinds round-trip");
        assert_eq!(back.sources, cfg.sources);
        assert_eq!(back.remotes, cfg.remotes);
        assert_eq!(back.remotes_disabled, cfg.remotes_disabled);
        assert_eq!(back.theme, "dark");
        assert_eq!(back.window, cfg.window);
        assert_eq!(back.sidebar_width, 300.0);
        assert!(back.sidebar_collapsed);
        assert_eq!(back.ui_zoom, 1.3);
        assert_eq!(back.locale, "de");
        assert!(back.eq_enabled);
        assert_eq!(back.eq_preamp, -3.0);
        assert_eq!(back.eq_bands, cfg.eq_bands);
        assert_eq!(back.eq_units, cfg.eq_units);
        assert_eq!(back.nav_hidden, vec!["home".to_string()]);
        assert_eq!(back.managed_library_path, "/music/managed");
        assert_eq!(back.managed_library_template, "flat");
        assert_eq!(back.managed_library_strategy, "move");
        assert_eq!(back.profiles, cfg.profiles);
        assert_eq!(back.active_profile, 0);
        assert_eq!(back.album_year_source, AlbumYearSource::Release);
        assert!(!back.show_loudness_columns);
        assert!(!back.update_auto_check && back.update_auto_install);
        assert!(
            back.minimize_to_tray && back.tray_hint_seen,
            "tray prefs round-trip"
        );
        assert!(
            back.history_enabled && back.history_share_with_servers,
            "history prefs round-trip"
        );
        assert_eq!(back.history_retention, "1y");
        assert!(back.radio_autoplay, "radio-autoplay round-trips");
        assert!(back.hide_device_manager, "hide-device-manager round-trips");
        assert_eq!(
            back.artist_credit_view,
            Some(ArtistCreditView::Performers),
            "artist-credit view round-trips"
        );
        assert_eq!(back.metadata_default_dest, "embed");
        assert!(
            !back.metadata_embed_backup,
            "embed-backup preference round-trips"
        );
    }

    #[test]
    fn album_year_source_round_trips_and_defaults_to_original() {
        let _g = use_test_config_dir();
        assert_eq!(load_album_year(), AlbumYearSource::Original); // default
        save_album_year(AlbumYearSource::Release);
        assert_eq!(load_album_year(), AlbumYearSource::Release);
    }

    #[test]
    fn loudness_columns_round_trip_and_default_to_shown() {
        let _g = use_test_config_dir();
        assert!(load_show_loudness_columns(), "shown by default"); // default true
        save_show_loudness_columns(false);
        assert!(!load_show_loudness_columns());
        save_show_loudness_columns(true);
        assert!(load_show_loudness_columns());
    }

    #[test]
    fn artist_credit_view_round_trips_and_defaults_to_performers() {
        let _g = use_test_config_dir();
        // Default: Performers (the long-standing "every performing credit" behaviour).
        assert_eq!(load_artist_credit_view(), ArtistCreditView::Performers);
        save_artist_credit_view(ArtistCreditView::Main);
        assert_eq!(load_artist_credit_view(), ArtistCreditView::Main);
        save_artist_credit_view(ArtistCreditView::AllCredits);
        assert_eq!(load_artist_credit_view(), ArtistCreditView::AllCredits);
    }

    #[test]
    fn a_pre_enum_config_migrates_album_artists_only_to_a_view() {
        // A config written before the enum (only the old bool) maps on load:
        // album_artists_only = true -> Main, false -> Performers.
        let _g = use_test_config_dir();
        let cfg = Config {
            album_artists_only: true,
            artist_credit_view: None,
            ..Default::default()
        };
        save(&cfg);
        assert_eq!(load_artist_credit_view(), ArtistCreditView::Main);
    }

    #[test]
    fn minimize_to_tray_round_trips_and_defaults_to_off() {
        let _g = use_test_config_dir();
        assert!(!load_minimize_to_tray(), "off by default"); // opt-in
        save_minimize_to_tray(true);
        assert!(load_minimize_to_tray());
        save_minimize_to_tray(false);
        assert!(!load_minimize_to_tray());
    }

    #[test]
    fn hide_device_manager_round_trips_and_defaults_to_shown() {
        let _g = use_test_config_dir();
        assert!(!load_hide_device_manager(), "shown by default"); // opt-in to hide
        save_hide_device_manager(true);
        assert!(load_hide_device_manager());
        save_hide_device_manager(false);
        assert!(!load_hide_device_manager());
    }

    #[test]
    fn tray_hint_seen_round_trips_and_defaults_to_unseen() {
        let _g = use_test_config_dir();
        assert!(!load_tray_hint_seen(), "unseen by default");
        save_tray_hint_seen(true);
        assert!(load_tray_hint_seen());
    }

    #[test]
    fn history_prefs_round_trip_and_default_off() {
        let _g = use_test_config_dir();
        assert!(!load_history_enabled());
        assert!(!load_history_share_servers());
        assert_eq!(load_history_retention(), "off");
        save_history_enabled(true);
        save_history_share_servers(true);
        save_history_retention("1y");
        assert!(load_history_enabled());
        assert!(load_history_share_servers());
        assert_eq!(load_history_retention(), "1y");
    }

    #[test]
    fn radio_autoplay_defaults_off_and_round_trips() {
        let _g = use_test_config_dir();
        assert!(!load_radio_autoplay(), "radio autoplay is off by default");
        save_radio_autoplay(true);
        assert!(load_radio_autoplay(), "the saved value loads back");
        save_radio_autoplay(false);
        assert!(!load_radio_autoplay());
    }

    #[test]
    fn a_config_written_before_minimize_to_tray_loads_as_off() {
        // Older configs / the e2e harness write no `minimize_to_tray` key: it must
        // deserialize to `false` (close still quits), not surprise users.
        let back: Config = toml::from_str("theme = 'dark'\n").unwrap();
        assert!(!back.minimize_to_tray && !back.tray_hint_seen);
    }

    #[test]
    fn metadata_default_dest_round_trips_and_defaults_to_overlay() {
        let _g = use_test_config_dir();
        assert_eq!(
            load_metadata_default_dest(),
            MetaDest::Overlay,
            "the safe, reversible default"
        );
        save_metadata_default_dest(MetaDest::Embed);
        assert_eq!(load_metadata_default_dest(), MetaDest::Embed);
        save_metadata_default_dest(MetaDest::Both);
        assert_eq!(load_metadata_default_dest(), MetaDest::Both);
        save_metadata_default_dest(MetaDest::Overlay);
        assert_eq!(load_metadata_default_dest(), MetaDest::Overlay);
    }

    #[test]
    fn metadata_embed_backup_defaults_on_and_round_trips() {
        let _g = use_test_config_dir();
        assert!(load_metadata_embed_backup(), "backups are kept by default");
        save_metadata_embed_backup(false);
        assert!(!load_metadata_embed_backup());
        save_metadata_embed_backup(true);
        assert!(load_metadata_embed_backup());
    }

    #[test]
    fn a_config_written_before_metadata_settings_loads_the_safe_defaults() {
        // Older configs / the e2e harness write no metadata keys: default to the
        // reversible overlay destination with backups kept.
        let back: Config = toml::from_str("theme = 'dark'\n").unwrap();
        assert_eq!(back.metadata_default_dest, "overlay");
        assert!(back.metadata_embed_backup);
    }

    #[test]
    fn update_prefs_round_trip_and_default_to_check_but_not_install() {
        assert_eq!(
            load_update_prefs(),
            (true, false),
            "check on, auto-install off by default"
        );
        save_update_auto_check(false);
        save_update_auto_install(true);
        assert_eq!(load_update_prefs(), (false, true));
        save_update_auto_check(true);
        assert_eq!(load_update_prefs(), (true, true));
    }

    #[test]
    fn a_config_written_before_the_update_settings_keeps_checking() {
        // The e2e harness and older builds write configs without these keys: they
        // must load as "check on, install off", and a bare key sets just itself.
        let cfg: Config = toml::from_str("theme = \"dark\"\n").unwrap();
        assert!(cfg.update_auto_check && !cfg.update_auto_install);
        let cfg: Config = toml::from_str("update_auto_check = false\n").unwrap();
        assert!(!cfg.update_auto_check && !cfg.update_auto_install);
    }

    #[test]
    fn a_config_written_before_the_loudness_columns_setting_loads_as_shown() {
        // A TOML body with no `show_loudness_columns` key must deserialize to `true`
        // (the serde field default), not bool's `false`, existing users keep the
        // columns they have always had.
        let back: Config = toml::from_str("theme = 'dark'\n").unwrap();
        assert!(back.show_loudness_columns);
    }

    #[test]
    fn profiles_roundtrip_migrate_default_and_mirror_the_active_chain() {
        let _g = use_test_config_dir();
        // No profiles saved yet, but a legacy chain exists → one "Default" profile
        // carrying that chain.
        save_dsp_chain(&[DspUnit::Eq(EqUnit {
            preamp_db: -4.0,
            ..EqUnit::default()
        })]);
        let migrated = load_profiles();
        assert_eq!(migrated.active_index(), 0);
        assert_eq!(migrated.len(), 1, "a lone Default profile is synthesized");
        assert_eq!(migrated.active().unwrap().name, "Default");
        assert_eq!(
            migrated.active_chain().unwrap().units[0]
                .as_eq()
                .unwrap()
                .preamp_db,
            -4.0
        );

        // Two explicit profiles with active = 1 reload with their names, chains and
        // the active index intact.
        let studio = Profile::new(
            "Studio",
            DspChain::new(vec![DspUnit::Eq(EqUnit {
                preamp_db: -2.0,
                ..EqUnit::default()
            })]),
        );
        let bass = Profile::new(
            "Bass",
            DspChain::new(vec![DspUnit::Eq(EqUnit {
                preamp_db: 3.0,
                ..EqUnit::default()
            })]),
        );
        save_profiles(&ProfileSet::new(vec![studio.clone(), bass.clone()], 1));
        let back = load_profiles();
        assert_eq!(back.active_index(), 1);
        assert_eq!(back.len(), 2);
        assert_eq!(back.profiles()[0], studio);
        assert_eq!(back.profiles()[1], bass);

        // The active profile's chain mirrors into the legacy `eq_units`, so an older
        // build (load_dsp_chain) still loads the right live chain.
        assert_eq!(
            load_dsp_chain()[0].as_eq().unwrap().preamp_db,
            3.0,
            "eq_units mirrors the active profile"
        );

        // An out-of-range active index clamps to the last profile.
        save_profiles(&ProfileSet::new(vec![studio], 9));
        assert_eq!(
            load_profiles().active_index(),
            0,
            "the active index clamps into range"
        );
    }

    #[test]
    fn dsp_chain_roundtrips_and_an_untagged_entry_loads_as_eq() {
        let _g = use_test_config_dir();
        // A DspUnit::Eq survives the full save → load round-trip through the shared
        // config file (bands, preamp and enable all reload).
        let unit = DspUnit::Eq(EqUnit {
            bands: vec![Band {
                kind: BandKind::LowShelf,
                freq: 90.0,
                gain_db: 4.5,
                q: 0.7,
                enabled: true,
            }],
            preamp_db: -2.0,
            enabled: true,
            auto_headroom: true,
            name: Some("my-name".into()),
        });
        save_dsp_chain(std::slice::from_ref(&unit));
        let back = load_dsp_chain();
        assert_eq!(back.len(), 1, "the saved unit reloads");
        assert_eq!(
            back[0].name(),
            Some("my-name"),
            "the user-given name reloads"
        );
        let eq = back[0].as_eq().expect("round-trips as an EQ unit");
        assert!(eq.enabled);
        assert_eq!(eq.preamp_db, -2.0);
        assert_eq!(eq.bands.len(), 1);
        assert_eq!(eq.bands[0].kind, BandKind::LowShelf);

        // An unnamed unit stays unnamed (the field is skipped on disk, defaulted on
        // load) rather than reloading as an empty string.
        let unnamed = DspUnit::Eq(EqUnit::default());
        save_dsp_chain(std::slice::from_ref(&unnamed));
        assert_eq!(
            load_dsp_chain()[0].name(),
            None,
            "an unnamed unit reloads as unnamed"
        );

        // An OLD entry written before the `kind` tag existed (no `kind` field) still
        // deserializes, defaulting to kind "eq", and maps to a DspUnit::Eq.
        let untagged: DspUnitCfg =
            toml::from_str("enabled = true\npreamp = -1.5\nbands = []\n").unwrap();
        assert_eq!(
            untagged.kind, "eq",
            "an untagged entry defaults to the EQ kind"
        );
        let as_unit = untagged
            .to_unit()
            .expect("an untagged (eq) entry builds a unit");
        assert!(matches!(as_unit, DspUnit::Eq(_)), "untagged → DspUnit::Eq");

        // An unknown future kind is skipped (forward-compatible), not misread as EQ.
        let unknown = DspUnitCfg {
            kind: "compressor".into(),
            name: None,
            enabled: true,
            auto_headroom: true,
            preamp: 0.0,
            bands: Vec::new(),
        };
        assert!(unknown.to_unit().is_none(), "an unknown kind is skipped");
    }

    #[test]
    fn managed_library_roundtrips_and_empty_path_is_unset() {
        // Round-trip the real write (`apply_managed`) + read (`managed_from`) cores
        // through serde on a dedicated temp file, like the output-device /
        // replaygain tests.
        let dir = std::env::temp_dir().join(format!("soul_rune_managed_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let roundtrip = |dest: Option<&Path>, template: &str, strategy: &str| {
            let mut cfg = Config::default();
            apply_managed(&mut cfg, dest, template, strategy);
            std::fs::write(&path, toml::to_string_pretty(&cfg).unwrap()).unwrap();
            let back: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            managed_from(&back)
        };

        let (dest, template, strategy) = roundtrip(
            Some(Path::new("/music/managed")),
            "genre-artist-album",
            "move",
        );
        assert_eq!(dest, Some(PathBuf::from("/music/managed")));
        assert_eq!(template, "genre-artist-album");
        assert_eq!(strategy, "move");

        // A None destination stores an empty path (= unset) and reloads as None.
        let (dest, template, strategy) = roundtrip(None, "flat", "copy");
        assert_eq!(dest, None, "a None destination reloads as unset");
        assert_eq!(template, "flat");
        assert_eq!(strategy, "copy");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sources_disabled_roundtrips_and_old_config_is_all_enabled() {
        let _config_guard = use_test_config_dir();
        save_sources_enabled(&[(PathBuf::from("/a"), true), (PathBuf::from("/b"), false)]);
        let back = load_sources_with_enabled();
        assert_eq!(
            back,
            vec![(PathBuf::from("/a"), true), (PathBuf::from("/b"), false)]
        );
        // A legacy config (only `sources`, no `sources_disabled`) loads all-enabled.
        save_sources(&[PathBuf::from("/a"), PathBuf::from("/b")]);
        assert_eq!(
            load_sources_with_enabled(),
            vec![(PathBuf::from("/a"), true), (PathBuf::from("/b"), true)]
        );
    }

    #[test]
    fn load_sources_ignores_a_remote_url_leaked_into_sources() {
        let _config_guard = use_test_config_dir();
        // A config corrupted by the earlier leak: a real local folder plus a remote
        // server URL that was wrongly persisted into `sources`.
        save_sources_enabled(&[
            (PathBuf::from("/music"), true),
            (PathBuf::from("https://sas.soulaudio.co"), true),
        ]);
        assert_eq!(
            load_sources_with_enabled(),
            vec![(PathBuf::from("/music"), true)],
            "a remote URL leaked into `sources` is ignored on load (self-heal); only local folders remain"
        );
    }

    #[test]
    fn remotes_roundtrip_dedupe_and_remove() {
        let _config_guard = use_test_config_dir();
        // Drain to a known-empty starting point: `remotes` is additive
        // (save_remote appends, never overwrites), so, unlike the other
        // settings here, which fully replace their field, a sibling test
        // sharing this process-wide config file could otherwise leave a
        // stray url behind that would break the exact-equality assertions
        // below.
        for url in load_remotes() {
            remove_remote(&url);
        }
        save_remote("http://a");
        save_remote("http://b");
        assert_eq!(
            load_remotes(),
            vec!["http://a".to_string(), "http://b".to_string()]
        );

        // Re-saving an already-present url dedupes rather than duplicating.
        save_remote("http://a");
        assert_eq!(
            load_remotes(),
            vec!["http://a".to_string(), "http://b".to_string()],
            "re-adding the same url must not duplicate it"
        );

        remove_remote("http://a");
        assert_eq!(
            load_remotes(),
            vec!["http://b".to_string()],
            "removing a url drops only that one"
        );

        // Removing something never added is a no-op, not an error.
        remove_remote("http://never-added");
        assert_eq!(load_remotes(), vec!["http://b".to_string()]);
    }

    #[test]
    fn remotes_disabled_roundtrips_and_old_config_is_all_enabled() {
        let _config_guard = use_test_config_dir();
        for url in load_remotes() {
            remove_remote(&url);
        }
        save_remote("http://a");
        save_remote("http://b");

        // Fresh config, nothing toggled yet: everything enabled.
        assert!(load_remotes_disabled().is_empty());

        set_remote_enabled("http://a", false);
        assert_eq!(
            load_remotes_disabled(),
            vec!["http://a".to_string()],
            "disabling a remote adds it to the disabled set"
        );

        // Re-disabling dedupes rather than duplicating.
        set_remote_enabled("http://a", false);
        assert_eq!(load_remotes_disabled(), vec!["http://a".to_string()]);

        set_remote_enabled("http://a", true);
        assert!(
            load_remotes_disabled().is_empty(),
            "re-enabling drops it from the disabled set"
        );

        // Removing a remote drops any stored disabled flag for it too.
        set_remote_enabled("http://b", false);
        remove_remote("http://b");
        assert!(
            load_remotes_disabled().is_empty(),
            "removing a remote clears its disabled flag"
        );

        for url in load_remotes() {
            remove_remote(&url);
        }
    }

    #[test]
    fn partial_config_fills_defaults() {
        // A config written by an older build (no `locale` yet) still loads, with
        // the missing field taking its default.
        let back: Config = toml::from_str("theme = \"light\"\n").unwrap();
        assert_eq!(back.theme, "light");
        assert_eq!(back.locale, "system");
        assert_eq!(back.sidebar_width, DEFAULT_WIDTH);
    }

    /// `load()` migrates the pre-TOML plain-text files (`sources.txt`/`theme.txt`/
    /// `sidebar.txt`) into `config.toml` exactly once. A regression here silently
    /// wipes an upgrading user's saved sources, theme, and sidebar on first launch,
    /// so it is worth a direct `load()` test (not just `toml::from_str`).
    #[test]
    fn load_migrates_legacy_txt_files_once() {
        let _g = use_test_config_dir();
        let dir = soul_player_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        // This thread's config dir starts empty; make sure there is NO config.toml,
        // then drop in the plain-text files an older build left behind.
        let _ = std::fs::remove_file(dir.join("config.toml"));
        std::fs::write(dir.join("sources.txt"), "/music/a\n/music/b\n").unwrap();
        std::fs::write(dir.join("theme.txt"), "dark\n").unwrap();
        std::fs::write(dir.join("sidebar.txt"), "300\ncollapsed\n").unwrap();

        let cfg = load();
        assert_eq!(
            cfg.sources,
            vec!["/music/a".to_string(), "/music/b".to_string()],
            "legacy sources migrate"
        );
        assert_eq!(cfg.theme, "dark", "legacy theme migrates");
        assert_eq!(cfg.sidebar_width, 300.0, "legacy sidebar width migrates");
        assert!(cfg.sidebar_collapsed, "legacy collapsed state migrates");
        assert!(
            dir.join("config.toml").exists(),
            "migration persists config.toml so it runs exactly once"
        );

        // With config.toml now written, a second load reads IT, not the legacy files:
        // delete them and prove the migrated values survive.
        for f in ["sources.txt", "theme.txt", "sidebar.txt"] {
            std::fs::remove_file(dir.join(f)).unwrap();
        }
        let again = load();
        assert_eq!(
            again.sources, cfg.sources,
            "second load reads the migrated config.toml, not the (now gone) legacy files"
        );
        assert_eq!(again.theme, "dark");

        let _ = std::fs::remove_file(dir.join("config.toml"));
    }

    /// A corrupt `config.toml` must recover to defaults, never panic or hang, the
    /// `toml::from_str` failure in `load()` falls through to the legacy migration
    /// (absent here) and then `Config::default()`.
    #[test]
    fn load_recovers_from_a_garbled_config() {
        let _g = use_test_config_dir();
        let dir = soul_player_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["sources.txt", "theme.txt", "sidebar.txt"] {
            let _ = std::fs::remove_file(dir.join(f));
        }
        std::fs::write(dir.join("config.toml"), "not = valid = toml [[[\n").unwrap();

        let cfg = load();
        assert_eq!(
            cfg.theme,
            Config::default().theme,
            "a garbled config recovers to the default theme, not a panic"
        );
        assert_eq!(
            cfg.sidebar_width, DEFAULT_WIDTH,
            "garbled config recovers to the default sidebar width"
        );
        assert!(
            cfg.sources.is_empty(),
            "garbled config recovers to no sources"
        );

        let _ = std::fs::remove_file(dir.join("config.toml"));
    }

    #[test]
    fn out_of_range_width_clamps() {
        let wide = Config {
            sidebar_width: 999.0,
            ..Config::default()
        };
        assert_eq!(wide.sidebar_width.clamp(MIN_WIDTH, MAX_WIDTH), MAX_WIDTH);
    }

    #[test]
    fn geometry_normal_window_stores_current_rect() {
        let g = geometry_to_save((50, 60), (1000, 700), false, false, None);
        assert_eq!(
            g,
            Some(WindowGeometry {
                x: 50,
                y: 60,
                w: 1000,
                h: 700,
                maximized: false
            })
        );
    }

    #[test]
    fn geometry_minimized_is_not_saved() {
        let prev = Some(WindowGeometry {
            x: 1,
            y: 2,
            w: 800,
            h: 600,
            maximized: false,
        });
        assert_eq!(geometry_to_save((0, 0), (0, 0), false, true, prev), None);
    }

    #[test]
    fn geometry_maximized_keeps_previous_normal_rect() {
        // When quitting maximized, the stored rect must stay the last *normal* one
        // so un-maximize returns there, only the flag flips.
        let prev = Some(WindowGeometry {
            x: 50,
            y: 60,
            w: 1000,
            h: 700,
            maximized: false,
        });
        let g = geometry_to_save((0, 0), (3840, 2160), true, false, prev);
        assert_eq!(
            g,
            Some(WindowGeometry {
                x: 50,
                y: 60,
                w: 1000,
                h: 700,
                maximized: true
            })
        );
    }

    #[test]
    fn geometry_maximized_with_no_history_falls_back_to_current() {
        let g = geometry_to_save((0, 0), (3840, 2160), true, false, None);
        assert_eq!(
            g,
            Some(WindowGeometry {
                x: 0,
                y: 0,
                w: 3840,
                h: 2160,
                maximized: true
            })
        );
    }

    // A primary 1920x1080 at origin and a secondary 2560x1440 to its right.
    fn two_monitors() -> Vec<DisplayBounds> {
        vec![
            DisplayBounds {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
                primary: true,
            },
            DisplayBounds {
                x: 1920,
                y: 0,
                w: 2560,
                h: 1440,
                primary: false,
            },
        ]
    }

    #[test]
    fn clamp_window_fully_on_a_monitor_is_unchanged() {
        let g = WindowGeometry {
            x: 100,
            y: 100,
            w: 800,
            h: 600,
            maximized: false,
        };
        assert_eq!(clamp_to_displays(g, &two_monitors()), g);
    }

    #[test]
    fn clamp_window_on_the_secondary_monitor_stays_there() {
        // Fully inside the secondary (1920..4480, 0..1440) → untouched.
        let g = WindowGeometry {
            x: 2000,
            y: 100,
            w: 1000,
            h: 800,
            maximized: false,
        };
        assert_eq!(clamp_to_displays(g, &two_monitors()), g);
    }

    #[test]
    fn clamp_window_hanging_off_an_edge_is_pulled_fully_onto_its_monitor() {
        // Mostly on the primary but spilling past its right edge (1600+800 > 1920).
        let g = WindowGeometry {
            x: 1600,
            y: 100,
            w: 800,
            h: 600,
            maximized: false,
        };
        let only_primary = &two_monitors()[..1];
        assert_eq!(
            clamp_to_displays(g, only_primary),
            WindowGeometry {
                x: 1120,
                y: 100,
                w: 800,
                h: 600,
                maximized: false
            }
        );
    }

    #[test]
    fn clamp_window_on_a_disconnected_monitor_centers_on_primary() {
        // Saved far away (an unplugged external) → overlaps nothing → centered on
        // the primary: x = (1920-800)/2 = 560, y = (1080-600)/2 = 240.
        let g = WindowGeometry {
            x: 5000,
            y: 5000,
            w: 800,
            h: 600,
            maximized: false,
        };
        assert_eq!(
            clamp_to_displays(g, &two_monitors()),
            WindowGeometry {
                x: 560,
                y: 240,
                w: 800,
                h: 600,
                maximized: false
            }
        );
    }

    #[test]
    fn clamp_window_larger_than_its_monitor_shrinks_to_fit() {
        let g = WindowGeometry {
            x: 0,
            y: 0,
            w: 3000,
            h: 2000,
            maximized: false,
        };
        let only_primary = &two_monitors()[..1];
        assert_eq!(
            clamp_to_displays(g, only_primary),
            WindowGeometry {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
                maximized: false
            }
        );
    }

    #[test]
    fn clamp_with_no_display_info_trusts_the_saved_geometry() {
        let g = WindowGeometry {
            x: -4000,
            y: -4000,
            w: 800,
            h: 600,
            maximized: false,
        };
        assert_eq!(clamp_to_displays(g, &[]), g);
    }

    #[test]
    fn clamp_preserves_the_maximized_flag() {
        let g = WindowGeometry {
            x: 5000,
            y: 5000,
            w: 800,
            h: 600,
            maximized: true,
        };
        assert!(clamp_to_displays(g, &two_monitors()).maximized);
    }

    #[test]
    fn save_then_load_output_device_roundtrips() {
        let dir = std::env::temp_dir().join(format!("soul_rune_dev_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("output_device.txt");
        save_device_to(&path, Some("Speakers (Realtek)")).unwrap();
        assert_eq!(
            load_device_from(&path),
            Some("Speakers (Realtek)".to_string()),
            "the saved device name reloads verbatim"
        );
        // None (and a blank name) persist as the system default, a blank file.
        save_device_to(&path, None).unwrap();
        assert_eq!(
            load_device_from(&path),
            None,
            "None reloads as the system default"
        );
        save_device_to(&path, Some("   ")).unwrap();
        assert_eq!(
            load_device_from(&path),
            None,
            "a blank name is the system default, not a device"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_missing_output_device_is_none() {
        assert!(
            load_device_from(Path::new("/no/such/soul-audio-player/output_device.txt")).is_none()
        );
    }

    #[test]
    fn save_then_load_output_exclusive_roundtrips() {
        let dir = std::env::temp_dir().join(format!("soul_rune_excl_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("output_exclusive.txt");
        save_exclusive_to(&path, true).unwrap();
        assert!(load_exclusive_from(&path), "exclusive=on reloads as on");
        save_exclusive_to(&path, false).unwrap();
        assert!(
            !load_exclusive_from(&path),
            "exclusive=off reloads as off (a blank file)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_missing_output_exclusive_is_off() {
        assert!(
            !load_exclusive_from(Path::new("/no/such/soul-audio-player/output_exclusive.txt")),
            "a missing file defaults to shared (off)"
        );
    }

    #[test]
    fn output_follow_default_round_trips_and_defaults_to_off() {
        let _g = use_test_config_dir();
        assert!(!load_output_follow_default(), "off by default");
        save_output_follow_default(true);
        assert!(load_output_follow_default(), "follow=on reloads as on");
        save_output_follow_default(false);
        assert!(!load_output_follow_default(), "follow=off reloads as off");
    }

    #[test]
    fn replaygain_mode_persists_on_off_and_migrates_legacy() {
        let dir = std::env::temp_dir().join(format!("soul_rune_rg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("replaygain.txt");
        // Off and the single on-mode (Auto) round-trip; the preamp is gone (always 0).
        for mode in [ReplayGainMode::Off, ReplayGainMode::Auto] {
            save_rg_to(&path, mode, 0.0).unwrap();
            let (m, pa) = load_rg_from(&path);
            assert_eq!(m, mode, "mode reloads verbatim");
            assert_eq!(pa, 0.0, "preamp is no longer persisted");
        }
        // A legacy file (mode + preamp line, Track/Album) migrates to Auto, preamp dropped.
        for legacy in ["track\n3", "album\n-4.5"] {
            std::fs::write(&path, legacy).unwrap();
            let (m, pa) = load_rg_from(&path);
            assert_eq!(m, ReplayGainMode::Auto, "legacy on-mode migrates to Auto");
            assert_eq!(pa, 0.0, "legacy preamp is ignored");
        }
        // A legacy explicit "off" (with a stale preamp line) stays Off.
        std::fs::write(&path, "off\n6").unwrap();
        assert_eq!(load_rg_from(&path).0, ReplayGainMode::Off);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_missing_replaygain_is_default() {
        let (mode, preamp) = load_rg_from(Path::new("/no/such/soul-audio-player/replaygain.txt"));
        assert_eq!(mode, ReplayGainMode::Off);
        assert_eq!(preamp, 0.0);
    }

    fn tl(integrated: f32) -> TrackLoudness {
        TrackLoudness {
            integrated_lufs: integrated,
            lra: 8.5,
            true_peak_dbtp: -1.3,
            plr: 11.2,
            dr: 10.0,
        }
    }

    #[test]
    fn loudness_cache_roundtrips_a_valid_entry() {
        let dir = std::env::temp_dir().join(format!("soul_rune_loud_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cache = dir.join("loudness_cache.txt");

        // A real audio-ish file to stamp (content only matters for mtime+size).
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"some bytes standing in for audio").unwrap();

        record_loudness_to(&cache, &audio, &tl(-4.25)).unwrap();
        let loaded = load_loudness_from(&cache);
        assert_eq!(loaded.len(), 1, "the recorded entry reloads");
        assert_eq!(loaded[0].0, audio, "path reloads verbatim");
        assert_eq!(
            loaded[0].1,
            tl(-4.25),
            "the full metric set reloads verbatim"
        );

        // Upsert the same path → still one entry, the new metrics win (dedup).
        record_loudness_to(&cache, &audio, &tl(1.5)).unwrap();
        let loaded = load_loudness_from(&cache);
        assert_eq!(loaded.len(), 1, "an upsert dedups by path");
        assert_eq!(loaded[0].1, tl(1.5), "the newer metrics win");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loudness_cache_invalidates_a_stale_or_missing_entry() {
        let dir = std::env::temp_dir().join(format!("soul_rune_loud_stale_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cache = dir.join("loudness_cache.txt");

        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original content").unwrap();
        record_loudness_to(&cache, &audio, &tl(-4.25)).unwrap();
        assert_eq!(load_loudness_from(&cache).len(), 1, "fresh entry loads");

        // Change the file's size (and content) → the recorded stamp no longer
        // matches → the stale gain is dropped on load.
        std::fs::write(&audio, b"replaced with different, longer content").unwrap();
        assert!(
            load_loudness_from(&cache).is_empty(),
            "a changed file invalidates its cached gain"
        );

        // A record for a vanished file persists nothing to re-seed later.
        let gone = dir.join("missing.flac");
        record_loudness_to(&cache, &gone, &tl(0.0)).unwrap();
        assert!(
            load_loudness_from(&cache).is_empty(),
            "an un-stat-able file is never cached"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_missing_loudness_cache_is_empty() {
        assert!(
            load_loudness_from(Path::new("/no/such/soul-audio-player/loudness_cache.txt"))
                .is_empty()
        );
    }

    #[test]
    fn loudness_v2_roundtrips_by_audio_key() {
        // The v2 cache is keyed by the retag-stable audio content key (u64, hex), not the
        // path, so a line is "<16 hex>\t<integrated>\t<lra>\t<true_peak>\t<plr>\t<dr>".
        let dir = std::env::temp_dir().join(format!("soul_rune_loud_v2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let v2 = dir.join("loudness.v2.tsv");

        let key: u64 = 0x8000_0000_dead_beef; // bit63 set, FLAC-MD5-style key
        record_loudness_v2_to(&v2, key, &tl(-9.0)).unwrap();
        let body = std::fs::read_to_string(&v2).unwrap();
        assert_eq!(body.lines().filter(|l| !l.is_empty()).count(), 1);
        assert!(
            body.starts_with("80000000deadbeef\t"),
            "the key is zero-padded lowercase hex: {body:?}"
        );

        let loaded = load_loudness_v2_from(&v2);
        assert_eq!(
            loaded,
            vec![(key, tl(-9.0))],
            "the entry reloads by audio key"
        );

        // Upsert the same key → one entry, the newer metrics win (dedup).
        record_loudness_v2_to(&v2, key, &tl(2.0)).unwrap();
        let loaded = load_loudness_v2_from(&v2);
        assert_eq!(loaded.len(), 1, "an upsert dedups by audio key");
        assert_eq!(loaded[0].1, tl(2.0), "the newer metrics win");

        // A different key coexists.
        record_loudness_v2_to(&v2, 0x1234, &tl(-3.0)).unwrap();
        let mut loaded = load_loudness_v2_from(&v2);
        loaded.sort_by_key(|(k, _)| *k);
        assert_eq!(loaded, vec![(0x1234, tl(-3.0)), (key, tl(2.0))]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_loudness_migrates_live_fresh_drops_stale_keeps_unseen_and_is_a_noop_second_run() {
        let dir = std::env::temp_dir().join(format!("soul_rune_loud_mig_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let legacy = dir.join("loudness_cache.txt");
        let v2 = dir.join("loudness.v2.tsv");

        // Live + fresh: on disk, its recorded stamp still matches, and it is a live track.
        let fresh = dir.join("fresh.flac");
        std::fs::write(&fresh, b"fresh audio bytes").unwrap();
        record_loudness_to(&legacy, &fresh, &tl(-7.0)).unwrap();

        // Stale: present on disk, but edited after the loudness was recorded (stamp differs).
        let stale = dir.join("stale.flac");
        std::fs::write(&stale, b"stale audio bytes v1").unwrap();
        record_loudness_to(&legacy, &stale, &tl(-5.0)).unwrap();
        std::fs::write(&stale, b"stale audio bytes v2 (edited, now longer)").unwrap();

        // Unseen/offline: a recorded line whose file is now absent (an unplugged source).
        let unseen = dir.join("unseen.flac");
        std::fs::write(&unseen, b"will go offline").unwrap();
        record_loudness_to(&legacy, &unseen, &tl(-3.0)).unwrap();
        std::fs::remove_file(&unseen).unwrap();

        // Only `fresh` is a live track (audio key 0xA1); `stale`/`unseen` are not offered.
        let live = vec![(fresh.clone(), 0xA1u64)];
        migrate_legacy_loudness_between(&legacy, &v2, &live).unwrap();

        // v2 carries ONLY the live, fresh entry (keyed by its audio key).
        assert_eq!(
            load_loudness_v2_from(&v2),
            vec![(0xA1u64, tl(-7.0))],
            "only the live, fresh line migrated"
        );

        // Legacy keeps only the offline line; fresh (converted) and stale (dropped) are gone.
        let body = std::fs::read_to_string(&legacy).unwrap_or_default();
        let lines: Vec<&str> = body.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines.len(), 1, "only the offline line survives: {lines:?}");
        assert!(
            lines[0].contains("unseen.flac"),
            "the kept line is the offline one"
        );
        assert!(!body.contains("fresh.flac"), "a converted line is dropped");
        assert!(
            !body.contains("stale.flac"),
            "a provably-stale line is dropped"
        );

        // Second run is a no-op: neither file changes.
        let v2_before = std::fs::read_to_string(&v2).unwrap();
        let legacy_before = std::fs::read_to_string(&legacy).unwrap_or_default();
        migrate_legacy_loudness_between(&legacy, &v2, &live).unwrap();
        assert_eq!(
            std::fs::read_to_string(&v2).unwrap(),
            v2_before,
            "v2 unchanged on a second run (existing key wins)"
        );
        assert_eq!(
            std::fs::read_to_string(&legacy).unwrap_or_default(),
            legacy_before,
            "legacy unchanged on a second run"
        );

        // Delete-when-empty: a legacy file with only convertible lines is removed entirely.
        let legacy2 = dir.join("loudness_cache2.txt");
        let v2b = dir.join("loudness2.v2.tsv");
        record_loudness_to(&legacy2, &fresh, &tl(-7.0)).unwrap();
        migrate_legacy_loudness_between(&legacy2, &v2b, &live).unwrap();
        assert!(!legacy2.exists(), "a fully-migrated legacy file is deleted");
        assert_eq!(load_loudness_v2_from(&v2b), vec![(0xA1u64, tl(-7.0))]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrate_keeps_an_unparseable_legacy_line_when_a_sibling_converts() {
        // Losslessness: a corrupt/unrecognized legacy line must never be silently dropped,
        // even when a SIBLING line converts (which triggers the rewrite). It is kept in the
        // backup for inspection.
        let dir = std::env::temp_dir().join(format!("soul_rune_loud_keep_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let legacy = dir.join("loudness_cache.txt");
        let v2 = dir.join("loudness.v2.tsv");

        let fresh = dir.join("fresh.flac");
        std::fs::write(&fresh, b"fresh audio bytes").unwrap();
        record_loudness_to(&legacy, &fresh, &tl(-7.0)).unwrap();
        // Append a corrupt, unparseable line.
        let mut body = std::fs::read_to_string(&legacy).unwrap();
        body.push_str("\nthis-is-not-a-valid-loudness-line");
        std::fs::write(&legacy, &body).unwrap();

        let live = vec![(fresh, 0xB2u64)];
        migrate_legacy_loudness_between(&legacy, &v2, &live).unwrap();

        // The fresh line converted; the corrupt line survives in the backup.
        assert_eq!(load_loudness_v2_from(&v2), vec![(0xB2u64, tl(-7.0))]);
        let remaining = std::fs::read_to_string(&legacy).unwrap();
        assert!(
            remaining.contains("this-is-not-a-valid-loudness-line"),
            "an unparseable line is never silently dropped: {remaining:?}"
        );
        assert!(
            !remaining.contains("fresh.flac"),
            "the converted line is dropped"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_loudness_v2_preserves_an_unparseable_existing_line() {
        // An append never touches the existing lines, so a corrupt one is kept verbatim (and
        // simply skipped on load), not silently dropped.
        let dir =
            std::env::temp_dir().join(format!("soul_rune_loud_v2keep_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let v2 = dir.join("loudness.v2.tsv");
        std::fs::write(
            &v2,
            "garbage-not-a-v2-line\n0000000000000005\t-5\t1\t-1\t2\t3",
        )
        .unwrap();

        record_loudness_v2_to(&v2, 0xC3, &tl(-2.0)).unwrap();
        let body = std::fs::read_to_string(&v2).unwrap();
        assert!(
            body.contains("garbage-not-a-v2-line"),
            "a corrupt existing line is preserved on upsert: {body:?}"
        );
        assert_eq!(
            load_loudness_v2_from(&v2).len(),
            2,
            "both the pre-existing key and the new one load"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_loudness_v2_skips_a_malformed_line() {
        // A malformed v2 line is tolerated on load (skipped), and the rest load.
        let dir = std::env::temp_dir().join(format!("soul_rune_loud_v2mal_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let v2 = dir.join("loudness.v2.tsv");
        std::fs::write(
            &v2,
            "not-hex\t-1\t2\t3\t4\t5\n000000000000000a\t-6\t2\t-1\t3\t4\nshort\tline",
        )
        .unwrap();
        assert_eq!(
            load_loudness_v2_from(&v2),
            vec![(
                0xA,
                TrackLoudness {
                    integrated_lufs: -6.0,
                    lra: 2.0,
                    true_peak_dbtp: -1.0,
                    plr: 3.0,
                    dr: 4.0,
                }
            )],
            "only the well-formed line loads; malformed lines are skipped"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_loudness_v2_appends_and_load_keeps_the_newest() {
        // The write is an append (O(1) on the audio thread), NOT a whole-file rewrite: a
        // re-record of the same key adds a second line, and the load dedups to the newest.
        let dir = std::env::temp_dir().join(format!("soul_rune_loud_v2app_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let v2 = dir.join("loudness.v2.tsv");
        let key = 0xABCDu64;

        record_loudness_v2_to(&v2, key, &tl(-9.0)).unwrap();
        record_loudness_v2_to(&v2, key, &tl(-4.0)).unwrap(); // re-record: a second line
        let body = std::fs::read_to_string(&v2).unwrap();
        assert_eq!(
            body.lines().filter(|l| !l.is_empty()).count(),
            2,
            "the second record APPENDS rather than rewriting: {body:?}"
        );
        let loaded = load_loudness_v2_from(&v2);
        assert_eq!(loaded.len(), 1, "load dedups the appended key");
        assert_eq!(loaded[0].1, tl(-4.0), "the newest (last) record wins");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_loudness_v2_separates_from_a_legacy_line_with_no_trailing_newline() {
        // The old upsert left the file with NO trailing newline; an append must not glue the
        // new line onto that last one.
        let dir = std::env::temp_dir().join(format!("soul_rune_loud_v2leg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let v2 = dir.join("loudness.v2.tsv");
        std::fs::write(&v2, "0000000000000005\t-5\t1\t-1\t2\t3").unwrap(); // no trailing '\n'

        record_loudness_v2_to(&v2, 0xC3, &tl(-2.0)).unwrap();
        let mut loaded = load_loudness_v2_from(&v2);
        loaded.sort_by_key(|(k, _)| *k);
        assert_eq!(
            loaded.len(),
            2,
            "both the legacy line and the appended one parse (not merged into one)"
        );
        assert_eq!(loaded[1], (0xC3, tl(-2.0)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- per-root durable scan state (warm startup) ---

    /// A unique throwaway dir for a test, removed when the guard drops. This repo
    /// avoids the `tempfile` crate off Linux (see `organize_job.rs`), so the scan
    /// tests roll their own: `.path()` mirrors `tempfile::TempDir` so the test
    /// bodies read the same.
    struct TmpDir(PathBuf);
    impl TmpDir {
        fn new() -> Self {
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "soul-scan-{}-{}",
                std::process::id(),
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A non-ephemeral [`ScanCache`] with a real `source_uid`, so it carries an
    /// identity that round-trips through `Identity::encode`/`decode`.
    fn fixture_scan_cache_with_uids() -> ScanCache {
        ScanCache::with_source_uid(0xdead_beef_0000_0001)
    }

    /// The single `*.identity` file under a test config root's `scan/` dir.
    fn only_identity_file(config_root: &Path) -> PathBuf {
        let scan = config_root.join("soul-audio-player/scan");
        std::fs::read_dir(&scan)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.extension().and_then(|x| x.to_str()) == Some("identity"))
            .expect("an .identity file was written")
    }

    #[test]
    fn durable_write_replaces_atomically_and_round_trips() {
        let dir = TmpDir::new();
        let f = dir.path().join("x.identity");
        durable_write(&f, b"v1").unwrap();
        durable_write(&f, b"v2").unwrap(); // overwrite
        assert_eq!(std::fs::read(&f).unwrap(), b"v2");
        assert!(
            !dir.path().join("x.identity.tmp").exists(),
            "temp cleaned up"
        );
    }

    #[test]
    fn durable_write_propagates_a_barrier_failure() {
        // The post-rename durability barrier's error must FAIL the write (never be
        // swallowed): that is what makes persist_identity fail so the host holds the
        // bake rather than publish uids whose identity may not survive a crash.
        let dir = TmpDir::new();
        let f = dir.path().join("x.identity");
        let err =
            durable_write_barriered(&f, b"v1", |_| Err(std::io::Error::other("barrier failed")))
                .unwrap_err();
        assert_eq!(err.to_string(), "barrier failed");
    }

    #[test]
    fn concurrent_upserts_of_different_roots_do_not_lose_updates() {
        // Two rescans updating roots.toml at once must not lost-update: without a
        // lock across the read-modify-write, one thread's entries are clobbered.
        let cfg = TmpDir::new();
        let st = std::sync::Arc::new(FileScanState::at(cfg.path()));
        let spawn = |st: std::sync::Arc<FileScanState>, tag: char| {
            std::thread::spawn(move || {
                for i in 0..100u64 {
                    st.upsert_root(
                        &PathBuf::from(format!("E:/{tag}/{i}")),
                        &format!("{tag}{i:04x}"),
                        i,
                    );
                }
            })
        };
        let a = spawn(std::sync::Arc::clone(&st), 'a');
        let b = spawn(std::sync::Arc::clone(&st), 'b');
        a.join().unwrap();
        b.join().unwrap();
        assert_eq!(
            read_roots(&st.roots_toml()).len(),
            200,
            "no roots.toml entry lost to a concurrent read-modify-write"
        );
    }

    #[test]
    fn identity_and_metadata_persist_and_reload_per_root() {
        let cfg = TmpDir::new();
        let root = Path::new("E:/lib/a");
        let cache = fixture_scan_cache_with_uids();
        let st = FileScanState::at(cfg.path());
        let (identity, metadata) = cache.into_parts();
        st.persist_identity(root, &identity).unwrap();
        st.persist_metadata(root, &metadata);
        let loaded = load_scan_state_at(cfg.path());
        assert_eq!(loaded[root].identity(), &identity);
    }

    #[test]
    fn metadata_version_mismatch_keeps_the_identity() {
        // The two independent version checks: `IDENTITY_VERSION` (owned by
        // `Identity::decode`) and `SCAN_CACHE_VERSION` (the metadata side file). A
        // metadata written with a different `SCAN_CACHE_VERSION` is discarded (a
        // re-read) WITHOUT disturbing the identity half.
        assert_eq!(
            soul_player_host::IDENTITY_VERSION,
            1,
            "core v9 identity version"
        );
        let cfg = TmpDir::new();
        let root = Path::new("E:/lib/a");
        let (identity, _) = fixture_scan_cache_with_uids().into_parts();
        let st = FileScanState::at(cfg.path());
        st.persist_identity(root, &identity).unwrap();
        // Overwrite the metadata side file with a mismatched version.
        let key = root_key(root);
        let meta_file = cfg
            .path()
            .join(format!("soul-audio-player/scan/{key}.metadata"));
        let stale = PersistedMetadata {
            version: SCAN_CACHE_VERSION.wrapping_add(1),
            metadata: Metadata::default(),
        };
        std::fs::write(&meta_file, postcard::to_allocvec(&stale).unwrap()).unwrap();
        let loaded = load_scan_state_at(cfg.path());
        assert_eq!(loaded[root].identity(), &identity, "identity intact");
        assert!(
            loaded[root].metadata().is_empty(),
            "mismatched metadata is discarded (default), not reused"
        );
    }

    #[test]
    fn a_corrupt_identity_is_renamed_and_treated_as_gone() {
        let cfg = TmpDir::new();
        let root = Path::new("E:/lib/a");
        let (identity, _) = fixture_scan_cache_with_uids().into_parts();
        let st = FileScanState::at(cfg.path());
        st.persist_identity(root, &identity).unwrap();
        // Garbage the identity bytes on disk.
        let id_file = only_identity_file(cfg.path());
        std::fs::write(&id_file, b"not an identity").unwrap();
        let loaded = load_scan_state_at(cfg.path());
        assert!(
            !loaded.contains_key(root),
            "a corrupt identity is treated as gone, never patched from other state"
        );
        assert!(!id_file.exists(), "the corrupt file was renamed aside");
        let scan = cfg.path().join("soul-audio-player/scan");
        let has_quarantine = std::fs::read_dir(&scan)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().contains(".corrupt-"));
        assert!(has_quarantine, "a .corrupt-<ts> quarantine file exists");
    }

    #[test]
    fn a_pre_v9_single_blob_scan_cache_is_backed_up_and_discarded() {
        assert_eq!(SCAN_CACHE_VERSION, 13, "core scan-cache metadata version");
        let cfg = TmpDir::new();
        std::fs::create_dir_all(cfg.path().join("soul-audio-player")).unwrap();
        std::fs::write(
            cfg.path().join("soul-audio-player/scan_caches.bin"),
            b"any-old-blob",
        )
        .unwrap();
        let loaded = load_scan_state_at(cfg.path());
        assert!(
            loaded.is_empty(),
            "no identity-bearing data pre-v9, so cold scan"
        );
        assert!(
            cfg.path()
                .join("soul-audio-player/scan_caches.v4.bak")
                .exists(),
            "blob renamed, not decoded"
        );
        assert!(
            !cfg.path()
                .join("soul-audio-player/scan_caches.bin")
                .exists(),
            "the original blob is gone (renamed aside)"
        );
    }

    #[test]
    fn retired_identity_is_restored_when_the_same_root_is_re_added() {
        let cfg = TmpDir::new();
        let root = Path::new("E:/lib/a");
        let (identity, _) = fixture_scan_cache_with_uids().into_parts();
        let st = FileScanState::at(cfg.path());
        st.persist_identity(root, &identity).unwrap();
        st.retire(root);
        assert!(
            !load_scan_state_at(cfg.path()).contains_key(root),
            "a retired root is not loaded"
        );
        let restored = st
            .load_prior(root)
            .expect("re-adding the root restores its retired identity");
        assert_eq!(
            restored.identity(),
            &identity,
            "the same uids after restore"
        );
        assert_eq!(
            load_scan_state_at(cfg.path())[root].identity(),
            &identity,
            "and a plain load finds it again"
        );
    }

    #[test]
    fn second_launch_with_no_changes_writes_no_identity_bytes() {
        // This exercises the IN-PROCESS skip only (the same `FileScanState`): the
        // skip hash is kept in memory, so a genuinely new process re-persists once.
        let cfg = TmpDir::new();
        let root = Path::new("E:/lib/a");
        let (identity, _) = fixture_scan_cache_with_uids().into_parts();
        let st = FileScanState::at(cfg.path());
        st.persist_identity(root, &identity).unwrap();
        // Tamper the identity file: a skip-if-unchanged persist must NOT rewrite it.
        let id_file = only_identity_file(cfg.path());
        std::fs::write(&id_file, b"TAMPER").unwrap();
        st.persist_identity(root, &identity).unwrap();
        assert_eq!(
            std::fs::read(&id_file).unwrap(),
            b"TAMPER",
            "an unchanged identity is not rewritten"
        );
    }

    #[test]
    fn missing_scan_state_is_empty() {
        let cfg = TmpDir::new();
        assert!(
            load_scan_state_at(cfg.path()).is_empty(),
            "no scan dir loads as an empty (cold) state"
        );
    }

    #[test]
    fn indexing_mode_persists() {
        let _g = use_test_config_dir();
        assert_eq!(load_indexing_mode(), "auto", "defaults to auto");
        save_indexing_mode("gentle");
        assert_eq!(load_indexing_mode(), "gentle");
        save_indexing_mode("max");
        assert_eq!(load_indexing_mode(), "max");
    }

    #[test]
    fn warm_start_library_index_round_trips() {
        let _g = use_test_config_dir();
        let root = PathBuf::from("/music/lib");
        let bytes = vec![9u8, 8, 7, 6, 5, 4, 3, 2, 1];
        // Nothing cached before the first persist.
        assert!(load_library_index(std::slice::from_ref(&root)).is_empty());
        persist_library_index(&[(root.clone(), bytes.clone())]);
        let loaded = load_library_index(std::slice::from_ref(&root));
        assert_eq!(
            loaded,
            vec![(root, bytes)],
            "a persisted root's baked index bytes round-trip"
        );
        // A root with no cache is simply absent, never an error.
        assert!(load_library_index(&[PathBuf::from("/music/other")]).is_empty());
    }

    #[test]
    fn window_geometry_persists_through_the_config_file() {
        let _g = use_test_config_dir();
        // A normal window persists its exact rect.
        save_window_geometry((120, 90), (1200, 760), false, false);
        assert_eq!(
            load_window_geometry(),
            Some(WindowGeometry {
                x: 120,
                y: 90,
                w: 1200,
                h: 760,
                maximized: false
            })
        );
        // Quitting maximized keeps the stored normal rect, only flipping the flag.
        save_window_geometry((0, 0), (3840, 2160), true, false);
        assert_eq!(
            load_window_geometry(),
            Some(WindowGeometry {
                x: 120,
                y: 90,
                w: 1200,
                h: 760,
                maximized: true
            })
        );
        // A minimized window must not overwrite the saved rect.
        save_window_geometry((7, 7), (50, 50), false, true);
        assert_eq!(
            load_window_geometry(),
            Some(WindowGeometry {
                x: 120,
                y: 90,
                w: 1200,
                h: 760,
                maximized: true
            })
        );
    }

    #[test]
    fn restore_window_geometry_returns_the_saved_rect() {
        let _g = use_test_config_dir();
        save_window_geometry((42, 24), (900, 600), false, false);
        // In a test build `displays()` is empty, so the clamp is a pass-through and
        // restore returns exactly what was saved (the clamp itself is covered by the
        // `clamp_*` cases above). This exercises the load → clamp restore wiring.
        assert_eq!(
            restore_window_geometry(),
            Some(WindowGeometry {
                x: 42,
                y: 24,
                w: 900,
                h: 600,
                maximized: false
            })
        );
    }
}
