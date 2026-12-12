//! Build script: embed the Windows application icon AND VERSIONINFO into the exe.
//!
//! cargo-packager only skins the installer and the Start-menu shortcut; the
//! exe's OWN icon, the one Explorer, Start-menu search and the taskbar launcher
//! show, comes from a resource embedded at build time. Without this the Windows
//! build shows the generic executable icon everywhere except the running window
//! (whose icon soul-window-icon sets at runtime via WM_SETICON).
//!
//! The same resource carries the VERSIONINFO strings. Task Manager's process
//! name (and the exe Properties -> Details dialog) read `FileDescription`; left
//! unset, winresource defaults it to the CRATE name ("soul-player-rune"), and an
//! exe with no version resource at all falls back to the bare filename. Either
//! way the user sees the wrong name, so we set the product name explicitly. This
//! applies to plain `cargo build` dev binaries as well as packaged builds
//! (cargo-packager wraps the already-stamped exe; it embeds nothing itself).
fn main() {
    // Gate on the TARGET, not the host: a build script's own `cfg!(windows)`
    // reflects the host. We embed the Windows resource only when the TARGET is
    // Windows (so a cross-build from Linux/macOS does not try to run rc.exe).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        // icons/icon.ico is the same multi-size icon cargo-packager ships; set it
        // as the executable's application icon (index 0, what the shell displays).
        res.set_icon("icons/icon.ico");
        // User-facing product name, not the crate name. `FileDescription` is what
        // Task Manager shows as the process name. FileVersion/ProductVersion keep
        // winresource's default (CARGO_PKG_VERSION), so they track the crate bump.
        res.set("FileDescription", "Soul Audio Player");
        res.set("ProductName", "Soul Audio Player");
        res.set("CompanyName", "datadir s.r.o.");
        res.set(
            "LegalCopyright",
            "Copyright (c) datadir s.r.o. Licensed under Apache-2.0.",
        );
        res.set("OriginalFilename", "soul-audio-player.exe");
        res.compile()
            .expect("embed the Windows application icon + VERSIONINFO");
    }
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
}
