//! Real-hardware probe for the follow-default premise.
//!
//! The follow-default feature (plug in headphones -> playback moves to them) rests on one
//! real-world assumption that the deterministic driver/actor tests necessarily mock:
//! `soul_audio_desktop::default_output_device_name()` must reflect a **runtime** system
//! default change **within one process** (it is what the pump polls on a cadence). This
//! probe asserts exactly that on real hardware.
//!
//! `#[ignore]` + self-skipping: it needs 2+ active playback endpoints and the
//! `AudioDeviceCmdlets` PowerShell module (`Install-Module AudioDeviceCmdlets -Scope
//! CurrentUser`). Windows only; it is a no-op skip without those, so it never fails CI.
//! It always restores the original default before asserting.
//!
//! Run locally with:
//! ```text
//! cargo test -p soul-player-host --test follow_default_hw -- --ignored --nocapture
//! ```
#![cfg(windows)]

use std::time::Duration;

/// Run a PowerShell one-liner, returning trimmed stdout (empty string on any failure).
fn ps(cmd: &str) -> String {
    std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", cmd])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

/// The stable device IDs of every active Playback endpoint, via AudioDeviceCmdlets.
fn playback_device_ids() -> Vec<String> {
    ps("try { (Get-AudioDevice -List | Where-Object { $_.Type -eq 'Playback' }).ID } catch { '' }")
        .lines()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn current_default_id() -> String {
    ps(
        "try { (Get-AudioDevice -List | Where-Object { $_.Type -eq 'Playback' -and $_.Default }).ID } catch { '' }",
    )
}

fn set_default(id: &str) {
    let _ = ps(&format!(
        "try {{ Set-AudioDevice -ID '{id}' | Out-Null }} catch {{}}"
    ));
}

#[test]
#[ignore = "real hardware: needs 2+ output devices + AudioDeviceCmdlets; switches the Windows default"]
fn default_output_device_name_reflects_a_runtime_default_switch() {
    let ids = playback_device_ids();
    if ids.len() < 2 {
        eprintln!(
            "SKIP: needs the AudioDeviceCmdlets module + 2+ active playback devices (found {}): {ids:?}",
            ids.len()
        );
        return;
    }
    let orig = current_default_id();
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
    set_default(other);
    std::thread::sleep(Duration::from_secs(2));
    let after = soul_audio_desktop::default_output_device_name();
    eprintln!("after switch:  default = {after:?}");

    // ALWAYS restore the user's original default before asserting, so a failure never
    // leaves the system default changed.
    set_default(&orig);

    assert_ne!(
        before, after,
        "default_output_device_name() must reflect a runtime default switch within one process \
         -- this is the premise the follow-default pump polls on; it stayed {before:?}"
    );
}
