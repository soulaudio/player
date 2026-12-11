//! Build the soul-audio-server admin UI (`crates/soul-audio-server/admin-ui`): the Vite
//! React app whose `dist/` is embedded into the server binary by `rust-embed`.
//! Kept out of `cargo build` (no `build.rs` invoking npm, so `cargo build` /
//! `cargo install` stay hermetic); run explicitly here and in CI.

use std::path::Path;
use std::process::Command;

const UI_DIR: &str = "crates/soul-audio-server/admin-ui";

/// Run `npm ci` then `npm run build` in the admin-ui directory.
pub fn build() -> Result<(), String> {
    if !Path::new(UI_DIR).join("package.json").exists() {
        return Err(format!(
            "{UI_DIR}/package.json not found; run from the repo root"
        ));
    }
    run("npm", &["ci"])?;
    run("npm", &["run", "build"])?;
    println!("build-admin-ui: OK ({UI_DIR}/dist)");
    Ok(())
}

fn run(program: &str, args: &[&str]) -> Result<(), String> {
    // npm is a shell script on Windows (npm.cmd); invoking it via cmd keeps one
    // code path. On Unix the plain program name resolves.
    let (prog, pre): (&str, &[&str]) = if cfg!(windows) {
        ("cmd", &["/C", program])
    } else {
        (program, &[])
    };
    let status = Command::new(prog)
        .args(pre)
        .args(args)
        .current_dir(UI_DIR)
        .status()
        .map_err(|e| format!("failed to spawn {program}: {e}"))?;
    if !status.success() {
        return Err(format!("{program} {} failed ({status})", args.join(" ")));
    }
    Ok(())
}
