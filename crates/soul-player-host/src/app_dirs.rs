//! The app's base directories (config, cache, logs, home) behind one port.
//!
//! Every place the UI head and the host need a per-user directory reads it from
//! [`get()`] instead of calling `dirs` itself, so a platform with a sandbox (Android,
//! iOS) only has to hand its two roots to [`AppDirs::sandbox`] at startup.
//!
//! Two adapters:
//!
//! 1. [`AppDirs::desktop()`]: the paths the desktop app has always used, over `dirs`.
//!    They must never drift: a moved path looks to the user like lost settings, an empty
//!    library cache or missing logs. The test below rebuilds each one the old way.
//! 2. [`AppDirs::sandbox`]: config and logs under the app's private files dir, the
//!    cache under its cache dir, no home.
//!
//! Install order: the entry point calls [`install`] before anything reads [`get()`].
//! A read before that freezes the fallback, which is [`AppDirs::desktop()`]: safe on
//! desktop, wrong on a phone (`dirs` and `std::env::temp_dir()` give wrong or
//! unwritable paths on Android). A mobile entry must install its sandbox dirs first
//! thing, and the off-desktop build must make the fallback empty instead of `dirs`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The app's folder name under the OS config, cache and data dirs.
const APP_DIR: &str = "soul-audio-player";

/// App-scoped base directories. Each is `None` when the platform has no such dir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDirs {
    /// Settings, history, playlists, covers, scan state.
    pub config: Option<PathBuf>,
    /// Reclaimable caches (thumbs, now-playing covers, remote tracks).
    pub cache: Option<PathBuf>,
    /// Log files.
    pub logs: Option<PathBuf>,
    /// The user's home, only to redact it from bug reports.
    pub home: Option<PathBuf>,
}

impl AppDirs {
    /// The desktop paths, exactly as the app has always used them:
    ///
    /// 1. config: `<os-config>/soul-audio-player`.
    /// 2. cache: `<os-cache>/soul-audio-player`.
    /// 3. logs: `%LOCALAPPDATA%\soul-audio-player\logs` (Windows, Local not Roaming),
    ///    `~/Library/Logs/Soul Audio Player` (macOS), and
    ///    `$XDG_STATE_HOME/soul-audio-player/logs` (Linux, falling back to the local data
    ///    dir when there is no state dir).
    /// 4. home: the user's home dir.
    #[must_use]
    pub fn desktop() -> Self {
        Self {
            config: dirs::config_dir().map(|d| d.join(APP_DIR)),
            cache: dirs::cache_dir().map(|d| d.join(APP_DIR)),
            logs: desktop_log_dir(),
            home: dirs::home_dir(),
        }
    }

    /// The dirs of a sandboxed app, from the two roots the platform gives at startup
    /// (Android `getFilesDir()` / `getCacheDir()`, iOS Application Support / Caches):
    /// config = `files/config`, logs = `files/logs`, cache = `cache`, no home.
    #[must_use]
    pub fn sandbox(files_dir: &Path, cache_dir: &Path) -> Self {
        Self {
            config: Some(files_dir.join("config")),
            cache: Some(cache_dir.to_path_buf()),
            logs: Some(files_dir.join("logs")),
            home: None,
        }
    }

    /// The cache dir, or `<temp>/soul-audio-player` when there is none (headless CI,
    /// a platform `dirs` does not know), for caches that must live somewhere.
    #[must_use]
    pub fn cache_or_temp(&self) -> PathBuf {
        self.cache
            .clone()
            .unwrap_or_else(|| std::env::temp_dir().join(APP_DIR))
    }
}

/// The per-OS log dir (see [`AppDirs::desktop`]). `None` only if the base dir can't be
/// resolved (a very unusual environment).
fn desktop_log_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        Some(
            dirs::home_dir()?
                .join("Library")
                .join("Logs")
                .join("Soul Audio Player"),
        )
    }
    #[cfg(target_os = "linux")]
    {
        let base = dirs::state_dir().or_else(dirs::data_local_dir)?;
        Some(base.join(APP_DIR).join("logs"))
    }
    // Windows (and anything else): the Local, non-roaming app-data dir.
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Some(dirs::data_local_dir()?.join(APP_DIR).join("logs"))
    }
}

/// Why [`install`] refused: dirs were already installed (or already read).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlreadyInstalled;

impl std::fmt::Display for AlreadyInstalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("app dirs were already installed or read; install them before first use")
    }
}

impl std::error::Error for AlreadyInstalled {}

static DIRS: OnceLock<AppDirs> = OnceLock::new();

/// Set the process-wide dirs. Only the first call (before any [`get()`]) wins; a later
/// call returns [`AlreadyInstalled`] and keeps the first value.
///
/// # Errors
///
/// [`AlreadyInstalled`] when dirs were already installed or already read.
pub fn install(dirs: AppDirs) -> Result<(), AlreadyInstalled> {
    install_into(&DIRS, dirs)
}

/// The process-wide dirs: the installed ones, or [`AppDirs::desktop()`] if nothing was
/// installed (see the module doc for why a mobile entry must install first).
pub fn get() -> &'static AppDirs {
    DIRS.get_or_init(AppDirs::desktop)
}

fn install_into(cell: &OnceLock<AppDirs>, dirs: AppDirs) -> Result<(), AlreadyInstalled> {
    cell.set(dirs).map_err(|_| AlreadyInstalled)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The old expressions, rebuilt from `dirs` the way each call site wrote them.
    fn old_log_dir() -> Option<PathBuf> {
        if cfg!(target_os = "macos") {
            let home = dirs::home_dir()?;
            Some(home.join("Library").join("Logs").join("Soul Audio Player"))
        } else if cfg!(target_os = "linux") {
            let base = dirs::state_dir().or_else(dirs::data_local_dir)?;
            Some(base.join("soul-audio-player").join("logs"))
        } else {
            let base = dirs::data_local_dir()?;
            Some(base.join("soul-audio-player").join("logs"))
        }
    }

    #[test]
    fn desktop_dirs_are_exactly_the_paths_the_app_always_used() {
        let d = AppDirs::desktop();
        let config = dirs::config_dir().map(|c| c.join("soul-audio-player"));
        assert_eq!(d.config, config, "config dir moved");
        assert_eq!(d.logs, old_log_dir(), "log dir moved");
        assert_eq!(d.home, dirs::home_dir(), "home moved");
        // now-playing covers: `<cache>/soul-audio-player/now-playing`, None without a cache.
        assert_eq!(
            d.cache.as_ref().map(|c| c.join("now-playing")),
            dirs::cache_dir().map(|c| c.join("soul-audio-player").join("now-playing")),
            "now-playing dir moved"
        );
        // thumbs and remote cache: `(<cache> or <temp>)/soul-audio-player/...`.
        let old_cache_or_temp = dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("soul-audio-player");
        assert_eq!(
            d.cache_or_temp().join("thumbs"),
            old_cache_or_temp.join("thumbs")
        );
        assert_eq!(
            d.cache_or_temp().join("remote-cache"),
            old_cache_or_temp.join("remote-cache")
        );
    }

    #[test]
    fn desktop_log_dir_uses_the_per_os_location() {
        let logs = AppDirs::desktop().logs.map(|p| p.display().to_string());
        let Some(logs) = logs else { return };
        if cfg!(target_os = "macos") {
            assert!(logs.ends_with("Library/Logs/Soul Audio Player"), "{logs}");
        } else {
            let tail = Path::new("soul-audio-player").join("logs");
            assert!(logs.ends_with(&tail.display().to_string()), "{logs}");
        }
    }

    #[test]
    fn sandbox_puts_config_and_logs_under_files_and_cache_under_cache() {
        let (files, cache) = (Path::new("/data/app/files"), Path::new("/data/app/cache"));
        let d = AppDirs::sandbox(files, cache);
        assert_eq!(d.config, Some(files.join("config")));
        assert_eq!(d.logs, Some(files.join("logs")));
        assert_eq!(d.cache, Some(cache.to_path_buf()));
        assert_eq!(d.home, None);
        assert_eq!(d.cache_or_temp(), cache);
    }

    #[test]
    fn cache_or_temp_falls_back_to_the_temp_dir_without_a_cache() {
        let d = AppDirs {
            config: None,
            cache: None,
            logs: None,
            home: None,
        };
        assert_eq!(
            d.cache_or_temp(),
            std::env::temp_dir().join("soul-audio-player")
        );
    }

    #[test]
    fn a_second_install_is_refused_and_keeps_the_first_value() {
        let cell = OnceLock::new();
        let first = AppDirs::sandbox(Path::new("/a/files"), Path::new("/a/cache"));
        let second = AppDirs::sandbox(Path::new("/b/files"), Path::new("/b/cache"));
        assert_eq!(install_into(&cell, first.clone()), Ok(()));
        assert_eq!(install_into(&cell, second), Err(AlreadyInstalled));
        assert_eq!(cell.get(), Some(&first));
    }
}
