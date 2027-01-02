//! Desktop entry point: the `soul-audio-player` binary. The app itself is the library
//! (`soul_player_rune::run`); this file holds only what belongs to the desktop binary.
#![forbid(unsafe_code)]
// Release builds are a Windows GUI-subsystem binary: double-clicking the exe (or
// launching it from a Start-menu / taskbar shortcut) must not flash a console window.
// Debug builds keep the default console subsystem so a dev run still prints to the
// terminal with no ceremony. A terminal invocation of the release exe still gets its
// output via `soul_window_icon::attach_parent_console()` at the top of `run`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Heap-profiler allocator, compiled in ONLY under `--features dhat-heap`. It writes
// `dhat-heap.json` on a clean quit via the library's `on_quit` hook; `SOUL_DHAT_SECS`
// auto-quits for a headless capture. Safe: `dhat::Alloc` is a safe type, so the crate
// stays unsafe-free. Here and not in the library, so no other entry inherits it. See
// docs/perf.md "Memory (RAM) profiling".
#[cfg(feature = "dhat-heap")]
#[global_allocator]
static DHAT_ALLOC: dhat::Alloc = dhat::Alloc;

fn main() -> anyhow::Result<()> {
    // Before anything reads a base dir: the desktop paths, over `dirs`.
    soul_player_host::app_dirs::install(soul_player_host::app_dirs::AppDirs::desktop())?;
    soul_player_rune::run()
}

#[cfg(test)]
#[test]
fn desktop_bin_name_matches_the_library_constant() {
    assert_eq!(soul_player_rune::DESKTOP_BIN_NAME, env!("CARGO_BIN_NAME"));
}
