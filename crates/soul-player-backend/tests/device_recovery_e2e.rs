//! Full-stack **device-recovery** e2e: the REAL pump thread (`AudioPlayer::spawn`)
//! driving a real `ExclusiveEngine<FakeHal>` sink through the fake HAL's own device
//! events (a DAC unplugged mid-play, then replugged), proving the PUMP (not just the
//! core engine, which `soul-audio-desktop`'s own `device_recovery_engine.rs` already
//! covers with a hand-driven cadence) calls `Deck::recover_output` on the
//! `next_backoff` schedule and presents the recovering deck as `Paused` meanwhile.
//!
//! Modelled on `a_failed_output_sink_keeps_the_pump_alive_and_recovers` (`actor.rs`),
//! which proves the SAME alive-and-recovering shape for a sink build that fails
//! outright; this is the OTHER recovery path, a live sink that loses its device
//! mid-play and self-heals in place via `Sink::reopen`, never a brand-new sink.
//!
//! Deterministic and bounded: a background thread stands in for the real-time audio
//! callback (`FakeHal::render` is pulled by the caller, not pushed by a device
//! thread), so the pump's blocking writes never deadlock, and every wait below has an
//! explicit bound, so a regression fails fast instead of hanging.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use soul_audio_core::{SampleFormat, Sink, SinkError, StreamInfo};
use soul_audio_desktop::exclusive_engine::ExclusiveEngine;
use soul_audio_desktop::exclusive_policy::PhysFormat;
use soul_audio_desktop::fake_hal::{DeviceProfile, FakeHal, HogSupport};

use soul_player_backend::library::{Library, TrackSource};
use soul_player_backend::{AudioPlayer, Command, Event, OutputConfig, PlayState};

/// One exclusive-capable stereo DAC (44.1-192 kHz, integer), named `"fake-out"`, at
/// `nominal` Hz, the lone device in the fake world.
fn single_device_profile(nominal: u32) -> Vec<DeviceProfile> {
    vec![DeviceProfile {
        name: "fake-out".to_string(),
        transport: "usb".into(),
        formats: vec![PhysFormat {
            rate_min: 44_100,
            rate_max: 192_000,
            float: false,
            bits: 24,
            channels: 2,
        }],
        nominal_rate: nominal,
        hog: HogSupport::Supported,
        fixed_rate: false,
    }]
}

/// A [`Sink`] for the e2e: either a LIVE exclusive engine over the fake HAL (so the
/// test fires real device events through the real engine and deck), or a device-free
/// `Silent` placeholder. `AudioPlayer::spawn`'s `make_park` needs a sink of the SAME
/// `K` as `make_sink`; this test's park path is never actually exercised (the deck's
/// own self-heal never routes through `make_park`, only `maybe_apply_output_change`'s
/// park-on-exclusive-switch and the sink-build-failure path do), but the type must
/// still exist to satisfy `AudioPlayer::spawn`'s signature.
enum FakeOutputSink {
    Live(ExclusiveEngine<FakeHal>),
    Silent,
}

impl Sink for FakeOutputSink {
    fn stream_info(&self) -> StreamInfo {
        match self {
            Self::Live(e) => e.stream_info(),
            Self::Silent => StreamInfo {
                sample_rate: 48_000,
                channels: 2,
                format: SampleFormat::Int { bits: 24 },
            },
        }
    }
    fn exclusive(&self) -> bool {
        matches!(self, Self::Live(e) if e.exclusive())
    }
    fn write(&mut self, frames: &[i32]) -> Result<(), SinkError> {
        match self {
            Self::Live(e) => e.write(frames),
            Self::Silent => Ok(()),
        }
    }
    fn flush(&mut self) -> Result<(), SinkError> {
        match self {
            Self::Live(e) => e.flush(),
            Self::Silent => Ok(()),
        }
    }
    fn reopen(&mut self, rate: u32) -> Result<(), SinkError> {
        match self {
            Self::Live(e) => e.reopen(rate),
            Self::Silent => Ok(()),
        }
    }
}

/// Minimal stereo-16-bit WAV of `frames` silent frames at `rate`.
fn wav(rate: u32, frames: u32) -> Vec<u8> {
    let channels: u16 = 2;
    let block_align = channels * 2;
    let byte_rate = rate * u32::from(block_align);
    let data_len = frames * u32::from(block_align);
    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVE");
    v.extend_from_slice(b"fmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&channels.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&byte_rate.to_le_bytes());
    v.extend_from_slice(&block_align.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    v.resize(v.len() + data_len as usize, 0);
    v
}

/// A one-track library decoded at 44.1 kHz. Long (30 s) so the bounded waits below,
/// including the backoff cadence's retries, never run the track out.
fn fixture_library(dir: &std::path::Path) -> Arc<Library> {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("a.wav"), wav(44_100, 44_100 * 30)).unwrap();
    Arc::new(Library::scan(dir).unwrap())
}

/// Wait (bounded, total) for an `Event` matching `pred`, discarding every other event
/// seen meanwhile. Panics with a clear message on timeout rather than hanging, so a
/// regression in the recovery cadence fails the test fast instead of wedging it.
fn wait_for(rx: &Receiver<Event>, bound: Duration, mut pred: impl FnMut(&Event) -> bool) -> Event {
    let deadline = Instant::now() + bound;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            remaining > Duration::ZERO,
            "timed out after {bound:?} waiting for the expected event"
        );
        if let Ok(ev) = rx.recv_timeout(remaining.min(Duration::from_millis(200)))
            && pred(&ev)
        {
            return ev;
        }
    }
}

/// End-to-end: a DAC unplugged mid-play is a recoverable device loss (the deck's own
/// same-device self-heal, not a config change). The pump must present it as `Paused`
/// while recovering (never a frozen `Playing`), drive `recover_output` on the
/// `next_backoff` cadence, and resume real playback (position advancing again, audio
/// flowing on the device) once the DAC returns, all within a bounded time.
#[test]
fn a_device_loss_mid_play_is_presented_paused_and_recovers_end_to_end() {
    let dir = std::env::temp_dir().join(format!("sas_device_recovery_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let lib = fixture_library(&dir);

    let hal = FakeHal::new(single_device_profile(96_000));
    let name = "fake-out".to_string();

    // Stand in for the real-time audio callback: `FakeHal::render` is pulled by the
    // caller, nothing drains the ring on its own, so without this the pump's blocking
    // writes would starve waiting for room.
    let stop_drain = Arc::new(AtomicBool::new(false));
    let drain_thread = {
        let hal = hal.clone();
        let stop = Arc::clone(&stop_drain);
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                hal.render(4096);
                thread::sleep(Duration::from_millis(5));
            }
        })
    };

    let make_sink = {
        let hal = hal.clone();
        let name = name.clone();
        move |_cfg: &OutputConfig| -> anyhow::Result<FakeOutputSink> {
            ExclusiveEngine::open_with(hal.clone(), Some(&name), 96_000, 2)
                .map(FakeOutputSink::Live)
                .map_err(|e| anyhow::anyhow!("open fake exclusive device: {e:?}"))
        }
    };
    let make_park = || FakeOutputSink::Silent;

    let (ev_tx, ev_rx) = mpsc::channel::<Event>();
    let player = AudioPlayer::spawn(
        make_sink,
        make_park,
        Arc::new(Mutex::new(OutputConfig::default())),
        {
            let c = Arc::clone(&lib);
            let d: Arc<dyn TrackSource> = c;
            d
        },
        move |ev| {
            let _ = ev_tx.send(ev);
        },
        || None,
    );

    player.send(Command::PlayContext {
        ids: vec![0],
        start: 0,
    });

    // The first signal path on the real engine: the exclusive sink opens at 96 kHz
    // (`make_sink`'s request), but the pump's native-rate switching immediately
    // reopens an EXCLUSIVE device in place at the track's own 44.1 kHz for a
    // bit-perfect path, so it lands here resampling-free. Proves playback actually
    // started on the real engine (not a trivial no-op) before the loss.
    let sp = wait_for(
        &ev_rx,
        Duration::from_secs(5),
        |ev| matches!(ev, Event::SignalPath(Some(sp)) if sp.exclusive),
    );
    if let Event::SignalPath(Some(sp)) = sp {
        assert_eq!(sp.decoded_rate, 44_100, "the fixture decodes at 44.1 kHz");
        assert_eq!(
            sp.device_rate, sp.decoded_rate,
            "native-rate switching reopens the exclusive device at the track's rate"
        );
        assert!(
            !sp.resampling,
            "a rate-matched exclusive path is bit-perfect"
        );
    } else {
        unreachable!("wait_for only returns a matching event");
    }

    // Real progress before the loss (not just the state flag).
    wait_for(
        &ev_rx,
        Duration::from_secs(5),
        |ev| matches!(ev, Event::Tick(t) if t.state == PlayState::Playing && t.position_secs > 0.1),
    );

    // The DAC is yanked mid-play: the deck's write reports it gone and flips to
    // recovering. The pump must present the loaded track as PAUSED, never a frozen
    // "Playing" (the same UX contract the sink-build-failure path already gets).
    hal.unplug(&name);
    wait_for(
        &ev_rx,
        Duration::from_secs(5),
        |ev| matches!(ev, Event::Tick(t) if t.now_playing_id == Some(0) && t.state == PlayState::Paused),
    );

    // It returns: the pump's backoff-driven `recover_output` retries must notice and
    // resume playback.
    hal.replug(&name);
    wait_for(
        &ev_rx,
        Duration::from_secs(5),
        |ev| matches!(ev, Event::Tick(t) if t.state == PlayState::Playing),
    );

    // Prove it is REAL playback, not just the state flag flipping back: position keeps
    // advancing after recovery.
    let baseline = match wait_for(&ev_rx, Duration::from_secs(5), |ev| {
        matches!(ev, Event::Tick(_))
    }) {
        Event::Tick(t) => t.position_secs,
        _ => unreachable!("wait_for only returns a matching event"),
    };
    wait_for(
        &ev_rx,
        Duration::from_secs(5),
        |ev| matches!(ev, Event::Tick(t) if t.state == PlayState::Playing && t.position_secs > baseline),
    );
    assert!(
        hal.streaming().is_some(),
        "audio is flowing on the device again after recovery"
    );

    // Drop (and join) the player BEFORE stopping the drain thread: the pump's LAST
    // in-flight write can still be blocked on backpressure at the instant the test
    // is done asserting, and nothing else drains the ring. Stopping the drain first
    // would race that write against the drain shutting down, an occasional hang
    // (the pump thread parked forever in `Sink::write`'s blocking push, `AudioPlayer`'s
    // `Drop` then blocks joining it). Keeping the drain alive through the join
    // guarantees any in-flight write can always complete.
    drop(player);
    stop_drain.store(true, Ordering::Relaxed);
    let _ = drain_thread.join();
    let _ = std::fs::remove_dir_all(&dir);
}
