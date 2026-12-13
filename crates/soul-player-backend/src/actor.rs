//! The player actor: two non-real-time threads around a `Player`.
//! - **pump**: owns the `Player` + sink, drains the command channel, services
//!   decoder opens, pumps one block per cycle, and emits throttled state.
//! - **loader**: resolves `id → path` against the current `Library` and opens
//!   the (large, `Send`) `PlaybackDecoder` off the pump thread.
//!
//! Sink-generic via a factory run ON the pump thread, so a `!Send` device sink
//! (`CpalSink`) works and this crate never names `cpal`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use soul_audio_control::Player;
use soul_audio_core::{
    BACKOFF_START, Deck, DeckError, DecodeError, Progress, Quality, Sink, SinkError,
};
use soul_audio_engine::{Engine, Provided};
use soul_audio_queue::{Context, SliceContext};

use crate::driver::{
    OutputConfig, OutputSwap, PumpFailure, RgInfo, ServicePlayer, VolumeState, apply_command,
    apply_replay_gain, classify_pump_error, drive_output_recovery, effective_rg_mode,
    follow_default_if_changed, handle_device_lost, maybe_apply_output_change,
    maybe_switch_native_rate, project_queue, project_signal_path, project_tick, queue_for,
    rebuild_output_sink,
};
use crate::library::{PlaybackDecoder, TrackSource};
use crate::loudness::LoudnessCache;
use crate::types::{Command, Event, LoudnessAnalysisMode, PlayState, ReplayGainMode};

/// Golden-ratio odd constant; advanced per shuffle to vary the permutation seed
/// without an RNG dependency (deterministic across runs).
const SEED_STEP: u64 = 0x9E37_79B9_7F4A_7C15;

/// Whether `cmd` starts or changes the playing track. Used to decide if a failed
/// `apply_command` means the user got silence (worth an [`Event::PlaybackFailed`]) versus a
/// Seek / Volume / queue-management op whose failure is not "nothing played".
fn command_starts_playback(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Play
            | Command::TogglePlay
            | Command::PlayContext { .. }
            | Command::PlayShuffled { .. }
            | Command::PlayRadio { .. }
            | Command::ReturnFromRadio
            | Command::Next
            | Command::Prev
            | Command::PlayNext(_)
            | Command::PlayUpcoming(_)
            | Command::Goto(_)
    )
}

/// Whether a failed track-start is because this build cannot decode the format (gated-off
/// AAC, or a sink that rejects it) rather than another failure (unreadable / corrupt). Drives
/// the `unsupported` flag on [`Event::PlaybackFailed`] so the UI can name the reason.
fn deck_error_is_unsupported(e: &DeckError) -> bool {
    matches!(
        e,
        DeckError::Decode(DecodeError::Unsupported) | DeckError::Sink(SinkError::Unsupported)
    )
}

/// What a [`PumpFailure::TrackFailed`] should do, given how long the current track has
/// been failing continuously. The deck re-attempts each pump, so a transient remote read
/// blip recovers within the grace window; a failure that persists past `giveup` means the
/// track is dead. Pulled out so the time-bounded policy is unit-testable.
#[derive(Debug, PartialEq, Eq)]
enum TrackFailureAction {
    /// First failure of a run: start the grace clock.
    StartClock,
    /// Failing continuously past the grace window: give up (stop + report).
    GiveUp,
    /// Inside the grace window: keep retrying (a blip may recover on the next pump).
    Retry,
}

fn track_failure_action(
    failing_since: Option<Instant>,
    now: Instant,
    giveup: Duration,
) -> TrackFailureAction {
    match failing_since {
        None => TrackFailureAction::StartClock,
        Some(since) if now.saturating_duration_since(since) >= giveup => TrackFailureAction::GiveUp,
        Some(_) => TrackFailureAction::Retry,
    }
}

/// Classify a loader open failure (an `anyhow::Error` from [`TrackSource::open_playback`])
/// for the `unsupported` flag on [`Event::PlaybackFailed`]: true only when the error
/// chain carries a decode "unsupported" (a gated-off codec like AAC), so it reads as
/// "this build can't decode that format" rather than the generic failure a remote
/// token/network error gets. Defaults to `false` for an opaque error.
fn open_error_is_unsupported(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<DecodeError>()
            .is_some_and(|d| matches!(d, DecodeError::Unsupported))
    })
}

/// Handle to the running player actor. Dropping it stops the threads.
pub struct AudioPlayer {
    cmd_tx: Option<Sender<Command>>,
    library: Arc<Mutex<Arc<dyn TrackSource>>>,
    pump: Option<JoinHandle<()>>,
}

impl AudioPlayer {
    /// Spawn the actor. `make_sink(&OutputConfig)` runs on the pump thread (so `K`
    /// need not be `Send`) and builds a sink for a given output config: once at
    /// startup from `output_desired`, and again whenever the host changes the device
    /// or exclusive mode live (the pump rebuilds the sink in place, per-track
    /// native-rate switching still reopens that sink via `Sink::reopen`).
    /// `make_park` builds a device-FREE placeholder sink (same `K`): the pump parks on
    /// it to drop the old sink (freeing its device) before `make_sink` opens the new
    /// one, release-then-acquire, required so a same-device exclusive switch doesn't
    /// hit device-in-use. `output_desired` is the shared, host-mutable desired output
    /// config the pump watches. `on_event` is called from the pump thread on every
    /// emitted event. `library` is the initial `id → path` map (swap later via
    /// [`set_library`](Self::set_library)).
    pub fn spawn<K, Mk, Pk, Ev, Df>(
        make_sink: Mk,
        make_park: Pk,
        output_desired: Arc<Mutex<OutputConfig>>,
        library: Arc<dyn TrackSource>,
        on_event: Ev,
        default_name_provider: Df,
    ) -> Self
    where
        K: Sink + 'static,
        Mk: Fn(&OutputConfig) -> anyhow::Result<K> + Send + 'static,
        Pk: Fn() -> K + Send + 'static,
        Ev: Fn(Event) + Send + 'static,
        Df: Fn() -> Option<String> + Send + 'static,
    {
        let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
        let library = Arc::new(Mutex::new(library));
        let loader_lib = Arc::clone(&library);

        // 64 MiB: the pump owns a `Player` holding several `OwnedDecoder`
        // preload slots, and `OwnedDecoder` embeds the large by-value
        // `AnyDecoder` enum (~320 KiB, sized by its multichannel AAC / surround
        // Opus variants). Debug-build moves through the nested Player/Engine/Deck
        // construction multiply that well past the former 16 MiB; 64 MiB leaves
        // headroom as decoder variants grow. (Release move-elision needs far
        // less; see the `anydecoder-size-stack` note.)
        let pump = thread::Builder::new()
            .name("player-pump".into())
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                pump_thread(
                    make_sink,
                    make_park,
                    output_desired,
                    cmd_rx,
                    loader_lib,
                    on_event,
                    default_name_provider,
                );
            })
            .expect("spawn pump thread");

        Self {
            cmd_tx: Some(cmd_tx),
            library,
            pump: Some(pump),
        }
    }

    /// Queue a command (fire-and-forget). No-op if the actor has stopped.
    pub fn send(&self, cmd: Command) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }

    /// Replace the library used by the loader to resolve `id → path`.
    pub fn set_library(&self, library: Arc<dyn TrackSource>) {
        *self.library.lock().expect("library mutex") = library;
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        // Disconnect the command channel FIRST (drop cmd_tx) so the pump loop
        // observes `Disconnected`, then joins. The pump only exits when the
        // channel is disconnected, so joining before dropping cmd_tx deadlocks.
        drop(self.cmd_tx.take());
        if let Some(h) = self.pump.take() {
            let _ = h.join();
        }
    }
}

/// The loader thread: `id → (ReplayGain tags, PlaybackDecoder)`, sent back to the
/// pump. The RG tags are read here, on the loader thread, so the pump's hot loop
/// never touches the filesystem for them; they ride the same message as the
/// decoder, keyed to the id, and the pump banks them for when the track becomes
/// current (see [`pump_thread`]).
///
/// The decoder itself opens via [`TrackSource::open_playback`], NOT a direct
/// `path_of` + `open_track`: a local `Library` resolves that to `open_track` for
/// an ordinary track, or `open_track_range` (a [`PlaybackDecoder::Range`]) for a
/// cue-sheet virtual track; a remote source (the host's `RemoteLibrary`) keeps
/// the trait's default (its tracks are never segmented) but overrides
/// `open_decoder` underneath it to STREAM over HTTP Range instead of downloading
/// the whole file first. RG tags still go through `path_of` (see
/// [`read_rg_tags`]): a local path reads tags straight off disk, and a remote
/// one resolves through the existing download-cache fetch, the same tag
/// source remote playback already used before streaming, kept as-is so RG
/// never regresses for either kind of track.
fn loader_thread(
    req_rx: Receiver<u32>,
    res_tx: Sender<(u32, RgInfo, anyhow::Result<PlaybackDecoder>)>,
    library: Arc<Mutex<Arc<dyn TrackSource>>>,
) {
    for id in req_rx {
        let (rg, opened) = {
            let lib = library.lock().expect("library mutex").clone();
            let rg = lib
                .path_of(id)
                .map_or_else(RgInfo::default, |path| read_rg_tags(&path));
            (rg, lib.open_playback(id))
        };
        if res_tx.send((id, rg, opened)).is_err() {
            break; // pump gone
        }
    }
}

/// Read a track's ReplayGain tags into an [`RgInfo`] (best-effort, an
/// unopenable / untagged / malformed file yields the all-`None` default, which
/// the pump treats as "no normalization data, preamp only"). Mirrors
/// [`crate::art::cover_bytes`]'s `read_owned`-over-a-`File` path.
fn read_rg_tags(path: &Path) -> RgInfo {
    use soul_audio_tags::read_owned;
    let Ok(file) = std::fs::File::open(path) else {
        return RgInfo::default();
    };
    let mut src = embedded_io_adapters::std::FromStd::new(file);
    match read_owned(&mut src) {
        Ok((tags, _facts)) => RgInfo {
            track_gain_db: tags.track_gain_db,
            album_gain_db: tags.album_gain_db,
            track_peak: tags.track_peak,
            album_peak: tags.album_peak,
        },
        Err(_) => RgInfo::default(),
    }
}

/// The per-loop "follow the system default output device" step, extracted from
/// `pump_thread` to keep it under the cognitive-complexity bound. In "system default" mode
/// (`output_applied.device == None`), on a throttled cadence, if the OS default moved from
/// `current_output_device` to a different name, rebuild onto the new default (gapless,
/// position preserved) and update `current_output_device`. A pinned device is left alone.
/// Request each open the engine wants, SKIPPING any track whose off-thread open already FAILED, so
/// one unopenable track (a deleted/renamed file, a remote blip, a gated codec) cannot strand the
/// queue on the engine's latched pending-open. A dead CURRENT target is skipped via `next` (or
/// stops the queue cleanly at a non-repeating end); a dead PRELOAD target just stops preloading
/// here (it is skipped once it becomes current). The skip count is bounded so an all-unopenable
/// Repeat-All queue cannot spin forever. Extracted from `pump_thread` to keep it under the
/// cognitive-complexity bound.
fn request_or_skip_opens<K>(
    player: &mut ServicePlayer<K, PlaybackDecoder>,
    req_tx: &Sender<u32>,
    failed_opens: &HashSet<u32>,
) where
    K: Sink,
{
    // Bound on consecutive dead-track skips in one call, so an all-unopenable Repeat-All queue
    // cannot spin forever: past this, stop rather than skip endlessly.
    const MAX_OPEN_SKIPS: u32 = 4096;
    let mut skips = 0u32;
    while let Some(id) = player.poll_open() {
        if !failed_opens.contains(&id) {
            let _ = req_tx.send(id);
            continue;
        }
        if player.current() == Some(id) {
            // The dead track is the current target: skip past it.
            let _ = player.next();
            if player.current() == Some(id) {
                // `next` was a no-op (end of a non-repeating queue): stop cleanly.
                player.stop();
                break;
            }
        } else {
            // The dead track is only the next preload target: un-latch and stop preloading; it is
            // skipped when it becomes current.
            player.abandon_open(id);
            break;
        }
        skips += 1;
        if skips >= MAX_OPEN_SKIPS {
            player.stop();
            break;
        }
    }
}

fn follow_default_step<K, Mk, Df>(
    player: &mut ServicePlayer<K, PlaybackDecoder>,
    output_applied: &OutputConfig,
    output_live: bool,
    make_sink: &Mk,
    default_name_provider: &Df,
    current_output_device: &mut Option<String>,
    last_default_check: &mut Instant,
) where
    K: Sink,
    Mk: Fn(&OutputConfig) -> anyhow::Result<K>,
    Df: Fn() -> Option<String>,
{
    // How often to re-check the default. The lookup is itself cached ~5 s in
    // soul-audio-desktop, so this only needs to be frequent enough that the switch feels
    // prompt without polling cpal every audio block.
    const FOLLOW_DEFAULT_EVERY: Duration = Duration::from_millis(1500);
    if !(output_live
        && output_applied.device.is_none()
        && last_default_check.elapsed() >= FOLLOW_DEFAULT_EVERY)
    {
        return;
    }
    *last_default_check = Instant::now();
    let new_default = default_name_provider();
    if new_default.as_deref() == current_output_device.as_deref() {
        return;
    }
    match follow_default_if_changed(
        player,
        output_applied,
        current_output_device.as_deref(),
        new_default.as_deref(),
        make_sink,
    ) {
        Ok(Some(dev)) => *current_output_device = Some(dev),
        Ok(None) => {}
        Err(e) => tracing::warn!(
            error = %format!("{e:#}"),
            "following the system default device failed; kept the current output"
        ),
    }
}

fn pump_thread<K, Mk, Pk, Ev, Df>(
    make_sink: Mk,
    make_park: Pk,
    output_desired: Arc<Mutex<OutputConfig>>,
    cmd_rx: Receiver<Command>,
    library: Arc<Mutex<Arc<dyn TrackSource>>>,
    on_event: Ev,
    default_name_provider: Df,
) where
    K: Sink + 'static,
    Mk: Fn(&OutputConfig) -> anyhow::Result<K>,
    Pk: Fn() -> K,
    Ev: Fn(Event),
    Df: Fn() -> Option<String>,
{
    // The output config the current sink was built for. Starts at the host's desired
    // config (the initial sink below), and tracks it: when the host mutates the shared
    // `output_desired` (a different device / exclusive mode), the pump loop rebuilds
    // the sink in place so the change applies to the current track, see below.
    let mut output_applied = output_desired.lock().expect("output config mutex").clone();
    // `output_live` is false when the deck is on the SILENT park placeholder because a sink
    // build FAILED (e.g. strict exclusive couldn't open the device, or there's no audio
    // device yet). The pump must STAY ALIVE in that case, a dead pump can't observe a
    // later config change (the user toggling exclusive/strict off) or a transient
    // device-in-use clearing, so a strict-exclusive failure would lock the user out until a
    // restart. Instead we park on silence and recover in the live-output block below.
    let (sink, mut output_live) = match make_sink(&output_applied) {
        Ok(s) => (s, true),
        Err(e) => {
            tracing::warn!(
                error = %format!("{e:#}"),
                "initial output sink unavailable (e.g. strict exclusive or no device); starting SILENT, will recover on a config change or when the device frees"
            );
            (make_park(), false)
        }
    };
    let deck = Deck::new(sink, Quality::Hq);
    let engine = Engine::new(deck, queue_for(Vec::new()));
    // ~3 s prev-restart threshold in MILLISECONDS; `Player::prev` converts it to frames against
    // the CURRENT track's source rate, so it is a true ~3 s regardless of the device/track rate.
    let mut player: ServicePlayer<K, PlaybackDecoder> = Player::new(engine, 3000);

    // Follow-the-default state: the device the live sink opened on (the pinned name, or
    // the current system default at build time) and when the default was last checked.
    let mut current_output_device = output_applied
        .device
        .clone()
        .or_else(&default_name_provider);
    let mut last_default_check = Instant::now();

    let (req_tx, req_rx) = mpsc::channel::<u32>();
    let (res_tx, res_rx) = mpsc::channel::<(u32, RgInfo, anyhow::Result<PlaybackDecoder>)>();
    let loader = {
        let lib = Arc::clone(&library);
        // Same 64 MiB rationale as the pump: `open_playback` builds an
        // `OwnedDecoder` (the big `AnyDecoder`) here, off the pump thread.
        thread::Builder::new()
            .name("player-loader".into())
            .stack_size(64 * 1024 * 1024)
            .spawn(move || loader_thread(req_rx, res_tx, lib))
            .expect("spawn loader thread")
    };

    // --- Hybrid ReplayGain: background loudness analysis of untagged tracks. The
    //     worker posts each completed `(path, gain)` back on `loud_res_rx` (like
    //     the loader's decoder results) so this pump, the one event source,
    //     emits the `TrackLoudnessAnalyzed` event. The cache is read synchronously
    //     at the RG gate below.
    let (loud_res_tx, loud_res_rx) = mpsc::channel::<(PathBuf, crate::TrackLoudness, u64)>();
    let (loudness, analyzer) = LoudnessCache::spawn(loud_res_tx);
    // How the background loudness sweep runs (Settings): Off suppresses enqueues, Throttled
    // pauses the worker while a track plays, Full runs flat-out. Re-evaluated each tick.
    let mut loudness_mode = LoudnessAnalysisMode::default();

    let mut vol = VolumeState::new();
    let mut seed: u64 = SEED_STEP;
    let mut last_tick = Instant::now();
    let tick_every = Duration::from_millis(125); // ~8 Hz
    let mut disconnected = false;

    // --- Native-rate switching state ---
    // The native rate a reopen was last ATTEMPTED at; set only on a FAILED reopen so
    // we don't retry the same unsupported rate every pump (which would thrash the
    // device or loop). A different track rate, or a success, clears the suppression.
    let mut native_rate_tried: Option<u32> = None;

    // --- Live output-switching state ---
    // A desired output config whose device/sink last FAILED to open. We skip
    // re-applying the same failing config every block (which would park + rebuild the
    // device in a thrash loop). Cleared on a successful apply or when `desired` changes
    // to anything else.
    let mut output_apply_failed: Option<OutputConfig> = None;
    // When parked on the SILENT placeholder (`output_live == false`), re-attempt the
    // desired output on this cadence so a TRANSIENT failure (the device momentarily held
    // by another app) recovers on its own, Roon's "give the device a few seconds to
    // disengage from the last proprietor". A persistent failure keeps retrying cheaply;
    // a user toggling exclusive/strict off is a config change that bypasses the timer, so
    // recovery is instant.
    const OUTPUT_RETRY_EVERY: Duration = Duration::from_millis(1000);
    let mut last_output_retry = Instant::now();

    // --- Output self-heal (device-recovery) state ---
    // Distinct from `output_apply_failed`/`last_output_retry` above (those recover from
    // a CONFIG change or a sink build that failed outright by asking the host to build a
    // brand-new sink via `make_sink`). This instead drives the deck's own SAME-device
    // self-heal (`Deck::recover_output`, which asks the CURRENT sink to reclaim its own
    // device via `Sink::reopen`) on the `next_backoff` cadence once the deck flips to
    // `is_recovering()` (a live sink write reported the device gone). The deck owns no
    // clock (core is `no_std`), so the pump owns it here.
    let mut recover_delay = BACKOFF_START;
    let mut last_recover_attempt = Instant::now();
    // Whether the deck was presented as recovering on the PREVIOUS cycle, so a
    // transition either way emits a Tick immediately rather than waiting out the
    // ~8 Hz throttle.
    let mut was_recovering = false;

    // A run of consecutive decode failures on the CURRENT track (corrupt data, or a
    // remote read error): `None` between runs. The deck re-attempts each pump, so a
    // transient blip inside the grace window still recovers; a failure persisting past
    // it means the track is dead, so stop + report rather than spin silently forever.
    const TRACK_FAILURE_GIVEUP: Duration = Duration::from_secs(5);
    let mut track_failing_since: Option<Instant> = None;

    // Tracks whose off-thread OPEN failed (deleted/renamed file, a remote blip, a gated codec).
    // The open-request loop below consults this to SKIP a dead track rather than strand the queue
    // on the engine's latched pending-open (which only provide/next/stop clears). Cleared on any
    // user playback action (a re-added or recovered track deserves a fresh attempt); within one
    // auto-advance run it only holds the handful of consecutive dead tracks being skipped.
    let mut failed_opens: HashSet<u32> = HashSet::new();

    // --- ReplayGain state ---
    // Config, updated by `Command::SetReplayGain` (the host sends the persisted
    // choice right after spawn, so a session starts already normalized).
    let mut rg_mode = ReplayGainMode::Off;
    let mut rg_preamp: f32 = 0.0;
    // Per-track RG tags the loader read, banked by id as decoders arrive so the
    // right gain is ready when the track becomes current. Lives for the session;
    // the id space is one library's worth of tracks, so it stays small.
    let mut rg_tags: BTreeMap<u32, RgInfo> = BTreeMap::new();
    // The track the deck's current gain was computed for, and a dirty flag set
    // when the config changes, together they decide when to (re)apply the gain.
    // `None` + dirty means "apply once up front" (sets the deck to unity).
    let mut rg_applied_for: Option<u32> = None;
    // The shuffle state the current gain was computed under: when `rg_mode` is Auto,
    // toggling shuffle flips the effective mode (Album <-> Track), so a change here
    // must force a re-apply even on the same track. `None` until the first apply.
    let mut rg_applied_shuffled: Option<bool> = None;
    let mut rg_dirty = true;
    // Caches the current track's loudness-key path (id -> path_of(id)) so the
    // per-tick signal-path emission reuses it instead of calling `path_of` ~8x/s.
    // `path_of` can block on a remote cache miss (a whole-file download), so doing
    // it every tick churned the pump thread; resolve it once per track change.
    let mut sp_key_cache: Option<(u32, Option<PathBuf>)> = None;
    // Emit `Queue`/`SignalPath` only when the projection actually CHANGES, not on every 8 Hz tick.
    // The position (`Tick`) advances every tick, but the queue + signal path rarely do, so
    // re-sending them each tick woke the UI and rebuilt the whole queue list ~8x/sec for nothing
    // (an idle/paused player burned CPU + battery doing it forever). Both payloads derive `PartialEq`.
    let mut last_queue = None;
    let mut last_sp = None;
    // A context PARKED by `Command::PlayRadio` so `Command::ReturnFromRadio` can resume it exactly:
    // its full track ids (to rebuild the source) paired with a `Snapshot` of its position, shuffle,
    // Up-Next, and prev-history. `None` when nothing is parked. Dropped by any plain new-context
    // start so a return never resurrects a context the user has moved on from.
    let mut parked: Option<(Vec<u32>, soul_audio_queue::Snapshot<u32>)> = None;

    loop {
        // 1. Drain commands.
        let mut changed = false;
        loop {
            match cmd_rx.try_recv() {
                Ok(cmd) => {
                    match &cmd {
                        // Clamp/track volume at intake so `Tick.volume` matches what
                        // the deck applies, and a positive volume clears mute.
                        Command::SetVolume(v) => vol.set_volume(*v),
                        // Mute is modelled here, the core player has no mute, and
                        // resolves to a 0 effective gain below.
                        Command::ToggleMute => vol.toggle_mute(),
                        // Track the RG config here (the deck call happens below,
                        // keyed to the current track); `rg_dirty` forces a re-apply
                        // even when the track id hasn't changed.
                        Command::SetReplayGain { mode, preamp_db } => {
                            rg_mode = *mode;
                            rg_preamp = *preamp_db;
                            rg_dirty = true;
                        }
                        // Seed the in-memory loudness cache (pump state, lives here),
                        // not a transport call, a no-op in `apply_command`.
                        Command::SeedLoudness(entries) => loudness.seed(entries),
                        // Background loudness sweep: enqueue each track (single-flight skips
                        // already-analyzed / in-flight), unless the analysis mode is Off. Pump
                        // state, no-op in `apply_command`.
                        Command::AnalyzeTracks(entries) => {
                            if loudness_mode.sweeps() {
                                // Each batch is a fresh sweep: supersede the previous one so a
                                // rescan stops analyzing tracks it may have removed (the worker
                                // skips the now-stale queued jobs), then enqueue the current set.
                                // Snapshot the source once (clone-and-release, like
                                // `resolve_source_path`) to tag each job with its retag-stable
                                // audio key, which rides through to the persisted result.
                                loudness.clear_pending();
                                let src = library.lock().expect("library mutex").clone();
                                for (id, path) in entries {
                                    let audio_key = src.audio_key(*id).unwrap_or(0);
                                    loudness.enqueue(*id, path.clone(), audio_key);
                                }
                            }
                        }
                        // The user changed the background-analysis mode; the playback-yield
                        // pause is re-evaluated from it each tick (below).
                        Command::SetLoudnessAnalysisMode(m) => loudness_mode = *m,
                        // Park the current context under a Snapshot (position + shuffle + Up-Next +
                        // prev-history) so `ReturnFromRadio` can resume it EXACTLY, then play the
                        // radio batch as a fresh source. `set_source` keeps Up-Next, so clear it
                        // (the snapshot captured it) to start the radio clean. Handled here, not in
                        // `apply_command`, because the parked state lives in this loop.
                        Command::PlayRadio { ids } => {
                            let len = player.sequencer().source_len();
                            parked = (len > 0).then(|| {
                                let album: Vec<u32> = (0..len)
                                    .filter_map(|i| player.sequencer().context().handle_at(i))
                                    .collect();
                                (album, player.snapshot(0))
                            });
                            player.clear_queue();
                            player.set_source(SliceContext::new(ids.clone()), 0);
                        }
                        // Resume the parked context with its position AND prev-history, so Prev
                        // afterwards walks the tracks actually visited before the radio. A no-op if
                        // nothing is parked.
                        Command::ReturnFromRadio => {
                            if let Some((album, snap)) = parked.take() {
                                let _ = player.restore(SliceContext::new(album), &snap);
                            }
                        }
                        // A plain new-context start forgets any parked return (so a later Prev never
                        // resurrects a context the user moved on from); `apply_command` still plays
                        // it below.
                        Command::PlayContext { .. }
                        | Command::PlayShuffled { .. }
                        | Command::ClearQueue => parked = None,
                        _ => {}
                    }
                    seed = seed.wrapping_add(SEED_STEP);
                    // Volume and mute both resolve to the effective gain on the deck
                    // (`VolumeState::gain`); every other command applies unchanged.
                    let applied = if matches!(cmd, Command::SetVolume(_) | Command::ToggleMute) {
                        Command::SetVolume(vol.gain())
                    } else {
                        cmd
                    };
                    // Whether this command starts/changes the playing track, captured BEFORE
                    // `apply_command` consumes it: a failure of such a command means the user
                    // got silence and should be told why.
                    let starts_playback = command_starts_playback(&applied);
                    if starts_playback {
                        // A user playback action (play / next / prev / jump / new context) gives
                        // every track a fresh open attempt, so drop the dead-track memory: a file
                        // that was missing and has since returned should be tried again.
                        failed_opens.clear();
                    }
                    if let Err(e) = apply_command(&mut player, applied, seed) {
                        tracing::warn!(error = ?e, "command error");
                        if starts_playback {
                            // Tell the app WHY nothing played (so a gated-off format like AAC is
                            // not a silent no-op), classifying the can't-decode case.
                            on_event(Event::PlaybackFailed {
                                unsupported: deck_error_is_unsupported(&e),
                            });
                        }
                    }
                    changed = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }

        // 2. Install opened decoders; request whatever the engine now wants. Bank
        //    each track's RG tags (even on a failed open, harmless; it just won't
        //    become current) so the gain is ready the moment the track plays.
        while let Ok((id, rg, opened)) = res_rx.try_recv() {
            rg_tags.insert(id, rg);
            match opened {
                Ok(dec) => {
                    // Preload each track WITH its own ReplayGain (from the banked tags,
                    // clip-capped by `applied_gain_db`) so a gapless swap plays the new
                    // track's first block at the right gain instead of inheriting the
                    // outgoing track's deck-wide gain for one block. Untagged tracks
                    // resolve to preamp-only here and are corrected to their analyzed gain
                    // by the per-pump re-apply when they become current.
                    let gain = crate::driver::applied_gain_db(rg_mode, rg_preamp, Some(&rg));
                    if let Ok(Provided::Loaded) = player.provide_with_gain(id, dec, gain) {
                        changed = true;
                    }
                }
                Err(e) => {
                    tracing::warn!(id, error = %format!("{e:#}"), "open track failed");
                    // The open ran off the pump on the loader thread, so the
                    // synchronous command-failure path never saw it: a failed open
                    // (a remote access token expiring, the server offline, a dropped
                    // connection, or a gated-off codec) left the user with silence and
                    // no reason. When the failed track is the deck's CURRENT target
                    // (`current()` is set to the target the moment it's armed, before
                    // any decoder loads), tell the app WHY, mirroring the command path
                    // above. A prefetch open failing while another track is current
                    // (`current() != Some(id)`) stays a silent log, so it never flashes
                    // a banner over working audio (it is skipped when it becomes current).
                    //
                    // Record the dead track and clear the engine's pending-open latch, so the
                    // open-request loop below SKIPS it instead of stranding the queue: `poll_open`
                    // latches `id` and returns `None` until provide/next/stop clears it, so without
                    // `abandon_open` a failed CURRENT open sticks the queue, and a failed PRELOAD
                    // silently drops the rest of the queue when the current track ends.
                    failed_opens.insert(id);
                    player.abandon_open(id);
                    if player.is_active() && player.current() == Some(id) {
                        on_event(Event::PlaybackFailed {
                            unsupported: open_error_is_unsupported(&e),
                        });
                    }
                }
            }
        }
        // Request each open the engine wants, skipping any track whose open already failed so one
        // dead track cannot strand the queue (extracted to keep this fn under the complexity bound).
        request_or_skip_opens(&mut player, &req_tx, &failed_opens);

        // 2b. Native-rate switching (bit-perfect exclusive output): before the pump
        //     writes this track's audio, reopen the exclusive device at the track's
        //     native rate when it differs, see `maybe_switch_native_rate` for the
        //     guards (shared sinks never reopen; the latch suppresses retrying a rate
        //     the device just refused; the current exclusive sink is kept on failure).
        maybe_switch_native_rate(&mut player, &mut native_rate_tried);

        // 2c. Live output switching: if the host changed the output device or
        //     exclusive mode since the last pump, apply it to the CURRENT track now
        //     (not just the next session; best practice, foobar/Roon apply
        //     immediately). `maybe_apply_output_change` does a release-then-acquire
        //     swap (park → drop old sink → build new on the freed device → swap),
        //     preserving position + ReplayGain, so a same-device exclusive switch
        //     doesn't hit device-in-use. A strict-only change is just recorded. On a
        //     failure it restores the old device (playback never dies) and we LATCH
        //     the failing config so we don't park/rebuild it every block.
        let applied_before = output_applied.clone();
        {
            // Fast path: in the steady LIVE state the desired output config already
            // equals what's applied and there's no latched failure, so there is nothing
            // to apply. Check that WITHOUT cloning: OutputConfig holds a String device
            // name, which the old code cloned unconditionally here AND again inside
            // maybe_apply_output_change, so a selected device allocated twice per block.
            let settled = output_live
                && output_apply_failed.is_none()
                && *output_desired.lock().expect("output config mutex") == output_applied;
            if !settled {
                let desired = output_desired.lock().expect("output config mutex").clone();
                if output_live {
                    // Normal path: the deck is on a real device sink. Apply a device/exclusive
                    // change live (release-then-acquire); skip re-attempting a config that just
                    // failed (latched) to avoid per-block device thrash.
                    if output_apply_failed.as_ref() != Some(&desired) {
                        match maybe_apply_output_change(
                            &mut player,
                            &desired,
                            &mut output_applied,
                            &make_sink,
                            &make_park,
                        ) {
                            OutputSwap::Applied => output_apply_failed = None,
                            OutputSwap::KeptCurrent(e) => {
                                // The change failed but a working sink still plays (the previous
                                // device, or a kept non-strict shared stream). Latch it.
                                output_apply_failed = Some(desired.clone());
                                tracing::warn!(?desired, error = %format!("{e:#}"), "live output change failed; kept the current device");
                            }
                            OutputSwap::Parked(e) => {
                                // The deck is SILENT now (a strict stop, or even the restore
                                // could not open). Drop to the parked state so the pump holds the
                                // position and recovers on a config change or the retry timer,
                                // instead of racing the queue through the silent placeholder.
                                output_apply_failed = Some(desired.clone());
                                output_live = false;
                                output_applied = desired.clone();
                                last_output_retry = Instant::now();
                                tracing::warn!(?desired, error = %format!("{e:#}"), "output could not open; stopped (silent); recovers on a config change or when the device frees");
                            }
                        }
                    }
                } else {
                    // Parked on the SILENT placeholder (a build failed). Recover when the config
                    // changes (user toggles exclusive/strict off, or picks another device) OR on
                    // the retry timer (a transient device-in-use clears). A config change
                    // bypasses the timer so a user toggle recovers instantly.
                    let config_changed = desired != output_applied;
                    if config_changed || last_output_retry.elapsed() >= OUTPUT_RETRY_EVERY {
                        last_output_retry = Instant::now();
                        match rebuild_output_sink(
                            &mut player,
                            &desired,
                            &mut output_applied,
                            &make_sink,
                        ) {
                            Ok(()) => {
                                output_live = true;
                                output_apply_failed = None;
                                tracing::info!(
                                    ?desired,
                                    "output recovered; playback resumes on the device"
                                );
                            }
                            Err(e) => {
                                // Still unavailable: stay silent and retry on the next tick /
                                // config change. Debug level so a persistent failure doesn't
                                // spam the log every second.
                                output_apply_failed = Some(desired.clone());
                                tracing::debug!(?desired, error = %format!("{e:#}"), "output still unavailable; staying silent");
                            }
                        }
                    }
                }
            }
        }

        // If a user output change rebuilt the sink above, update which device we are on.
        if output_applied != applied_before {
            current_output_device = output_applied
                .device
                .clone()
                .or_else(&default_name_provider);
        }

        // 2d. Follow the system DEFAULT output device: in "system default" mode, if the OS
        //     default moved from the device the live sink is on (e.g. headphones were just
        //     plugged in), rebuild onto the new default so output follows. Never overrides
        //     an explicitly chosen device. Extracted to keep this fn under the complexity bound.
        follow_default_step(
            &mut player,
            &output_applied,
            output_live,
            &make_sink,
            &default_name_provider,
            &mut current_output_device,
            &mut last_default_check,
        );

        // 3. Pump one block (paced by the real sink's backpressure; NullSink
        //    returns immediately, so tests run briefly then drop the actor). While
        //    PARKED on the silent placeholder (a failed / strict-stopped output), do NOT
        //    pump: the placeholder has no backpressure, so pumping would race the track
        //    through the void at non-real-time speed and silently burn the queue. Hold the
        //    position until the device recovers; the loop paces itself via the Idle sleep.
        let progress = if output_live {
            match player.pump() {
                Ok(p) => {
                    // A successful pump ends any decode-failure run on the current track.
                    track_failing_since = None;
                    p
                }
                Err(e) => match classify_pump_error(&e) {
                    PumpFailure::DeviceLost => {
                        // The device vanished (unplugged DAC / dead exclusive stream):
                        // pause + park, then let the parked-recovery path above re-open
                        // the output on its retry timer. Playback stays paused until the
                        // user resumes, never a surprise blast on another device.
                        tracing::warn!(error = ?e, "output device lost; paused and parked");
                        if let Err(pe) = handle_device_lost(&mut player, &make_park) {
                            tracing::error!(error = %format!("{pe:#}"), "could not park after device loss");
                        }
                        output_live = false;
                        last_output_retry = Instant::now();
                        track_failing_since = None;
                        changed = true;
                        Progress::Idle
                    }
                    PumpFailure::TrackFailed => {
                        match track_failure_action(
                            track_failing_since,
                            Instant::now(),
                            TRACK_FAILURE_GIVEUP,
                        ) {
                            // First failure of a run: start the grace clock, logged once.
                            TrackFailureAction::StartClock => {
                                tracing::warn!(error = ?e, "track decode error; retrying briefly");
                                track_failing_since = Some(Instant::now());
                            }
                            // Still failing past the grace window: the track is dead
                            // (corrupt data, a gone source). Stop so the deck stops
                            // re-attempting (and spinning / flooding the log), and tell
                            // the app why.
                            TrackFailureAction::GiveUp => {
                                tracing::warn!(error = ?e, "track decode kept failing; stopping playback");
                                on_event(Event::PlaybackFailed {
                                    unsupported: deck_error_is_unsupported(&e),
                                });
                                player.stop();
                                track_failing_since = None;
                                changed = true;
                            }
                            // Inside the grace window: keep retrying quietly, a transient
                            // remote read blip may recover on the next pump (the reader
                            // re-fetches it).
                            TrackFailureAction::Retry => {}
                        }
                        Progress::Idle
                    }
                    PumpFailure::Transient => {
                        track_failing_since = None;
                        tracing::error!(error = ?e, "pump error");
                        Progress::Idle
                    }
                },
            }
        } else {
            Progress::Idle
        };
        // Drive the deck's own device-recovery cadence (same-device self-heal via
        // `Sink::reopen`; distinct from the output-apply-failed park/rebuild path above,
        // which handles a device SWITCH or a sink build that failed outright). A no-op
        // whenever the deck isn't recovering (the common case, and always true while
        // parked on the silent placeholder, which never reports the device gone).
        let recovering =
            drive_output_recovery(&mut player, &mut last_recover_attempt, &mut recover_delay);
        if recovering != was_recovering {
            changed = true;
            was_recovering = recovering;
        }
        if matches!(progress, Progress::TrackChanged | Progress::Ended) {
            changed = true;
        }
        // On a track change, log the resolved signal path (decode/device rate, resampling,
        // exclusive) once, event-driven, so the pipeline is visible in the logs without
        // any per-block noise.
        if matches!(progress, Progress::TrackChanged)
            && let Some(sp) = project_signal_path(&player)
        {
            tracing::info!(
                decoded_rate = sp.decoded_rate,
                device_rate = sp.device_rate,
                resampling = sp.resampling,
                exclusive = sp.exclusive,
                "track signal path"
            );
        }

        // 3b. Drain finished background analyses (the hybrid-ReplayGain worker),
        //     emitting one event per newly-computed gain so the app can persist
        //     it. The worker already wrote the cache, so the gain is usable below
        //     and on the NEXT play of that track.
        while let Ok((path, loudness, audio_key)) = loud_res_rx.try_recv() {
            on_event(Event::TrackLoudnessAnalyzed {
                path,
                loudness,
                audio_key,
            });
        }

        // 3c. Re-apply ReplayGain when the current track changes, or when the
        //     config changed (`rg_dirty`). The deck holds one constant gain, so a
        //     gapless advance sees the new track's gain updated ~one pump cycle
        //     after the swap (the id change is observed here, post-`pump`), a
        //     known v1 limitation; exact per-decoder-slot gain across a gapless
        //     splice is a follow-up (it would require the deck to carry a gain
        //     per preload slot). A click isn't a concern: `set_replay_gain`
        //     applies a single factor with no ramp.
        //
        //     Hybrid (untagged) path: an untagged track under Track/Album folds in
        //     a *computed* loudness gain when the analyzer has one cached; a miss
        //     enqueues a single-flight analysis and plays preamp-only this time.
        //     A completed analysis is applied on the NEXT play of that track (when
        //     `cur` next changes to it), NOT mid-track, deliberately, to avoid an
        //     audible level jump partway through a song. (`resolve_rg_info` carries
        //     the full rationale.)
        let cur = player.current();
        let shuffled = player.is_shuffled();
        // Auto resolves to Album in album order and Track when shuffled, so a shuffle
        // toggle under Auto must re-apply even on the same track.
        let shuffle_flipped =
            rg_mode == ReplayGainMode::Auto && rg_applied_shuffled != Some(shuffled);
        if cur != rg_applied_for || rg_dirty || shuffle_flipped {
            let eff = effective_rg_mode(rg_mode, shuffled);
            let info = resolve_rg_info(cur, eff, &rg_tags, &library, &loudness);
            apply_replay_gain(&mut player, eff, rg_preamp, info.as_ref());
            rg_applied_for = cur;
            rg_applied_shuffled = Some(shuffled);
            rg_dirty = false;
        }

        // 4. Emit throttled state (immediately on change, else ~8 Hz).
        if changed || last_tick.elapsed() >= tick_every {
            let mut tick = project_tick(&player, vol.volume(), vol.muted());
            // Surface the background loudness sweep's remaining work, for the "Analyzing N"
            // progress indicator (0 when caught up / Off).
            tick.analysis_pending = loudness.pending() as u32;
            // The deck's duration comes from the decoder; some containers
            // (Matroska, CAF-ALAC) can't report a length, so fall back to the
            // library's tag-derived duration, keeping the progress bar
            // consistent with the track-list length.
            if tick.duration_secs.is_none()
                && let Some(id) = tick.now_playing_id
                && let Some(d) = resolve_duration(&library, id)
            {
                tick.duration_secs = Some(d);
            }
            // Parked on the SILENT placeholder (output stopped: strict exclusive could not
            // open, or the device vanished entirely) OR the deck is self-healing a live
            // sink that lost its device (`recovering`, driven above): either way the deck
            // HOLDS its position but no audio flows, so present it as PAUSED rather than a
            // frozen "Playing", the Settings exclusive card carries the reason. Only an
            // actually-playing deck is overridden (a stopped/idle one stays as is), and the
            // real state returns on recovery.
            if (!output_live || recovering) && tick.state == PlayState::Playing {
                tick.state = PlayState::Paused;
            }
            // Playback-yield (#1 forum lesson): pause the background loudness sweep while a
            // track actually plays, but only under the Throttled mode (Full runs flat-out,
            // Off never sweeps). Reads the just-finalized state, so a placeholder-silent deck
            // (presented Paused above) correctly lets the sweep run.
            loudness.set_paused(loudness_mode.should_pause(tick.state == PlayState::Playing));
            let cur_id = tick.now_playing_id;
            on_event(Event::Tick(tick));
            // The queue state carries its own "Previously played" (the context tracks behind the
            // current position, projected shuffle-correct from POSITION so it un-greys on rewind).
            // Only emit when it CHANGED from the last one sent (vs every tick) so the UI doesn't
            // rebuild the whole queue list on an idle/paused player.
            let queue = project_queue(&player);
            if last_queue.as_ref() != Some(&queue) {
                on_event(Event::Queue(queue.clone()));
                last_queue = Some(queue);
            }
            // Attach the current track's cached loudness metrics to the signal path (the pure
            // projection can't reach the actor's cache). Also emit only on change; the cached
            // loudness lands into it within ~125 ms once the background analysis records it.
            let mut sp = project_signal_path(&player);
            if let Some(sp) = sp.as_mut()
                && let Some(id) = cur_id
                && let Some(path) =
                    loudness_key_path(&mut sp_key_cache, id, || resolve_source_path(&library, id))
            {
                sp.loudness = loudness.metrics(&path);
            }
            if last_sp != Some(sp) {
                on_event(Event::SignalPath(sp));
                last_sp = Some(sp);
            }
            last_tick = Instant::now();
        }

        // 5. Shutdown / idle pacing. The command channel disconnects only when
        //    the AudioPlayer handle is dropped, that IS the shutdown signal.
        //    Exit immediately rather than waiting for `!is_active()`: an active
        //    track would otherwise extend the join in `Drop` by the whole
        //    remaining playback (real-time-paced under CpalSink), and Repeat
        //    modes never become inactive, so the join would block forever.
        if disconnected {
            break;
        }
        if matches!(progress, Progress::Idle) {
            thread::sleep(Duration::from_millis(3));
        }
    }

    drop(req_tx); // stop the loader
    let _ = loader.join();
    // Close the job channel so the loudness worker exits, then join it. The join
    // can wait out one in-flight track's analysis (the same bounded shutdown
    // latency the loader has with an in-flight `open_track`); no analysis is ever
    // in flight under RG `Off`, so the common case joins instantly.
    drop(loudness);
    let _ = analyzer.join();
}

/// The [`RgInfo`] to apply for the current track under the hybrid policy. A tagged
/// track (or `Off`) passes its read RG tags straight through, never analyzed. An
/// *untagged* track substitutes background-computed loudness:
/// - Track mode folds in the per-track computed gain (when the analyzer has it
///   cached), else enqueues a single-flight analysis and plays preamp-only this time
///   (the computed gain then applies on the track's NEXT play).
/// - Album mode additionally measures the WHOLE album from its members' per-track
///   loudness ([`LoudnessCache::album_gain`], #585) and folds it in as the album gain
///   (so inter-track dynamics survive), enqueuing any unanalyzed members; until the
///   album has an analyzed member it falls back to the per-track path above.
///
/// `mode` here is the already-resolved concrete mode (see `effective_rg_mode`), never
/// `Auto`.
fn resolve_rg_info(
    cur: Option<u32>,
    mode: ReplayGainMode,
    rg_tags: &BTreeMap<u32, RgInfo>,
    library: &Arc<Mutex<Arc<dyn TrackSource>>>,
    loudness: &LoudnessCache,
) -> Option<RgInfo> {
    let id = cur?;
    let tags = rg_tags.get(&id).copied();
    // Off never analyzes (and plays at unity regardless), so short-circuit.
    if mode == ReplayGainMode::Off {
        return tags;
    }
    let tagged = tags.is_some_and(|i| i.track_gain_db.is_some() || i.album_gain_db.is_some());
    if tagged {
        return tags;
    }
    // Untagged: the per-track computed gain + true peak (if analyzed) are the
    // Track-mode value and the Album-mode fallback. True peak (dBTP) becomes a linear
    // full-scale value so a computed gain is clip-capped exactly like a tagged track's.
    let path = resolve_source_path(library, id)?;
    let track_gain = loudness.lookup(&path);
    let track_peak = loudness
        .metrics(&path)
        .map(|m| 10f32.powf(m.true_peak_dbtp / 20.0));

    // Album mode: measure the whole UNTAGGED album from its members' per-track
    // loudness, and enqueue any members not yet analyzed so it completes in the
    // background (#585). Until a member is analyzed, `album_gain` is None and we fall
    // through to the per-track path.
    if mode == ReplayGainMode::Album {
        let members = resolve_album_members(library, id);
        for (mid, mpath, _secs) in &members {
            let akey = resolve_audio_key(library, *mid).unwrap_or(0);
            loudness.enqueue(*mid, mpath.clone(), akey);
        }
        let paths: Vec<(PathBuf, f64)> =
            members.into_iter().map(|(_, p, secs)| (p, secs)).collect();
        if let Some((album_gain, album_peak)) = loudness.album_gain(&paths) {
            return Some(RgInfo {
                track_gain_db: track_gain,
                album_gain_db: Some(album_gain),
                track_peak,
                album_peak: (album_peak > 0.0).then_some(album_peak),
            });
        }
    }

    if let Some(gain) = track_gain {
        Some(RgInfo {
            track_gain_db: Some(gain),
            album_gain_db: None,
            track_peak,
            album_peak: None,
        })
    } else {
        // Not analyzed yet: kick off a single-flight job (no-op if already
        // queued / analyzed), tagged with the track's audio key so the persisted
        // result survives a later move/retag, and play preamp-only this time.
        let audio_key = resolve_audio_key(library, id).unwrap_or(0);
        loudness.enqueue(id, path, audio_key);
        tags
    }
}

/// Snapshot the album's member tracks for whole-album loudness: `(id, path, duration)`
/// for each track sharing the current track's album. One library-lock acquisition
/// (clone-and-release like [`resolve_source_path`]); members that don't resolve to a
/// path are dropped, and the list is empty for a source that can't group by album
/// (a remote or stub source), which leaves Album mode on the per-track fallback.
fn resolve_album_members(
    library: &Arc<Mutex<Arc<dyn TrackSource>>>,
    id: u32,
) -> Vec<(u32, PathBuf, f64)> {
    let source = library.lock().expect("library mutex").clone();
    source
        .album_members(id)
        .into_iter()
        .filter_map(|mid| {
            let p = source.path_of(mid)?;
            let secs = source.duration_of(mid).unwrap_or(0.0);
            Some((mid, p, secs))
        })
        .collect()
}

/// Resolve track `id`'s retag-stable audio content key without holding the library
/// mutex across the trait call (snapshot the `Arc`, release the lock, then call),
/// mirroring [`resolve_source_path`]. `None` when the source has no key for it.
fn resolve_audio_key(library: &Arc<Mutex<Arc<dyn TrackSource>>>, id: u32) -> Option<u64> {
    let source = library.lock().expect("library mutex").clone();
    source.audio_key(id)
}

/// Resolve track `id` to a playable path WITHOUT holding the library mutex across the
/// resolution: snapshot the current [`TrackSource`] (a cheap `Arc` clone) and release
/// the lock, THEN call `path_of`. For a remote source `path_of` does blocking I/O (a
/// cache stat, or a whole-file download on a miss); holding the lock across it would
/// stall the loader thread's gapless preload (it needs the same lock) and, on a cold
/// miss, freeze this pump thread WITH the lock held. Mirrors the loader thread's own
/// clone-and-release.
fn resolve_source_path(library: &Arc<Mutex<Arc<dyn TrackSource>>>, id: u32) -> Option<PathBuf> {
    let source = library.lock().expect("library mutex").clone();
    source.path_of(id)
}

/// Resolve track `id`'s tag-derived duration without holding the library mutex
/// across the trait call (snapshot the `Arc`, release the lock, then call). Today
/// `duration_of` is a cheap in-memory lookup for every source, but mirroring
/// [`resolve_source_path`]'s clone-and-release keeps the pump (and the loader,
/// which shares this lock) safe if a future remote `duration_of` ever touches the
/// network, the same held-lock-across-IO hazard removed elsewhere on this path.
fn resolve_duration(library: &Arc<Mutex<Arc<dyn TrackSource>>>, id: u32) -> Option<f64> {
    let source = library.lock().expect("library mutex").clone();
    source.duration_of(id)
}

/// The loudness-key path for `id`, resolved through `resolve` only when `id`
/// differs from the cached entry, else reused. `resolve` (a `path_of` that can
/// block on a remote whole-file download) then runs at most once per track change
/// instead of once per tick (~8 Hz), keeping the pump thread off the blocking I/O
/// path for the signal-path loudness readout. Returns a clone of the cached path.
fn loudness_key_path(
    cache: &mut Option<(u32, Option<PathBuf>)>,
    id: u32,
    resolve: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    if cache.as_ref().map(|(cached_id, _)| *cached_id) != Some(id) {
        *cache = Some((id, resolve()));
    }
    cache.as_ref().and_then(|(_, path)| path.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;
    use crate::testutil::NullSink;
    use soul_audio_desktop::OwnedDecoder;
    use std::path::PathBuf;
    use std::sync::mpsc::RecvTimeoutError;

    /// The per-tick signal-path emission resolves its loudness-key path through
    /// [`loudness_key_path`], which must call the (blocking-capable) resolver only
    /// ONCE per track change and reuse the cache for every subsequent tick, so the
    /// pump never re-runs `path_of` ~8x/second.
    #[test]
    fn loudness_key_path_resolves_once_per_track_then_reuses_the_cache() {
        use std::cell::Cell;

        let calls = Cell::new(0u32);
        let resolve = |id: u32| -> Option<PathBuf> {
            calls.set(calls.get() + 1);
            Some(PathBuf::from(format!("/track/{id}")))
        };
        let mut cache: Option<(u32, Option<PathBuf>)> = None;

        // First tick for track 7: resolves once.
        assert_eq!(
            loudness_key_path(&mut cache, 7, || resolve(7)),
            Some(PathBuf::from("/track/7"))
        );
        assert_eq!(calls.get(), 1);

        // Further ticks for the SAME track reuse the cache: the blocking resolver
        // is not called again.
        for _ in 0..5 {
            assert_eq!(
                loudness_key_path(&mut cache, 7, || resolve(7)),
                Some(PathBuf::from("/track/7"))
            );
        }
        assert_eq!(
            calls.get(),
            1,
            "resolve runs once per track, not once per tick"
        );

        // A track change resolves exactly once more.
        assert_eq!(
            loudness_key_path(&mut cache, 8, || resolve(8)),
            Some(PathBuf::from("/track/8"))
        );
        assert_eq!(calls.get(), 2);

        // An unresolvable id caches the `None` too, so a failing `path_of` is not
        // retried every tick (the continuous-churn case the audit flagged).
        let unresolved = |_id: u32| -> Option<PathBuf> {
            calls.set(calls.get() + 1);
            None
        };
        assert_eq!(loudness_key_path(&mut cache, 9, || unresolved(9)), None);
        assert_eq!(loudness_key_path(&mut cache, 9, || unresolved(9)), None);
        assert_eq!(
            calls.get(),
            3,
            "even an unresolved path is cached, not re-resolved per tick"
        );
    }

    /// `resolve_source_path` must RELEASE the library mutex before calling `path_of`:
    /// a remote `path_of` does blocking I/O (a cache stat, or a whole-file download on
    /// a miss), so holding the lock across it stalls the loader's gapless preload and,
    /// on a cold miss, freezes the pump. A `TrackSource` whose `path_of` asserts the
    /// mutex that owns it is currently free proves the lock was dropped first; built
    /// with `Arc::new_cyclic` so the source holds a `Weak` back to its own `Arc<Mutex>`.
    #[test]
    fn resolve_source_path_releases_the_library_lock_before_path_of() {
        struct LockProbe {
            outer: std::sync::Weak<Mutex<Arc<dyn TrackSource>>>,
        }
        impl TrackSource for LockProbe {
            fn path_of(&self, _id: u32) -> Option<PathBuf> {
                let outer = self
                    .outer
                    .upgrade()
                    .expect("outer Arc alive during path_of");
                assert!(
                    outer.try_lock().is_ok(),
                    "the library mutex must be released before path_of runs"
                );
                Some(PathBuf::from("resolved"))
            }
        }
        let lib: Arc<Mutex<Arc<dyn TrackSource>>> = Arc::new_cyclic(|weak| {
            Mutex::new(Arc::new(LockProbe {
                outer: weak.clone(),
            }) as Arc<dyn TrackSource>)
        });
        assert_eq!(
            resolve_source_path(&lib, 0),
            Some(PathBuf::from("resolved"))
        );
    }

    #[test]
    fn only_track_start_commands_count_as_playback_for_the_failure_notice() {
        // A failure of these means the user got silence -> worth a PlaybackFailed notice.
        for c in [
            Command::Play,
            Command::TogglePlay,
            Command::PlayContext {
                ids: vec![1],
                start: 0,
            },
            Command::Next,
            Command::Prev,
            Command::PlayNext(1),
            Command::PlayUpcoming(1),
            Command::Goto(1),
        ] {
            assert!(command_starts_playback(&c), "{c:?} starts playback");
        }
        // A failure of these is NOT "nothing played" -> no notice (would be a false alarm).
        for c in [
            Command::Pause,
            Command::Stop,
            Command::Seek { secs: 1.0 },
            Command::SetVolume(0.5),
            Command::ToggleMute,
            Command::Enqueue(1),
            Command::ClearQueue,
            Command::SetShuffle(true),
        ] {
            assert!(
                !command_starts_playback(&c),
                "{c:?} does not start playback"
            );
        }
    }

    #[test]
    fn deck_error_unsupported_is_the_cant_decode_case_only() {
        // The two "this build can't play that format" shapes -> unsupported = true.
        assert!(deck_error_is_unsupported(&DeckError::Decode(
            DecodeError::Unsupported
        )));
        assert!(deck_error_is_unsupported(&DeckError::Sink(
            SinkError::Unsupported
        )));
        // Any other decode/sink failure is a different problem (corrupt/unreadable/io),
        // so the notice says "couldn't play" rather than "format not supported".
        assert!(!deck_error_is_unsupported(&DeckError::Decode(
            DecodeError::Io
        )));
    }

    #[test]
    fn track_failure_action_retries_within_the_grace_window_then_gives_up() {
        let giveup = Duration::from_secs(5);
        let now = Instant::now();
        // No run in progress: start the grace clock on this first failure.
        assert_eq!(
            track_failure_action(None, now, giveup),
            TrackFailureAction::StartClock
        );
        // Inside the window: keep retrying (a transient remote blip may recover).
        assert_eq!(
            track_failure_action(Some(now - Duration::from_secs(1)), now, giveup),
            TrackFailureAction::Retry
        );
        // At or past the window: give up (stop + report), the track is dead.
        assert_eq!(
            track_failure_action(Some(now - Duration::from_secs(5)), now, giveup),
            TrackFailureAction::GiveUp
        );
        assert_eq!(
            track_failure_action(Some(now - Duration::from_secs(9)), now, giveup),
            TrackFailureAction::GiveUp
        );
    }

    fn wav(rate: u32, frames: u32) -> Vec<u8> {
        // Minimal stereo-16-bit WAV writer (same as library.rs tests).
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

    fn fixture_library(dir: &PathBuf) -> Arc<Library> {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("a.wav"), wav(48_000, 96_000)).unwrap(); // 2 s
        std::fs::write(dir.join("b.wav"), wav(48_000, 96_000)).unwrap();
        Arc::new(Library::scan(dir).unwrap())
    }

    /// A track whose decoder fails to open (the common remote case: an expired
    /// access token, the server offline, a dropped connection) must surface a
    /// `PlaybackFailed` event, not just a log line. The open happens off the pump on
    /// the loader thread, so the synchronous command-failure path never sees it; the
    /// pump used to only `warn!` on the loader's `Err`, leaving the UI showing the
    /// track as "playing" with silence and no explanation.
    #[test]
    fn actor_emits_playback_failed_when_the_current_track_cannot_open() {
        /// A source that resolves a path (so the loader proceeds to open) but then
        /// fails the open, standing in for a remote token/network failure.
        struct FailingSource;
        impl TrackSource for FailingSource {
            fn path_of(&self, _id: u32) -> Option<std::path::PathBuf> {
                Some(std::path::PathBuf::from("remote://unreachable"))
            }
            fn open_decoder(&self, _id: u32) -> anyhow::Result<OwnedDecoder> {
                anyhow::bail!("simulated open failure (e.g. expired remote token)")
            }
        }

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            |_cfg| Ok(NullSink::new(48_000, 2)),
            || NullSink::new(48_000, 2),
            Arc::new(Mutex::new(OutputConfig::default())),
            {
                let d: Arc<dyn TrackSource> = Arc::new(FailingSource);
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

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut saw_failed = false;
        while std::time::Instant::now() < deadline {
            match ev_rx.recv_timeout(Duration::from_millis(250)) {
                Ok(Event::PlaybackFailed { unsupported }) => {
                    assert!(
                        !unsupported,
                        "a generic open failure is the couldn't-play case, not unsupported-format"
                    );
                    saw_failed = true;
                    break;
                }
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(
            saw_failed,
            "a current-track open failure must surface a PlaybackFailed event"
        );
    }

    /// A track that fails to open must be SKIPPED, not strand the queue: playing a
    /// `[dead, ok]` context must surface the failure for the dead track AND advance
    /// to the next track (which plays), rather than sticking on the latched
    /// pending-open forever. Guards the `abandon_open` + skip wiring.
    #[test]
    fn actor_skips_a_dead_current_track_and_plays_the_next() {
        let dir = std::env::temp_dir().join(format!("sas_actor_skip_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = fixture_library(&dir);

        /// Delegates to the real fixture library, but FAILS the open of track 0.
        struct SkipFirst(Arc<Library>);
        impl TrackSource for SkipFirst {
            fn path_of(&self, id: u32) -> Option<std::path::PathBuf> {
                self.0.path_of(id)
            }
            fn open_decoder(&self, id: u32) -> anyhow::Result<OwnedDecoder> {
                if id == 0 {
                    anyhow::bail!("simulated dead track 0");
                }
                self.0.open_decoder(id)
            }
        }

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            |_cfg| Ok(NullSink::new(48_000, 2)),
            || NullSink::new(48_000, 2),
            Arc::new(Mutex::new(OutputConfig::default())),
            {
                let d: Arc<dyn TrackSource> = Arc::new(SkipFirst(Arc::clone(&lib)));
                d
            },
            move |ev| {
                let _ = ev_tx.send(ev);
            },
            || None,
        );

        player.send(Command::PlayContext {
            ids: vec![0, 1],
            start: 0,
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut saw_failed = false;
        let mut played_next = false;
        while std::time::Instant::now() < deadline && !played_next {
            match ev_rx.recv_timeout(Duration::from_millis(250)) {
                Ok(Event::PlaybackFailed { .. }) => saw_failed = true,
                Ok(Event::Tick(t)) => {
                    if t.now_playing_id == Some(1) && t.state == crate::types::PlayState::Playing {
                        played_next = true;
                    }
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(
            saw_failed,
            "the dead current track must surface a PlaybackFailed"
        );
        assert!(
            played_next,
            "playback must SKIP the dead track and reach the next one, not strand the queue"
        );

        drop(player);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn actor_plays_context_and_emits_now_playing() {
        let dir = std::env::temp_dir().join(format!("sas_actor_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = fixture_library(&dir);

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            |_cfg| Ok(NullSink::new(48_000, 2)),
            || NullSink::new(48_000, 2),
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
            ids: vec![0, 1],
            start: 0,
        });

        // Wait (bounded) for a Tick showing track 0 playing.
        let deadline = Duration::from_secs(5);
        let mut saw_playing = false;
        loop {
            match ev_rx.recv_timeout(deadline) {
                Ok(Event::Tick(t)) => {
                    if t.now_playing_id == Some(0) && t.state == crate::types::PlayState::Playing {
                        saw_playing = true;
                        break;
                    }
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(saw_playing, "never observed track 0 playing");

        drop(player); // clean shutdown (joins threads)
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The output-config WIRING: the pump watches the shared `output_desired` and,
    /// when the host changes the device (or exclusive mode) mid-playback, rebuilds
    /// the sink by calling `make_sink` again with the NEW config, so the change is
    /// live, not deferred to the next session. We record the device of every config
    /// `make_sink` builds for; flipping the device while track 0 plays must produce a
    /// second build carrying the new device name. (The pure apply mechanism,
    /// position / ReplayGain preservation, is covered by `driver::tests`; this
    /// proves the pump is wired to it.)
    #[test]
    fn changing_output_config_mid_play_rebuilds_the_sink_live() {
        let dir = std::env::temp_dir().join(format!("sas_actor_outcfg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = fixture_library(&dir);

        // Record the device of every config the pump builds a sink for.
        let built: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let desired = Arc::new(Mutex::new(OutputConfig::default()));

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            {
                let built = Arc::clone(&built);
                move |cfg: &OutputConfig| {
                    built.lock().unwrap().push(cfg.device.clone());
                    Ok(NullSink::new(48_000, 2))
                }
            },
            || NullSink::new(48_000, 2),
            Arc::clone(&desired),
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
            ids: vec![0, 1],
            start: 0,
        });
        assert!(
            wait_for_now_playing(&ev_rx, 0, 2.0),
            "track 0 never started"
        );

        // The initial sink was built once, for the default (system-default) device.
        assert_eq!(
            built.lock().unwrap().as_slice(),
            &[None],
            "exactly one build (the initial default-device sink) before any change"
        );

        // Host switches the output device live.
        desired.lock().unwrap().device = Some("Living Room DAC".to_string());

        // The pump must rebuild the sink for the NEW device within a bounded window.
        let mut rebuilt = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if built
                .lock()
                .unwrap()
                .iter()
                .any(|d| d.as_deref() == Some("Living Room DAC"))
            {
                rebuilt = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            rebuilt,
            "device change was not applied live; builds = {:?}",
            built.lock().unwrap()
        );

        drop(player);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// E2E GAPLESS DEVICE SWITCH (through the real actor + pump): switching the EXCLUSIVE output
    /// to a DIFFERENT device mid-playback must open the new device sink WHILE the old one is
    /// still installed and playing (open-new-before-close), driven through the exact shared
    /// `output_desired` mutex the host mutates from Settings. We count live device holders and
    /// snapshot how many were live the instant the pump builds the new device: the gapless
    /// open-new-before-close sees the OLD device still live (1). This is precisely the case the
    /// fix changed, the old code parked the deck (dropping the old sink → silence for the whole
    /// device open) whenever exclusive was involved, so it would have shown 0 here. The
    /// same-device exclusive reopen (the one case still parked) is covered in `driver::tests`.
    #[test]
    fn switching_to_a_different_exclusive_device_mid_play_is_gapless_end_to_end() {
        use crate::testutil::ConfigSink;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = std::env::temp_dir().join(format!("sas_actor_gapless_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = fixture_library(&dir);

        // Live device holders (new_counting ++ on build, -- on drop), the frame counter, and a
        // record of (device, live-holders-at-build) for every sink the pump opens.
        let device_live = Arc::new(AtomicUsize::new(0));
        let frames = Arc::new(AtomicUsize::new(0));
        // (device, live-holders-at-build) recorded per make_sink call.
        type BuildLog = Arc<Mutex<Vec<(Option<String>, usize)>>>;
        let builds: BuildLog = Arc::new(Mutex::new(Vec::new()));
        // Start in EXCLUSIVE mode on the default device, the case the old code would have
        // parked (gone silent) for the whole device open when switching devices.
        let desired = Arc::new(Mutex::new(OutputConfig {
            device: None,
            exclusive: true,
            strict: false,
            follow_default: false,
        }));

        let make_sink = {
            let device_live = Arc::clone(&device_live);
            let frames = Arc::clone(&frames);
            let builds = Arc::clone(&builds);
            move |cfg: &OutputConfig| -> anyhow::Result<ConfigSink> {
                // Snapshot live holders BEFORE constructing the new one, open-new-before-close
                // leaves the old sink live here; a release-first park would have dropped it.
                let live = device_live.load(Ordering::Relaxed);
                builds.lock().unwrap().push((cfg.device.clone(), live));
                Ok(ConfigSink::new_counting(
                    cfg.device.clone(),
                    cfg.exclusive,
                    48_000,
                    2,
                    Arc::clone(&frames),
                    Arc::clone(&device_live),
                ))
            }
        };
        let make_park = {
            let frames = Arc::clone(&frames);
            move || ConfigSink::new(None, false, 48_000, 2, Arc::clone(&frames))
        };

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            make_sink,
            make_park,
            Arc::clone(&desired),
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

        // Repeat::All so playback never ends under the no-backpressure test sink, the switch
        // lands mid-stream and we can prove audio keeps flowing after it.
        player.send(Command::SetRepeat(crate::types::RepeatMode::All));
        player.send(Command::PlayContext {
            ids: vec![0, 1],
            start: 0,
        });
        assert!(
            wait_for_now_playing(&ev_rx, 0, 2.0),
            "track 0 never started"
        );
        assert!(
            frames.load(Ordering::Relaxed) > 0,
            "audio flowing before the switch"
        );

        // Host switches to a DIFFERENT device live (the exact Settings path).
        desired.lock().unwrap().device = Some("Living Room DAC".to_string());

        // Wait (bounded) for the pump to build the new device, capturing how many holders were
        // live at that instant.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut live_at_dac_build = None;
        while Instant::now() < deadline {
            if let Some((_, live)) = builds
                .lock()
                .unwrap()
                .iter()
                .find(|(d, _)| d.as_deref() == Some("Living Room DAC"))
            {
                live_at_dac_build = Some(*live);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            live_at_dac_build,
            Some(1),
            "GAPLESS: the OLD device must still be live (playing) at the instant the NEW one is \
             opened (open-new-before-close), a release-first park would have shown 0; builds = {:?}",
            builds.lock().unwrap()
        );

        // After the swap settles: exactly one device live (the old one dropped on swap) AND
        // playback keeps flowing onto the new device.
        let frames_at_switch = frames.load(Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut settled = false;
        while Instant::now() < deadline {
            if device_live.load(Ordering::Relaxed) == 1
                && frames.load(Ordering::Relaxed) > frames_at_switch + 1000
            {
                settled = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            settled,
            "after the swap exactly one device must be live and audio must keep flowing \
             (device_live = {}, frames moved = {})",
            device_live.load(Ordering::Relaxed),
            frames
                .load(Ordering::Relaxed)
                .saturating_sub(frames_at_switch),
        );

        drop(player);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// End-to-end: in "system default" mode, when the OS default output device moves
    /// (the user plugs in headphones), the pump FOLLOWS it -- rebuilds the sink onto the
    /// new default and audio keeps flowing -- without the host touching the output config.
    /// The default-name provider is injected so this is deterministic (no real device).
    #[test]
    fn plugging_headphones_follows_the_system_default_end_to_end() {
        use crate::testutil::ConfigSink;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = std::env::temp_dir().join(format!("sas_actor_follow_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = fixture_library(&dir);

        let frames = Arc::new(AtomicUsize::new(0));
        // The current OS default device (what the provider reports). Starts "Speakers".
        let default_dev = Arc::new(Mutex::new(Some("Speakers".to_string())));
        // Every device the pump actually opens (cfg.device, else the current default).
        let builds: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
        // "system default" mode: no pinned device.
        let desired = Arc::new(Mutex::new(OutputConfig::default()));

        let make_sink = {
            let frames = Arc::clone(&frames);
            let default_dev = Arc::clone(&default_dev);
            let builds = Arc::clone(&builds);
            move |cfg: &OutputConfig| -> anyhow::Result<ConfigSink> {
                // The effective device: a pinned name, else the current system default.
                let dev = cfg
                    .device
                    .clone()
                    .or_else(|| default_dev.lock().unwrap().clone());
                builds.lock().unwrap().push(dev.clone());
                Ok(ConfigSink::new(
                    dev,
                    cfg.exclusive,
                    48_000,
                    2,
                    Arc::clone(&frames),
                ))
            }
        };
        let make_park = {
            let frames = Arc::clone(&frames);
            move || ConfigSink::new(None, false, 48_000, 2, Arc::clone(&frames))
        };
        let default_provider = {
            let default_dev = Arc::clone(&default_dev);
            move || default_dev.lock().unwrap().clone()
        };

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            make_sink,
            make_park,
            Arc::clone(&desired),
            {
                let c = Arc::clone(&lib);
                let d: Arc<dyn TrackSource> = c;
                d
            },
            move |ev| {
                let _ = ev_tx.send(ev);
            },
            default_provider,
        );

        // Repeat::All so playback never ends under the no-backpressure test sink.
        player.send(Command::SetRepeat(crate::types::RepeatMode::All));
        player.send(Command::PlayContext {
            ids: vec![0, 1],
            start: 0,
        });
        assert!(
            wait_for_now_playing(&ev_rx, 0, 2.0),
            "track 0 never started"
        );
        assert!(
            frames.load(Ordering::Relaxed) > 0,
            "audio flowing on Speakers"
        );

        // Headphones plugged in: the OS default moves Speakers -> Headphones.
        *default_dev.lock().unwrap() = Some("Headphones".to_string());

        // The pump re-checks the default on its own cadence and rebuilds onto it.
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut followed = false;
        while Instant::now() < deadline {
            if builds
                .lock()
                .unwrap()
                .iter()
                .any(|d| d.as_deref() == Some("Headphones"))
            {
                followed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            followed,
            "the pump did not follow the default to Headphones; builds = {:?}",
            builds.lock().unwrap()
        );

        // Audio keeps flowing AFTER following onto headphones.
        let frames_at_switch = frames.load(Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut flowing = false;
        while Instant::now() < deadline {
            if frames.load(Ordering::Relaxed) > frames_at_switch + 1000 {
                flowing = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(flowing, "audio stopped after following to headphones");

        drop(player);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// End-to-end: a PINNED device is never overridden by a default change. Plugging
    /// headphones must NOT move output off the explicitly chosen device.
    #[test]
    fn a_pinned_device_ignores_a_system_default_change_end_to_end() {
        use crate::testutil::ConfigSink;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = std::env::temp_dir().join(format!("sas_actor_pinned_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = fixture_library(&dir);

        let frames = Arc::new(AtomicUsize::new(0));
        let default_dev = Arc::new(Mutex::new(Some("Speakers".to_string())));
        let builds: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
        // PINNED to a specific device.
        let desired = Arc::new(Mutex::new(OutputConfig {
            device: Some("Studio Monitors".to_string()),
            ..OutputConfig::default()
        }));

        let make_sink = {
            let frames = Arc::clone(&frames);
            let default_dev = Arc::clone(&default_dev);
            let builds = Arc::clone(&builds);
            move |cfg: &OutputConfig| -> anyhow::Result<ConfigSink> {
                let dev = cfg
                    .device
                    .clone()
                    .or_else(|| default_dev.lock().unwrap().clone());
                builds.lock().unwrap().push(dev.clone());
                Ok(ConfigSink::new(
                    dev,
                    cfg.exclusive,
                    48_000,
                    2,
                    Arc::clone(&frames),
                ))
            }
        };
        let make_park = {
            let frames = Arc::clone(&frames);
            move || ConfigSink::new(None, false, 48_000, 2, Arc::clone(&frames))
        };
        let default_provider = {
            let default_dev = Arc::clone(&default_dev);
            move || default_dev.lock().unwrap().clone()
        };

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            make_sink,
            make_park,
            Arc::clone(&desired),
            {
                let c = Arc::clone(&lib);
                let d: Arc<dyn TrackSource> = c;
                d
            },
            move |ev| {
                let _ = ev_tx.send(ev);
            },
            default_provider,
        );

        player.send(Command::SetRepeat(crate::types::RepeatMode::All));
        player.send(Command::PlayContext {
            ids: vec![0, 1],
            start: 0,
        });
        assert!(
            wait_for_now_playing(&ev_rx, 0, 2.0),
            "track 0 never started"
        );
        assert!(
            frames.load(Ordering::Relaxed) > 0,
            "audio flowing on the pinned device"
        );

        // Headphones plugged in (the default moves), but we are pinned.
        *default_dev.lock().unwrap() = Some("Headphones".to_string());

        // Wait out several follow-check cadences; the pump must NEVER rebuild onto Headphones.
        std::thread::sleep(Duration::from_millis(3500));
        let seen = builds.lock().unwrap().clone();
        assert!(
            !seen.iter().any(|d| d.as_deref() == Some("Headphones")),
            "a pinned device must not follow the default; builds = {seen:?}"
        );
        assert!(
            seen.iter().all(|d| d.as_deref() == Some("Studio Monitors")),
            "output stayed on the pinned device throughout; builds = {seen:?}"
        );

        drop(player);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The STRICT-blocking regression: when the output sink can't be built at startup
    /// (e.g. strict exclusive-or-stop and the device is in use), the pump must NOT die,
    /// a dead pump can't observe the user toggling exclusive/strict off or the device
    /// freeing, so it would lock the user out until a restart. It must instead start
    /// SILENT, keep emitting ticks (alive), retry the output, and RECOVER once the build
    /// can succeed. We fail the build while a flag is set, then clear it.
    #[test]
    fn a_failed_output_sink_keeps_the_pump_alive_and_recovers() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let dir = std::env::temp_dir().join(format!("sas_actor_strict_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = fixture_library(&dir);

        let fail = Arc::new(AtomicBool::new(true));
        let builds = Arc::new(AtomicUsize::new(0));
        let successes = Arc::new(AtomicUsize::new(0));
        let make_sink = {
            let fail = Arc::clone(&fail);
            let builds = Arc::clone(&builds);
            let successes = Arc::clone(&successes);
            move |_cfg: &OutputConfig| -> anyhow::Result<NullSink> {
                builds.fetch_add(1, Ordering::Relaxed);
                if fail.load(Ordering::Relaxed) {
                    anyhow::bail!("exclusive output unavailable (strict, test)");
                }
                successes.fetch_add(1, Ordering::Relaxed);
                Ok(NullSink::new(48_000, 2))
            }
        };

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            make_sink,
            || NullSink::new(48_000, 2), // silent park placeholder (same K)
            Arc::new(Mutex::new(OutputConfig {
                device: None,
                exclusive: true,
                strict: true,
                follow_default: false,
            })),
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

        // The initial strict build FAILS, the old code would `return` here and the pump
        // thread would be gone. Prove it is alive: it keeps emitting ticks AND retries the
        // output build (> the one initial attempt), without ever opening a sink.
        player.send(Command::PlayContext {
            ids: vec![0, 1],
            start: 0,
        });
        let mut got_tick = false;
        // While parked (silent), a loaded track must present as PAUSED, never a frozen
        // "Playing" (the strict-stop UX fix), the deck holds its position but no audio
        // flows.
        let mut saw_playing_while_parked = false;
        let mut saw_paused_track = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Event::Tick(t)) = ev_rx.recv_timeout(Duration::from_millis(200)) {
                got_tick = true;
                if t.state == PlayState::Playing {
                    saw_playing_while_parked = true;
                }
                if t.now_playing_id == Some(0) && t.state == PlayState::Paused {
                    saw_paused_track = true;
                }
            }
            if got_tick && builds.load(Ordering::Relaxed) >= 2 && saw_paused_track {
                break;
            }
        }
        assert!(
            got_tick,
            "a dead pump emits no ticks, the pump must stay alive while the output is parked"
        );
        assert!(
            !saw_playing_while_parked,
            "a parked (silent) output must present as paused, never a frozen Playing"
        );
        assert!(
            saw_paused_track,
            "the loaded track reads as paused while the output is parked"
        );
        assert!(
            builds.load(Ordering::Relaxed) >= 2,
            "the parked pump must RETRY the output (proving it's alive), builds={}",
            builds.load(Ordering::Relaxed)
        );
        assert_eq!(
            successes.load(Ordering::Relaxed),
            0,
            "no sink is opened while the device is unavailable (strict: never the OS mixer)"
        );

        // The device frees up → the next retry must RECOVER (a real sink opens).
        fail.store(false, Ordering::Relaxed);
        let mut recovered = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if successes.load(Ordering::Relaxed) > 0 {
                recovered = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            recovered,
            "the output must recover (a sink opens) once the device frees, the user is \
             never locked out"
        );

        drop(player);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Wait (bounded) for a Tick showing `id` playing with duration ≈ `approx` s.
    /// Ticks for any other track/duration are skipped; returns false on timeout.
    fn wait_for_now_playing(rx: &mpsc::Receiver<Event>, id: u32, approx: f64) -> bool {
        let deadline = Duration::from_secs(5);
        loop {
            match rx.recv_timeout(deadline) {
                Ok(Event::Tick(t)) => {
                    if t.now_playing_id == Some(id)
                        && t.state == crate::types::PlayState::Playing
                        && t.duration_secs.is_some_and(|d| (d - approx).abs() < 0.25)
                    {
                        return true;
                    }
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return false,
            }
        }
    }

    /// Guards the folder-switch / loader race the retired e2e test
    /// (`folder_switch_loads_the_new_library`, #2) covered flakily: after the library
    /// is swapped mid-playback, a play against the NEW library's ids must resolve and
    /// play the NEW track. The loader reads the shared library fresh on every request
    /// (there is no stale-library window), so this is deterministic, proven by the
    /// durations: A's tracks are 2 s, B's are 1 s, so the now-playing duration pins
    /// which library resolved the id.
    #[test]
    fn swapping_the_library_mid_play_resolves_the_new_library() {
        let base = std::env::temp_dir().join(format!("sas_actor_swap_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir_a, dir_b) = (base.join("A"), base.join("B"));
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::write(dir_a.join("a.wav"), wav(48_000, 96_000)).unwrap(); // 2.0 s
        std::fs::write(dir_a.join("a2.wav"), wav(48_000, 96_000)).unwrap();
        std::fs::write(dir_b.join("b.wav"), wav(48_000, 48_000)).unwrap(); // 1.0 s
        let lib_a = Arc::new(Library::scan(&dir_a).unwrap());
        let lib_b = Arc::new(Library::scan(&dir_b).unwrap());

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            |_cfg| Ok(NullSink::new(48_000, 2)),
            || NullSink::new(48_000, 2),
            Arc::new(Mutex::new(OutputConfig::default())),
            {
                let c = Arc::clone(&lib_a);
                let d: Arc<dyn TrackSource> = c;
                d
            },
            move |ev| {
                let _ = ev_tx.send(ev);
            },
            || None,
        );

        // Play library A; confirm A's 2 s track 0 is the now-playing track.
        player.send(Command::PlayContext {
            ids: vec![0, 1],
            start: 0,
        });
        assert!(
            wait_for_now_playing(&ev_rx, 0, 2.0),
            "A's 2 s track 0 never became now-playing"
        );

        // Swap the loader's library to B mid-play, then play B's track 0. The
        // now-playing track must resolve to B (≈1 s), not stale A (2 s).
        player.set_library(lib_b);
        player.send(Command::PlayContext {
            ids: vec![0],
            start: 0,
        });
        assert!(
            wait_for_now_playing(&ev_rx, 0, 1.0),
            "after the swap, B's 1 s track never became now-playing, the loader \
             resolved the id against the stale library (the #2 folder-switch race)"
        );

        drop(player);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn drop_returns_promptly_even_while_repeat_all_plays() {
        let dir = std::env::temp_dir().join(format!("sas_actor_drop_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = fixture_library(&dir);

        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let player = AudioPlayer::spawn(
            |_cfg| Ok(NullSink::new(48_000, 2)),
            || NullSink::new(48_000, 2),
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

        // Repeat::All means the player never becomes inactive on its own;
        // dropping the handle must still shut the pump down promptly.
        // (Regression: the old shutdown condition also required `!is_active()`
        // so `Drop`'s join blocked forever while repeat playback was active.)
        player.send(Command::SetRepeat(crate::types::RepeatMode::All));
        player.send(Command::PlayContext {
            ids: vec![0, 1],
            start: 0,
        });

        // Wait until a Tick shows track 0 playing (loader round-trip done).
        let mut saw_playing = false;
        let deadline = Duration::from_secs(5);
        loop {
            match ev_rx.recv_timeout(deadline) {
                Ok(Event::Tick(t)) => {
                    if t.now_playing_id == Some(0) && t.state == crate::types::PlayState::Playing {
                        saw_playing = true;
                        break;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(saw_playing, "never observed track 0 playing");

        // Drop on a helper thread: the join must return promptly, not block
        // on Repeat::All playback that would otherwise never end.
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let dropper = std::thread::spawn(move || {
            drop(player);
            let _ = done_tx.send(());
        });
        assert!(
            done_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "drop(player) blocked: pump thread did not exit while repeat playback was active"
        );
        let _ = dropper.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- hybrid ReplayGain: untagged-track gain resolution ------------------

    #[test]
    fn resolve_rg_info_folds_a_cached_gain_for_an_untagged_track() {
        let dir = std::env::temp_dir().join(format!("sas_rg_fold_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = fixture_library(&dir);
        let ts: Arc<dyn TrackSource> = lib;
        let library = Arc::new(Mutex::new(ts));

        // A cache seeded (as `SeedLoudness` would) with a computed gain for the
        // untagged WAV at id 0, no worker interaction needed to observe the fold.
        let (res_tx, _res_rx) = mpsc::channel::<(PathBuf, crate::TrackLoudness, u64)>();
        let (loudness, _worker) = LoudnessCache::spawn(res_tx);
        let path0 = library.lock().unwrap().path_of(0).unwrap();
        // integrated −10.5 LUFS → derived RG gain −7.5 dB (to the −18 target).
        loudness.seed(&[(
            path0,
            crate::TrackLoudness {
                integrated_lufs: -10.5,
                lra: 0.0,
                true_peak_dbtp: 0.0,
                plr: 0.0,
                dr: 0.0,
            },
        )]);
        let rg_tags: BTreeMap<u32, RgInfo> = BTreeMap::new(); // WAV fixtures: untagged

        // Track mode: the cached gain stands in as the track gain.
        let info = resolve_rg_info(
            Some(0),
            ReplayGainMode::Track,
            &rg_tags,
            &library,
            &loudness,
        );
        assert_eq!(
            info,
            Some(RgInfo {
                track_gain_db: Some(-7.5),
                album_gain_db: None,
                // true_peak_dbtp 0.0 -> linear full scale (1.0); the analysis peak folds
                // in alongside the gain so a computed gain is clip-capped like a tag's.
                track_peak: Some(1.0),
                album_peak: None,
            }),
            "a cached gain folds in as the track gain"
        );
        assert!(
            (crate::driver::applied_gain_db(ReplayGainMode::Track, 0.0, info.as_ref()) - (-7.5))
                .abs()
                < 1e-6
        );
        // Album mode on an untagged track falls back to the same per-track gain.
        let album = resolve_rg_info(
            Some(0),
            ReplayGainMode::Album,
            &rg_tags,
            &library,
            &loudness,
        );
        assert!(
            (crate::driver::applied_gain_db(ReplayGainMode::Album, 0.0, album.as_ref()) - (-7.5))
                .abs()
                < 1e-6,
            "Album reuses the computed per-track gain when no album gain exists"
        );
        // Off never folds (and never analyzes).
        assert_eq!(
            resolve_rg_info(Some(0), ReplayGainMode::Off, &rg_tags, &library, &loudness),
            None,
            "Off passes through untouched"
        );

        drop(loudness);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_rg_info_plays_preamp_only_on_a_cache_miss() {
        let dir = std::env::temp_dir().join(format!("sas_rg_miss_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = fixture_library(&dir);
        let ts: Arc<dyn TrackSource> = lib;
        let library = Arc::new(Mutex::new(ts));

        let (res_tx, _res_rx) = mpsc::channel::<(PathBuf, crate::TrackLoudness, u64)>();
        let (loudness, _worker) = LoudnessCache::spawn(res_tx);
        let rg_tags: BTreeMap<u32, RgInfo> = BTreeMap::new();

        // Nothing cached for id 0 → the untagged tags pass through (preamp-only),
        // and a background analysis is enqueued as a side effect (single-flight,
        // exercised directly in `loudness`'s own tests).
        let info = resolve_rg_info(
            Some(0),
            ReplayGainMode::Track,
            &rg_tags,
            &library,
            &loudness,
        );
        assert_eq!(info, None, "a miss plays preamp-only this time");

        drop(loudness);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
