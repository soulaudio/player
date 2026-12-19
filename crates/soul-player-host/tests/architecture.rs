//! Architecture boundary test for ADR 0020: the dev-only hardware device manager
//! runs every firmware operation IN-PROCESS over a pure-Rust USB stack, so the
//! end user never installs an external toolchain (probe-rs, dfu-util,
//! STM32CubeProgrammer, cargo). Two guards:
//!
//!   1. `hardware_slice_runs_no_external_process`: the `src/hardware/**` slice
//!      invokes no external process (`std::process::Command`), so it can never
//!      shell out to a flasher. A source-walking textual guard, like the sibling
//!      arch tests in `app/src/arch_tests.rs`; a genuine exception carries a
//!      `// arch-allow:` marker.
//!   2. `flasher_depends_on_no_external_toolchain`: the crate's resolved
//!      dependency closure (via `cargo metadata`) contains none of the libusb or
//!      toolchain-wrapper crates. The sanctioned USB stack is `nusb` (pure Rust)
//!      plus `dfu-core` / `dfu-nusb`. Like the ADR 0002 / 0017 tests it skips
//!      (rather than failing spuriously) when cargo cannot run offline; CI always
//!      has the graph.
//!
//! Both name `ADR 0020` in their failure messages (see docs/adr).

use std::path::{Path, PathBuf};
use std::process::Command;

/// External-process tokens the hardware slice must not contain: a `Command`
/// invocation is how a flasher would be shelled out to.
const FORBIDDEN_PROCESS: &[&str] = &["std::process::Command", "process::Command", "Command::new"];

/// The first forbidden process token in `code` (a source line with any trailing
/// `//` comment already stripped), or `None`. Exposed so a unit test can pin it.
fn offending_process(code: &str) -> Option<&'static str> {
    FORBIDDEN_PROCESS.iter().copied().find(|t| code.contains(t))
}

/// Every `.rs` file under `dir`, recursively, as (path, contents).
fn rust_sources(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs")
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            out.push((path, text));
        }
    }
}

/// Guard (#37): the crate is `deny(unsafe_code)`, and the one approved exception is the
/// Win32 raw-volume format in `device_format/raw_volume.rs`. Any `unsafe` block / fn /
/// impl in any OTHER source file is a regression of that isolation. A textual walk like
/// the process guard above; comments are stripped so prose about "unsafe" never trips it.
#[test]
fn unsafe_is_isolated_to_raw_volume() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_sources(&src, &mut files);
    let mut offenders = Vec::new();
    for (path, text) in &files {
        if path.ends_with("device_format/raw_volume.rs") {
            continue; // the one sanctioned unsafe module
        }
        for (i, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            if code.contains("unsafe {")
                || code.contains("unsafe fn")
                || code.contains("unsafe impl")
            {
                offenders.push(format!("{}:{}", path.display(), i + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "unsafe outside device_format::raw_volume (the crate is deny(unsafe_code); #37 \
         isolation): {offenders:?}"
    );
}

/// Every text-ish tracked file (source, scripts, CI, docs) under `dir`, recursively,
/// skipping build/VCS output dirs. Used by the naming gate below.
fn text_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if path.is_dir() {
            if matches!(
                name,
                "target" | ".git" | "node_modules" | "dist" | "build" | ".next" | "out"
            ) {
                continue;
            }
            text_sources(&path, out);
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("rs" | "sh" | "ps1" | "py" | "yml" | "yaml" | "mjs" | "js" | "ts" | "toml" | "md")
        ) {
            out.push(path);
        }
    }
}

/// Naming convention: the product is "Soul Audio Player", so env vars and
/// identifiers use the full `SOUL_AUDIO_PLAYER_*`, never the abbreviated form that
/// drifted in early. This gate fails the build if the short form reappears anywhere
/// in tracked source, scripts, CI, packaging, or docs. The banned token is built at
/// runtime so this test file does not itself contain the literal.
#[test]
fn env_vars_use_the_full_soul_audio_player_name() {
    let banned = format!("SOUL_{}", "PLAYER");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("repo root resolves from crates/soul-player-host");
    let mut files = Vec::new();
    text_sources(&root, &mut files);

    let offenders: Vec<String> = files
        .iter()
        .filter(|f| std::fs::read_to_string(f).is_ok_and(|s| s.contains(&banned)))
        .map(|f| f.strip_prefix(&root).unwrap_or(f).display().to_string())
        .collect();

    assert!(
        offenders.is_empty(),
        "the abbreviated `{banned}` must not appear in tracked source / scripts / CI / \
         docs: use the full `SOUL_AUDIO_PLAYER` (product: Soul Audio Player). \
         Offending files:\n  {}",
        offenders.join("\n  ")
    );
}

#[test]
fn hardware_slice_runs_no_external_process() {
    let hardware = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("hardware");
    let mut files = Vec::new();
    rust_sources(&hardware, &mut files);

    let mut offenders = Vec::new();
    for (path, text) in &files {
        for (n, line) in text.lines().enumerate() {
            if line.contains("//") && line.contains("arch-allow:") {
                continue; // an audited, explained exception
            }
            let code = line.split("//").next().unwrap_or(line);
            if let Some(tok) = offending_process(code) {
                offenders.push(format!("  {}:{} -> {tok}", path.display(), n + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "[ADR 0020: docs/adr/0020-device-ops-use-in-process-pure-rust-usb.md] the hardware device \
         manager must run firmware operations in-process, never shelling out to an external flasher \
         (dfu-util / probe-rs / STM32CubeProgrammer); use the pure-Rust nusb/dfu stack or mark \
         `// arch-allow:` with a reason:\n{}",
        offenders.join("\n")
    );
}

/// Toolchain / libusb-linking crates that must never appear in the host's
/// dependency closure. The sanctioned USB stack is `nusb` plus `dfu-core` /
/// `dfu-nusb`, all pure Rust.
const FORBIDDEN_DEPS: &[&str] = &[
    "probe-rs",
    "rusb",
    "libusb1-sys",
    "libusb-sys",
    "dfu-libusb",
];

/// The workspace dependency graph via `cargo metadata`, or `None` when cargo
/// cannot run (the caller then skips rather than failing spuriously).
fn workspace_metadata() -> Option<serde_json::Value> {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()?;
    if !output.status.success() {
        eprintln!("architecture test skipped: `cargo metadata` unavailable");
        return None;
    }
    Some(serde_json::from_slice(&output.stdout).expect("cargo metadata emits valid JSON"))
}

#[test]
fn flasher_depends_on_no_external_toolchain() {
    let Some(meta) = workspace_metadata() else {
        return;
    };

    let offenders: Vec<String> = meta["packages"]
        .as_array()
        .expect("metadata has a packages array")
        .iter()
        .filter_map(|p| p["name"].as_str())
        .filter(|name| FORBIDDEN_DEPS.contains(name))
        .map(str::to_owned)
        .collect();

    assert!(
        offenders.is_empty(),
        "[ADR 0020: docs/adr/0020-device-ops-use-in-process-pure-rust-usb.md] the hardware device \
         manager pulled in a toolchain / libusb crate {offenders:?}; firmware operations must run \
         in-process over the pure-Rust USB stack (nusb + dfu-core / dfu-nusb), so the end user \
         installs no external toolchain. Remove the offending dependency."
    );
}

/// The process matcher flags a `Command` use, not an unrelated identifier.
#[test]
fn the_process_scan_flags_command_use() {
    assert!(offending_process(r#"let o = std::process::Command::new("dfu-util");"#).is_some());
    assert!(offending_process("use std::process::Command;").is_some());
    assert!(offending_process("let child = Command::new(bin).spawn()?;").is_some());
    assert!(offending_process("let n = devices.len();").is_none());
    assert!(offending_process("fn command_name() -> &'static str { \"flash\" }").is_none());
}
