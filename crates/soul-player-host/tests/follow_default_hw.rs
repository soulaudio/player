//! Real-hardware probes for the follow-default premise, on every desktop OS.
//!
//! The follow-default feature (plug in headphones -> playback moves to them) rests on one
//! real-world assumption that the deterministic driver/actor tests necessarily mock:
//! `soul_audio_desktop::default_output_device_name()` and what it reports across a
//! **runtime** system-default change **within one process** (it is what the pump polls on
//! a cadence). These probes assert the real behaviour per platform on real hardware.
//!
//! Each test is `#[ignore]` and self-skipping: it is a no-op skip (never a failure) unless
//! its platform plus the switching tool and 2+ output devices are present, so none of them
//! ever fail CI. Each one records the current default, switches to another device, reads
//! `default_output_device_name()` before/after, and ALWAYS restores the original default
//! before asserting, so a failure never leaves the system default changed.
//!
//! The premise differs by platform, so the assertion does too:
//! * **Windows (WASAPI)** and **macOS (CoreAudio)**: `cpal::default_output_device()`
//!   re-queries the live default on every call, so the reported *name* changes across a
//!   runtime switch -> `assert_ne!(before, after)`. Tooling: `AudioDeviceCmdlets` /
//!   `SwitchAudioSource` (`brew install switchaudio-osx`).
//! * **Linux (ALSA + PulseAudio/PipeWire)**: the default sink moves *below* cpal's fixed
//!   `"default"` device, so playback follows the switch without cpal's reported name
//!   changing. The probe therefore asserts the real Linux guarantee -- a default-sink
//!   switch never leaves the app without a resolvable output -- and prints the before/after
//!   name for inspection rather than asserting it changed. Tooling: `pactl`.
//!
//! Run locally with (on the matching OS):
//! ```text
//! cargo test -p soul-player-host --test follow_default_hw -- --ignored --nocapture
//! ```
//!
//! Verification status: the Windows probe has been run on real hardware (EVO8 -> DELL
//! switch reflected). The macOS and Linux probes were authored on a Windows machine and
//! have not yet been exercised on their own hardware; they compile and self-skip here.

use std::time::Duration;

/// Run a program with args, returning trimmed stdout (empty string on any failure).
fn run(program: &str, args: &[&str]) -> String {
    std::process::Command::new(program)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

// --------------------------------------------------------------------------------------
// Windows (WASAPI) -- AudioDeviceCmdlets
// --------------------------------------------------------------------------------------

/// Run a PowerShell one-liner, returning trimmed stdout (empty string on any failure).
fn ps(cmd: &str) -> String {
    run(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", cmd],
    )
}

/// The stable device IDs of every active Playback endpoint, via AudioDeviceCmdlets.
fn win_playback_device_ids() -> Vec<String> {
    ps("try { (Get-AudioDevice -List | Where-Object { $_.Type -eq 'Playback' }).ID } catch { '' }")
        .lines()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn win_current_default_id() -> String {
    ps(
        "try { (Get-AudioDevice -List | Where-Object { $_.Type -eq 'Playback' -and $_.Default }).ID } catch { '' }",
    )
}

fn win_set_default(id: &str) {
    let _ = ps(&format!(
        "try {{ Set-AudioDevice -ID '{id}' | Out-Null }} catch {{}}"
    ));
}

#[test]
#[ignore = "real hardware (Windows): needs 2+ output devices + AudioDeviceCmdlets; switches the Windows default"]
fn windows_default_output_name_reflects_a_runtime_switch() {
    if !cfg!(windows) {
        eprintln!("SKIP: not Windows");
        return;
    }
    let ids = win_playback_device_ids();
    if ids.len() < 2 {
        eprintln!(
            "SKIP: needs the AudioDeviceCmdlets module + 2+ active playback devices (found {}): {ids:?}",
            ids.len()
        );
        return;
    }
    let orig = win_current_default_id();
    assert!(
        !orig.is_empty(),
        "could not read the current default device id"
    );

    let before = soul_audio_desktop::default_output_device_name();
    eprintln!("before switch: default = {before:?}");

    // Switch the Windows default to the first device that is NOT the current default,
    // emulating a newly-plugged device becoming the default (what headphones do).
    let other = ids
        .iter()
        .find(|id| id.as_str() != orig)
        .expect("a second playback device id");
    win_set_default(other);
    std::thread::sleep(Duration::from_secs(2));
    let after = soul_audio_desktop::default_output_device_name();
    eprintln!("after switch:  default = {after:?}");

    // ALWAYS restore the user's original default before asserting, so a failure never
    // leaves the system default changed.
    win_set_default(&orig);

    assert_ne!(
        before, after,
        "default_output_device_name() must reflect a runtime default switch within one process \
         -- this is the premise the follow-default pump polls on; it stayed {before:?}"
    );
}

// --------------------------------------------------------------------------------------
// macOS (CoreAudio) -- SwitchAudioSource (brew install switchaudio-osx)
// --------------------------------------------------------------------------------------

/// The names of every output device, via SwitchAudioSource.
fn mac_output_devices() -> Vec<String> {
    run("SwitchAudioSource", &["-a", "-t", "output"])
        .lines()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn mac_current_default() -> String {
    run("SwitchAudioSource", &["-c", "-t", "output"])
}

fn mac_set_default(name: &str) {
    let _ = run("SwitchAudioSource", &["-s", name, "-t", "output"]);
}

#[test]
#[ignore = "real hardware (macOS): needs 2+ output devices + SwitchAudioSource (brew install switchaudio-osx); switches the macOS default"]
fn macos_default_output_name_reflects_a_runtime_switch() {
    if !cfg!(target_os = "macos") {
        eprintln!("SKIP: not macOS");
        return;
    }
    let devices = mac_output_devices();
    if devices.len() < 2 {
        eprintln!(
            "SKIP: needs SwitchAudioSource + 2+ output devices (found {}): {devices:?}",
            devices.len()
        );
        return;
    }
    let orig = mac_current_default();
    assert!(
        !orig.is_empty(),
        "could not read the current default output device"
    );

    let before = soul_audio_desktop::default_output_device_name();
    eprintln!("before switch: default = {before:?}");

    // Switch the macOS default output to the first device that is NOT the current default,
    // emulating a newly-plugged device becoming the default (what headphones do).
    let other = devices
        .iter()
        .find(|d| d.as_str() != orig)
        .expect("a second output device");
    mac_set_default(other);
    std::thread::sleep(Duration::from_secs(2));
    let after = soul_audio_desktop::default_output_device_name();
    eprintln!("after switch:  default = {after:?}");

    // ALWAYS restore the user's original default before asserting.
    mac_set_default(&orig);

    assert_ne!(
        before, after,
        "default_output_device_name() must reflect a runtime default switch within one process \
         (CoreAudio re-queries the default on each call) -- it stayed {before:?}"
    );
}

// --------------------------------------------------------------------------------------
// Linux (ALSA + PulseAudio/PipeWire) -- pactl
// --------------------------------------------------------------------------------------

/// The sink names reported by `pactl list short sinks` (tab-separated; name is field 2).
fn linux_sinks() -> Vec<String> {
    run("pactl", &["list", "short", "sinks"])
        .lines()
        .filter_map(|l| l.split('\t').nth(1).map(|s| s.trim().to_owned()))
        .filter(|s| !s.is_empty())
        .collect()
}

fn linux_default_sink() -> String {
    run("pactl", &["get-default-sink"])
}

fn linux_set_default_sink(name: &str) {
    let _ = run("pactl", &["set-default-sink", name]);
}

#[test]
#[ignore = "real hardware (Linux): needs 2+ sinks + pactl (PulseAudio/PipeWire); switches the default sink"]
fn linux_default_sink_switch_keeps_output_resolvable() {
    if !cfg!(target_os = "linux") {
        eprintln!("SKIP: not Linux");
        return;
    }
    let sinks = linux_sinks();
    if sinks.len() < 2 {
        eprintln!(
            "SKIP: needs pactl + 2+ sinks (found {}): {sinks:?}",
            sinks.len()
        );
        return;
    }
    let orig = linux_default_sink();
    assert!(!orig.is_empty(), "could not read the current default sink");

    let before = soul_audio_desktop::default_output_device_name();
    eprintln!("before switch: default = {before:?}");

    let other = sinks
        .iter()
        .find(|s| s.as_str() != orig)
        .expect("a second sink");
    linux_set_default_sink(other);
    std::thread::sleep(Duration::from_secs(2));
    let after = soul_audio_desktop::default_output_device_name();
    eprintln!("after switch:  default = {after:?}");
    eprintln!(
        "note: on Linux the name {}changing is expected -- PulseAudio/PipeWire move the \
         default sink below cpal's fixed \"default\" device, so playback follows the switch \
         without cpal's reported name changing.",
        if before == after { "NOT " } else { "" }
    );

    // ALWAYS restore the user's original default sink.
    linux_set_default_sink(&orig);

    // The real Linux guarantee: a default-sink switch never leaves the app without a
    // resolvable output device. We deliberately do NOT assert_ne! here (unlike Windows and
    // macOS) -- cpal keeps reporting the stable "default"/"pipewire" name while the OS
    // follows the switch underneath it.
    assert!(
        before.is_some() && after.is_some(),
        "the app must always resolve an output device across a default-sink switch; \
         before={before:?} after={after:?}"
    );
}
