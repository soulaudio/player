//! Manual, operator-driven full-stack hardware runbook: play through the real
//! `PlayerHandle` stack on a real output device (an Audient EVO, or any device
//! whose sample rate you can change or that you can physically unplug), ask a
//! person to change it mid-play, and confirm the engine recovers: a fresh
//! signal path keeps arriving, playback is not stopped, and, in the exclusive
//! variant, exclusive mode is Active again afterward.
//!
//! `#[ignore]`d: it needs a person at the keyboard to perform the device
//! change and makes real (not necessarily silent) sound, so CI never runs it.
//! Set the two env vars and run manually:
//!
//! ```text
//! SOUL_DEVICE="Audient EVO 4" SOUL_FOLDER=/path/to/some/flacs \
//!   cargo test --test device_change_manual -- --ignored --nocapture
//! ```
//!
//! Modeled on `native_rate_hardware_e2e.rs`: same discipline, assert on the
//! `SignalPath` / `exclusive_status()` signals the engine reports, never on
//! the audio itself, there is no loopback here, just a human watching and
//! listening.
#![cfg(any(windows, target_os = "macos", target_os = "linux"))]

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use soul_player_host::{Event, ExclusiveStatus, PlayState, PlayerHandle, SignalPath};

/// How long to wait for the first signal path after opening the folder, proof
/// that playback actually started before asking the operator to do anything.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);

/// How long to give the operator to change the device, and the engine to
/// recover from it, before the test gives up.
const OPERATOR_WINDOW: Duration = Duration::from_secs(30);

/// The two event kinds this runbook watches: the signal-path projection (for
/// `device_rate` / exclusive before and after) and the transport state (for
/// "did playback stop").
enum Observed {
    SignalPath(SignalPath),
    State(PlayState),
}

/// `SOUL_DEVICE` (the output device name to exercise) and `SOUL_FOLDER` (a
/// folder of playable audio), the two knobs an operator sets before running
/// this file with `--ignored --nocapture`.
fn env_device_and_folder() -> (String, PathBuf) {
    let device = std::env::var("SOUL_DEVICE").expect("set SOUL_DEVICE");
    let folder = std::env::var("SOUL_FOLDER").expect("set SOUL_FOLDER");
    (device, PathBuf::from(folder))
}

/// Build a handle on `device` (exclusive if asked), open `folder` (which
/// starts playback from track 0), and wait for the first signal path, the
/// baseline to compare against after the operator acts. Panics if nothing
/// arrives within `STARTUP_TIMEOUT`, meaning playback never actually started.
fn start_playing(
    device: &str,
    folder: &std::path::Path,
    exclusive: bool,
) -> (PlayerHandle, mpsc::Receiver<Observed>, SignalPath) {
    let h = PlayerHandle::new(); // Device mode (SOUL_AUDIO_PLAYER_OFFLINE unset)
    h.set_output_device(Some(device.to_string()));
    if exclusive {
        h.set_exclusive(true);
    }

    let (tx, rx) = mpsc::channel();
    h.subscribe(move |ev| match ev {
        Event::SignalPath(Some(sp)) => {
            let _ = tx.send(Observed::SignalPath(sp));
        }
        Event::Tick(tick) => {
            let _ = tx.send(Observed::State(tick.state));
        }
        _ => {}
    });

    h.open_folder(folder)
        .expect("open_folder plays from track 0");

    let deadline = Instant::now() + STARTUP_TIMEOUT;
    while Instant::now() < deadline {
        if let Ok(Observed::SignalPath(sp)) = rx.recv_timeout(Duration::from_millis(200)) {
            return (h, rx, sp);
        }
    }
    panic!("no signal path within {STARTUP_TIMEOUT:?}; playback never started on {device}");
}

/// Print the operator prompt and give them `window` to act, then report what
/// arrived: the last signal path seen (proof the pump is alive, decoding, and
/// reporting again) and the last transport state seen (proof playback did not
/// stop). The channel is drained right before the prompt, so anything this
/// returns was observed strictly after it, a `Some` really is fresh, not
/// stale backlog from before the operator did anything.
fn prompt_and_wait_for_recovery(
    rx: &mpsc::Receiver<Observed>,
    window: Duration,
    message: &str,
) -> (Option<SignalPath>, Option<PlayState>) {
    // At roughly 8 Hz there is always a queue of old Tick/SignalPath events
    // sitting here; draining it means anything seen after this point truly
    // happened after the prompt, not leftover backlog.
    while rx.try_recv().is_ok() {}

    println!("{message}");

    let deadline = Instant::now() + window;
    let mut last_sp = None;
    let mut last_state = None;
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Observed::SignalPath(sp)) => last_sp = Some(sp),
            Ok(Observed::State(state)) => last_state = Some(state),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    (last_sp, last_state)
}

/// Shared mode: ask a person to change the output device mid-play (switch its
/// sample rate in the OS sound settings, or unplug then replug it) and prove
/// the stack recovers instead of hanging or silently stopping.
// Run: set SOUL_DEVICE and SOUL_FOLDER, then
//   cargo test --test device_change_manual -- --ignored --nocapture
#[ignore = "needs a person to change the output device"]
#[test]
fn recovers_when_the_output_device_changes_mid_play() {
    let (device, folder) = env_device_and_folder();
    let (h, rx, before) = start_playing(&device, &folder, false);
    println!(
        "playing on {device}: device_rate before={} Hz",
        before.device_rate
    );

    let (after_sp, after_state) = prompt_and_wait_for_recovery(
        &rx,
        OPERATOR_WINDOW,
        &format!(
            "Change {device} sample rate now, or unplug then replug. {}s...",
            OPERATOR_WINDOW.as_secs()
        ),
    );

    let after = after_sp.unwrap_or_else(|| {
        panic!(
            "no fresh signal path within {OPERATOR_WINDOW:?} after the device \
             change; the pump looks hung or crashed, last exclusive_status {:?}",
            h.exclusive_status()
        )
    });
    println!("recovered: device_rate after={} Hz", after.device_rate);

    assert!(
        after_state.is_some(),
        "no transport tick observed after the device change; the pump looks hung"
    );
    assert_ne!(
        after_state,
        Some(PlayState::Stopped),
        "playback stopped after the device change instead of recovering"
    );
}

/// Exclusive mode: same runbook, but exclusive output is requested up front,
/// so recovery also means exclusive mode coming back `Active`, not quietly
/// falling back to shared after the device reopens.
// Run: set SOUL_DEVICE and SOUL_FOLDER, then
//   cargo test --test device_change_manual -- --ignored --nocapture
#[ignore = "needs a person to change the output device"]
#[test]
fn recovers_exclusive_when_the_output_device_changes_mid_play() {
    let (device, folder) = env_device_and_folder();
    let (h, rx, before) = start_playing(&device, &folder, true);

    let status_before = h.exclusive_status();
    if status_before != ExclusiveStatus::Active {
        eprintln!(
            "exclusive did not engage on {device} before the device-change window \
             (status {status_before:?}); skipping the exclusive recovery check, this \
             hardware or driver combination likely has no exclusive backend here"
        );
        return;
    }
    println!(
        "playing exclusive on {device}: device_rate before={} Hz",
        before.device_rate
    );

    let (after_sp, after_state) = prompt_and_wait_for_recovery(
        &rx,
        OPERATOR_WINDOW,
        &format!(
            "Change {device} sample rate now, or unplug then replug. {}s... \
             (exclusive mode)",
            OPERATOR_WINDOW.as_secs()
        ),
    );

    let after = after_sp.unwrap_or_else(|| {
        panic!(
            "no fresh signal path within {OPERATOR_WINDOW:?} after the device \
             change; the pump looks hung or crashed, last exclusive_status {:?}",
            h.exclusive_status()
        )
    });
    println!("recovered: device_rate after={} Hz", after.device_rate);

    assert!(
        after_state.is_some(),
        "no transport tick observed after the device change; the pump looks hung"
    );
    assert_ne!(
        after_state,
        Some(PlayState::Stopped),
        "playback stopped after the device change instead of recovering"
    );

    let status_after = h.exclusive_status();
    println!("exclusive_status after={status_after:?}");
    assert_eq!(
        status_after,
        ExclusiveStatus::Active,
        "exclusive did not come back Active after the device change; last signal \
         path {after:?}"
    );
}
