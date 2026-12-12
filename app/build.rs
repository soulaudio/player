//! Build script: embed the Windows application icon into the executable.
//!
//! cargo-packager only skins the installer and the Start-menu shortcut; the
//! exe's OWN icon, the one Explorer, Start-menu search and the taskbar launcher
//! show, comes from a resource embedded at build time. Without this the Windows
//! build shows the generic executable icon everywhere except the running window
//! (whose icon soul-window-icon sets at runtime via WM_SETICON).
fn main() {
    // Gate on the TARGET, not the host: a build script's own `cfg!(windows)`
    // reflects the host. We embed the Windows resource only when the TARGET is
    // Windows (so a cross-build from Linux/macOS does not try to run rc.exe).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        // icons/icon.ico is the same multi-size icon cargo-packager ships; set it
        // as the executable's application icon (index 0, what the shell displays).
        res.set_icon("icons/icon.ico");
        res.compile()
            .expect("embed the Windows application icon (icons/icon.ico)");
    }
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
}
